//! The HTTP side of the June destination: one PUT per changed export, one
//! DELETE when a meeting is withdrawn, the answers mapped to a receipt or
//! to an error in words for the user.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use steno_core::json::uuid_string;
use steno_core::{
    BoundaryResult, DeliveryReceipt, Destination, JuneSettings, MeetingExport, RemoteItem,
    SecretKey, SecretStore, async_trait,
};
use thiserror::Error;
use uuid::Uuid;

use super::wire::{WIRE_VERSION, hex, producer, wire_body};

/// What can go wrong on the way to June. The app shows the message
/// verbatim in the delivery row; none of them carries the token.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum JuneError {
    #[error("June's address \"{0}\" is not an https URL.")]
    InvalidBaseUrl(String),
    #[error("Steno is not signed in to June. Sign in again in Settings.")]
    NotSignedIn,
    #[error("June did not accept Steno's sign-in. Sign in again in Settings.")]
    Unauthorized,
    #[error("June did not accept this version of Steno's export ({0}). Update Steno or June.")]
    Rejected(String),
    #[error("The meeting is too large for June ({0} bytes).")]
    TooLarge(usize),
    #[error("June answered {0}. Steno tries again later.")]
    Unavailable(u16),
    #[error("June could not be reached: {0}. Steno tries again later.")]
    Unreachable(String),
    #[error("June's answer could not be read: {0}")]
    BadAnswer(String),
    #[error("The export could not be encoded: {0}")]
    Encode(String),
    #[error("The secret store could not be read: {0}")]
    Secrets(String),
}

impl JuneError {
    /// Worth another attempt within the same delivery: the network or a
    /// server error, never an answer about the request itself.
    fn is_transient(&self) -> bool {
        matches!(self, JuneError::Unavailable(_) | JuneError::Unreachable(_))
    }
}

/// Attempts within one delivery for a transient failure. Between
/// deliveries the pipeline's launch recovery retries (a `failed` row a day
/// later, a `pending` one at the next launch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub attempts: u32,
    /// The wait before the second attempt; each further wait is four times
    /// the last, capped at `max_delay`, as is a server's `Retry-After`.
    pub first_delay: Duration,
    pub max_delay: Duration,
    /// Per request, connect to last byte.
    pub timeout: Duration,
}

impl RetryPolicy {
    pub const DEFAULT: RetryPolicy = RetryPolicy {
        attempts: 3,
        first_delay: Duration::from_secs(1),
        max_delay: Duration::from_secs(30),
        timeout: Duration::from_secs(60),
    };
}

/// Where the bearer token comes from: the secret store in the app, a fixed
/// value in tests and one-off CLI runs.
#[derive(Clone)]
enum Token {
    Store(Arc<dyn SecretStore>),
    Fixed(String),
}

/// The June destination. Delivers `{"wireVersion","producer","export"}`
/// with `PUT {baseURL}/ingest/v1/steno/meetings/{meetingID}`, skipping the
/// request when the receipt already holds this content for this base URL.
#[derive(Clone)]
pub struct JuneDestination {
    base_url: String,
    token: Token,
    producer: String,
    retry: RetryPolicy,
}

impl std::fmt::Debug for JuneDestination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JuneDestination")
            .field("base_url", &self.base_url)
            .field("producer", &self.producer)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PutAnswer {
    item_id: String,
    revision: i64,
}

impl JuneDestination {
    pub const DESTINATION_ID: &'static str = "june";

    /// The stored destination: `settings`' base URL, the token from
    /// `secrets` under [`JuneSettings::TOKEN_KEY`], read at each delivery.
    #[must_use]
    pub fn new(settings: &JuneSettings, secrets: Arc<dyn SecretStore>) -> Self {
        Self::with_token(&settings.base_url, Token::Store(secrets))
    }

    /// A destination with a fixed token (tests, one-off runs).
    #[must_use]
    pub fn with_fixed_token(base_url: &str, token: &str) -> Self {
        Self::with_token(base_url, Token::Fixed(token.to_owned()))
    }

    fn with_token(base_url: &str, token: Token) -> Self {
        JuneDestination {
            base_url: base_url.trim_end_matches('/').to_owned(),
            token,
            producer: producer(),
            retry: RetryPolicy::DEFAULT,
        }
    }

    #[must_use]
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// The same destination claiming another `producer` (tests).
    #[must_use]
    pub fn with_producer(mut self, producer: &str) -> Self {
        producer.clone_into(&mut self.producer);
        self
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// `https://…`, or `http://` to a loopback host for a local June.
    fn checked_base_url(&self) -> Result<reqwest::Url, JuneError> {
        let invalid = || JuneError::InvalidBaseUrl(self.base_url.clone());
        let url = reqwest::Url::parse(&self.base_url).map_err(|_| invalid())?;
        let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        match url.scheme() {
            "https" => Ok(url),
            "http" if loopback => Ok(url),
            _ => Err(invalid()),
        }
    }

    fn meeting_url(&self, meeting_id: Uuid) -> Result<reqwest::Url, JuneError> {
        let base = self.checked_base_url()?;
        reqwest::Url::parse(&format!(
            "{}/ingest/v1/steno/meetings/{}",
            base.as_str().trim_end_matches('/'),
            uuid_string(meeting_id)
        ))
        .map_err(|_| JuneError::InvalidBaseUrl(self.base_url.clone()))
    }

    async fn token(&self) -> Result<String, JuneError> {
        let token = match &self.token {
            Token::Fixed(token) => Some(token.clone()),
            Token::Store(secrets) => secrets
                .secret(&SecretKey(JuneSettings::TOKEN_KEY.to_owned()))
                .await
                .map_err(|error| JuneError::Secrets(error.to_string()))?,
        };
        token
            .filter(|token| !token.trim().is_empty())
            .ok_or(JuneError::NotSignedIn)
    }

    /// The previous receipt's item when it is this base URL's.
    fn previous_item<'a>(&self, previous: Option<&'a DeliveryReceipt>) -> Option<&'a RemoteItem> {
        previous
            .filter(|receipt| receipt.root.trim_end_matches('/') == self.base_url)
            .and_then(|receipt| receipt.remote.as_ref())
    }

    /// Delivers `export`: no request when the receipt holds this content
    /// for this base URL, else a PUT whose answer becomes the receipt.
    pub async fn deliver_export(
        &self,
        export: &MeetingExport,
        previous: Option<&DeliveryReceipt>,
    ) -> Result<DeliveryReceipt, JuneError> {
        let body = wire_body(export, &self.producer)
            .map_err(|error| JuneError::Encode(error.to_string()))?;
        if let Some(receipt) = previous
            && self
                .previous_item(previous)
                .is_some_and(|item| item.content_sha256 == body.content_sha256)
        {
            return Ok(DeliveryReceipt {
                warnings: Vec::new(),
                ..receipt.clone()
            });
        }
        let url = self.meeting_url(export.meeting.id)?;
        let token = self.token().await?;
        let size = body.bytes.len();
        let digest = hex(&body.content_sha256);
        let reply = self
            .send(|client| {
                client
                    .put(url.clone())
                    .bearer_auth(&token)
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .header("X-Steno-Content-Sha256", &digest)
                    .body(body.bytes.clone())
            })
            .await?;
        let answer: PutAnswer = match reply.status {
            200 | 201 => serde_json::from_slice(&reply.body)
                .map_err(|error| JuneError::BadAnswer(error.to_string()))?,
            status => return Err(Self::refusal(status, &reply.body, size)),
        };
        Ok(DeliveryReceipt {
            root: self.base_url.clone(),
            folder: answer.item_id.clone(),
            files: Vec::new(),
            renderer_version: WIRE_VERSION,
            warnings: Vec::new(),
            remote: Some(RemoteItem {
                item_id: answer.item_id,
                revision: answer.revision,
                content_sha256: body.content_sha256,
            }),
        })
    }

    /// Asks June to delete its copy of `meeting_id`. Nothing is sent when
    /// `previous` holds no item of this base URL, so a meeting June never
    /// received stays unknown to it. Already gone counts as done.
    pub async fn withdraw_meeting(
        &self,
        meeting_id: Uuid,
        previous: Option<&DeliveryReceipt>,
    ) -> Result<(), JuneError> {
        if self.previous_item(previous).is_none() {
            return Ok(());
        }
        let url = self.meeting_url(meeting_id)?;
        let token = self.token().await?;
        let reply = self
            .send(|client| client.delete(url.clone()).bearer_auth(&token))
            .await?;
        match reply.status {
            200 | 204 | 404 => Ok(()),
            status => Err(Self::refusal(status, &reply.body, 0)),
        }
    }

    /// A non-success answer as an error.
    fn refusal(status: u16, body: &[u8], size: usize) -> JuneError {
        match status {
            401 | 403 => JuneError::Unauthorized,
            413 => JuneError::TooLarge(size),
            429 | 500..=599 => JuneError::Unavailable(status),
            _ => {
                let detail = serde_json::from_slice::<serde_json::Value>(body)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("error")
                            .and_then(|e| e.as_str())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| format!("status {status}"));
                JuneError::Rejected(detail)
            }
        }
    }

    /// Sends the request `build` makes, again after a transient failure
    /// while attempts remain, waiting [`RetryPolicy`]'s delays or the
    /// server's `Retry-After` (in seconds), whichever the cap allows.
    async fn send(
        &self,
        build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    ) -> Result<Reply, JuneError> {
        let client = shared_client()?;
        let mut delay = self.retry.first_delay;
        let mut attempt = 1;
        loop {
            let outcome = match build(client).timeout(self.retry.timeout).send().await {
                Ok(response) => {
                    let status = response.status().as_u16();
                    let retry_after = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.trim().parse::<u64>().ok())
                        .map(Duration::from_secs);
                    let body = response
                        .bytes()
                        .await
                        .map_err(|error| JuneError::Unreachable(error_chain(&error)))?;
                    let reply = Reply {
                        status,
                        body: body.to_vec(),
                    };
                    match status {
                        429 | 500..=599 => Err((JuneError::Unavailable(status), retry_after)),
                        _ => Ok(reply),
                    }
                }
                Err(error) => Err((JuneError::Unreachable(error_chain(&error)), None)),
            };
            match outcome {
                Ok(reply) => return Ok(reply),
                Err((error, retry_after)) => {
                    if !error.is_transient() || attempt >= self.retry.attempts {
                        return Err(error);
                    }
                    let wait = retry_after.unwrap_or(delay).min(self.retry.max_delay);
                    tokio::time::sleep(wait).await;
                    delay = delay.saturating_mul(4).min(self.retry.max_delay);
                    attempt += 1;
                }
            }
        }
    }
}

struct Reply {
    status: u16,
    body: Vec<u8>,
}

/// One client for the process, over rustls with the `ring` provider
/// installed once (as `steno-llm`'s `http_client_builder` does; without it
/// TLS panics at the first https request). Building fails without root
/// certificates; every delivery then fails with that reason.
fn shared_client() -> Result<&'static reqwest::Client, JuneError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
            reqwest::Client::builder()
                .user_agent(producer())
                .build()
                .map_err(|error| error_chain(&error))
        })
        .as_ref()
        .map_err(|chain| {
            JuneError::Unreachable(format!("the HTTP client could not be built: {chain}"))
        })
}

/// The error and its sources, joined, so "connection refused" survives
/// reqwest's outer "error sending request".
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[async_trait]
impl Destination for JuneDestination {
    fn id(&self) -> &str {
        Self::DESTINATION_ID
    }

    /// The base URL and that a token is stored; no request, as the
    /// contract has no endpoint that checks a token without writing.
    async fn validate(&self) -> BoundaryResult<()> {
        self.checked_base_url()?;
        self.token().await?;
        Ok(())
    }

    async fn deliver(
        &self,
        meeting: &MeetingExport,
        previous: Option<&DeliveryReceipt>,
    ) -> BoundaryResult<DeliveryReceipt> {
        Ok(self.deliver_export(meeting, previous).await?)
    }

    async fn withdraw(
        &self,
        meeting_id: Uuid,
        previous: Option<&DeliveryReceipt>,
    ) -> BoundaryResult<()> {
        Ok(self.withdraw_meeting(meeting_id, previous).await?)
    }
}
