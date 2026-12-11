//! The calls to June's Convex functions: a [`Transport`] (the official
//! Convex client in the app, [`crate::testing::FakeJune`] in the tests) and
//! [`JuneApi`], one typed method per function of the Steno sync API.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use convex::{AuthenticationToken, ConvexClient, ConvexClientBuilder, FunctionResult};
use futures_util::{Stream, StreamExt as _};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::session::TokenSource;
use crate::wire::{Changes, Profile, PutAnswer, WireError, id_string};

/// Why a call failed.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum CallError {
    /// June did not accept the sign-in.
    #[error("June did not accept Steno's sign-in; sign in again")]
    Unauthenticated,
    /// The function ran and refused; not worth retrying as is.
    #[error("June refused: {0}")]
    Refused(String),
    /// June could not be reached or did not answer in time; retried.
    #[error("June could not be reached: {0}")]
    Unreachable(String),
    /// Something on this computer, not June: a meeting that is not ready,
    /// the library that could not be read. Not retried as is.
    #[error("{0}")]
    Local(String),
    #[error(transparent)]
    Wire(#[from] WireError),
}

impl CallError {
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, CallError::Unreachable(_))
    }
}

/// A stream of a query's results, one per change.
pub type Results = Pin<Box<dyn Stream<Item = Result<Value, CallError>> + Send>>;

/// Calls a Convex function by path with JSON arguments; answers are
/// Convex's exported JSON (numbers as numbers, int64 as strings).
#[async_trait::async_trait]
pub trait Transport: Send + Sync {
    async fn query(&self, path: &str, args: Value) -> Result<Value, CallError>;
    async fn mutation(&self, path: &str, args: Value) -> Result<Value, CallError>;
    async fn subscribe(&self, path: &str, args: Value) -> Result<Results, CallError>;
}

/// How long a single call may wait for June, the socket's reconnects
/// included, before it counts as unreachable and is retried later.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// The official Convex client, authenticated through a [`TokenSource`].
///
/// The client answers a refused token by reconnecting and asking the
/// source again with `force`, forever, and a call waits meanwhile; it
/// never fails. So the transport counts the forced asks since the last
/// call that went through: a call still waiting after
/// [`AUTH_REFUSALS`] of them is [`CallError::Unauthenticated`], not
/// unreachable, as soon as the count is reached. While the network is down
/// no connection opens, nothing is asked, and a timeout stays
/// [`CallError::Unreachable`].
pub struct ConvexTransport {
    client: ConvexClient,
    refusals: Arc<Refusals>,
}

/// Forced token asks within [`REFUSAL_WINDOW`], without a call going
/// through, that count as June refusing the sign-in. A refused token
/// brings one every second or so; a reconnect after a network blip brings
/// one too, but not three in that window.
pub const AUTH_REFUSALS: usize = 3;
pub const REFUSAL_WINDOW: Duration = Duration::from_secs(20);

/// When the token source was last asked with `force`.
#[derive(Default)]
struct Refusals(std::sync::Mutex<std::collections::VecDeque<tokio::time::Instant>>);

impl Refusals {
    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::VecDeque<tokio::time::Instant>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn record(&self) {
        let mut asks = self.lock();
        asks.push_back(tokio::time::Instant::now());
        while asks.len() > AUTH_REFUSALS {
            asks.pop_front();
        }
    }

    fn clear(&self) {
        self.lock().clear();
    }

    /// The forced asks within the window.
    fn recent(&self) -> usize {
        let now = tokio::time::Instant::now();
        self.lock()
            .iter()
            .filter(|at| now.duration_since(**at) <= REFUSAL_WINDOW)
            .count()
    }
}

impl ConvexTransport {
    /// Connects to `deployment_url` and authenticates every (re)connect
    /// with a token from `tokens`. Convex calls the source again with
    /// `force` after it refused a token or the socket reconnected.
    pub async fn connect(
        deployment_url: &str,
        tokens: Arc<dyn TokenSource>,
    ) -> Result<Self, CallError> {
        crate::install_crypto_provider();
        let mut client = tokio::time::timeout(
            CALL_TIMEOUT,
            ConvexClientBuilder::new(deployment_url)
                .with_client_id(&crate::user_agent())
                .build(),
        )
        .await
        .map_err(|_| CallError::Unreachable("no answer from June's server".to_owned()))?
        .map_err(|error| CallError::Unreachable(format!("{error:#}")))?;
        let refusals = Arc::new(Refusals::default());
        let counter = refusals.clone();
        client
            .set_auth_callback(Some(Box::new(move |force| {
                let tokens = tokens.clone();
                if force {
                    counter.record();
                }
                Box::pin(async move {
                    match tokens.access_token(force).await {
                        Ok(token) => Ok(AuthenticationToken::User(token)),
                        Err(error) => {
                            tracing::warn!("June sign-in token unavailable: {error}");
                            Err(anyhow::anyhow!("{error}"))
                        }
                    }
                })
            })))
            .await;
        Ok(ConvexTransport { client, refusals })
    }

    fn refused(&self) -> usize {
        self.refusals.recent()
    }

    /// Waits for `call` at most [`CALL_TIMEOUT`], and no longer than it
    /// takes Convex to refuse the token [`AUTH_REFUSALS`] times.
    async fn wait<T>(
        &self,
        path: &str,
        call: impl std::future::Future<Output = anyhow::Result<T>>,
    ) -> Result<T, CallError> {
        let deadline = tokio::time::Instant::now() + CALL_TIMEOUT;
        let mut call = std::pin::pin!(call);
        loop {
            match tokio::time::timeout(Duration::from_millis(250), &mut call).await {
                Ok(result) => {
                    return result.map_err(|error| CallError::Unreachable(format!("{error:#}")));
                }
                Err(_) if self.refused() >= AUTH_REFUSALS => {
                    return Err(CallError::Unauthenticated);
                }
                Err(_) if tokio::time::Instant::now() >= deadline => {
                    return Err(timeout_error(self.refused(), path));
                }
                Err(_) => {}
            }
        }
    }

    /// A call went through: the token was accepted.
    fn answered(&self) {
        self.refusals.clear();
    }
}

fn timeout_error(refusals: usize, path: &str) -> CallError {
    if refusals >= AUTH_REFUSALS {
        CallError::Unauthenticated
    } else {
        CallError::Unreachable(format!("{path} did not answer"))
    }
}

fn convex_args(args: Value) -> Result<BTreeMap<String, convex::Value>, CallError> {
    let Value::Object(map) = args else {
        return Err(CallError::Wire(WireError::Encode(
            "arguments are not an object".to_owned(),
        )));
    };
    map.into_iter()
        .map(|(key, value)| {
            convex::Value::try_from(value)
                .map(|value| (key, value))
                .map_err(|error| CallError::Wire(WireError::Encode(format!("{error:#}"))))
        })
        .collect()
}

/// A function's result as JSON, or the error it ended with.
pub(crate) fn function_result(result: FunctionResult) -> Result<Value, CallError> {
    match result {
        FunctionResult::Value(value) => Ok(value.export()),
        FunctionResult::ErrorMessage(message) => Err(classify(&message, None)),
        FunctionResult::ConvexError(error) => {
            let data = error.data.export();
            Err(classify(&error.message, Some(&data)))
        }
    }
}

/// An error's kind from its data and message. June's functions throw
/// `ConvexError({ code, message })`; a deployed backend redacts the
/// top-level message to `[Request ID: …] Server Error`, so the data's code
/// and message come first and the top-level message is only the fallback.
/// `code: "unauthenticated"` (or, without data, a message saying so) is a
/// refused sign-in.
fn classify(message: &str, data: Option<&Value>) -> CallError {
    let code = data
        .and_then(|data| data.get("code").or(Some(data)))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let lower = message.to_ascii_lowercase();
    if code.eq_ignore_ascii_case("unauthenticated")
        || code.eq_ignore_ascii_case("unauthorized")
        || (code.is_empty()
            && (lower.contains("unauthenticated")
                || lower.contains("not authenticated")
                || lower.contains("not signed in")))
    {
        return CallError::Unauthenticated;
    }
    let data_message = data
        .and_then(|data| data.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    CallError::Refused(match (data_message, code.is_empty()) {
        (Some(text), false) => format!("{text} ({code})"),
        (Some(text), true) => text.to_owned(),
        (None, false) => code.to_owned(),
        (None, true) => first_line(message),
    })
}

/// The message's first line: Convex appends a server stack after it.
fn first_line(message: &str) -> String {
    message
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("no reason given")
        .trim()
        .to_owned()
}

#[async_trait::async_trait]
impl Transport for ConvexTransport {
    async fn query(&self, path: &str, args: Value) -> Result<Value, CallError> {
        let args = convex_args(args)?;
        let mut client = self.client.clone();
        let result = self.wait(path, client.query(path, args)).await?;
        self.answered();
        function_result(result)
    }

    async fn mutation(&self, path: &str, args: Value) -> Result<Value, CallError> {
        let args = convex_args(args)?;
        let mut client = self.client.clone();
        let result = self.wait(path, client.mutation(path, args)).await?;
        self.answered();
        function_result(result)
    }

    async fn subscribe(&self, path: &str, args: Value) -> Result<Results, CallError> {
        let args = convex_args(args)?;
        let mut client = self.client.clone();
        let subscription = self.wait(path, client.subscribe(path, args)).await?;
        let refusals = self.refusals.clone();
        Ok(Box::pin(subscription.map(move |result| {
            // A result came through an authenticated connection.
            refusals.clear();
            function_result(result)
        })))
    }
}

/// The Steno sync API's function paths.
pub mod paths {
    pub const WHOAMI: &str = "steno/sync:whoami";
    pub const REGISTER_DEVICE: &str = "steno/sync:registerDevice";
    pub const PUT_MEETING: &str = "steno/sync:putMeeting";
    pub const DELETE_MEETING: &str = "steno/sync:deleteMeeting";
    pub const CHANGES: &str = "steno/sync:changes";
    pub const ACK_DELETIONS: &str = "steno/sync:ackDeletions";
    pub const GET_PROFILE: &str = "steno/sync:getProfile";
    pub const PUT_PROFILE: &str = "steno/sync:putProfile";
    pub const DELETE_PROFILE: &str = "steno/sync:deleteProfile";
}

/// `whoami`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub user_id: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// What `deleteMeeting` and `deleteProfile` answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteStatus {
    Deleted,
    /// June never had it.
    Unknown,
}

/// The device as `registerDevice` records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: String,
    pub platform: String,
    pub app_version: String,
}

/// The Steno sync API over a transport, for one device.
#[derive(Clone)]
pub struct JuneApi {
    transport: Arc<dyn Transport>,
    device_id: String,
}

impl JuneApi {
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>, device_id: Uuid) -> Self {
        JuneApi {
            transport,
            device_id: id_string(device_id),
        }
    }

    pub async fn whoami(&self) -> Result<Account, CallError> {
        let value = self.transport.query(paths::WHOAMI, json!({})).await?;
        serde_json::from_value(value)
            .map_err(|error| CallError::Wire(WireError::Answer(format!("whoami: {error}"))))
    }

    pub async fn register_device(&self, device: &DeviceInfo) -> Result<(), CallError> {
        self.transport
            .mutation(
                paths::REGISTER_DEVICE,
                json!({
                    "deviceId": self.device_id,
                    "name": device.name,
                    "platform": device.platform,
                    "appVersion": device.app_version,
                }),
            )
            .await
            .map(drop)
    }

    pub async fn put_meeting(&self, meeting: Value) -> Result<PutAnswer, CallError> {
        let value = self
            .transport
            .mutation(
                paths::PUT_MEETING,
                json!({ "deviceId": self.device_id, "meeting": meeting }),
            )
            .await?;
        Ok(PutAnswer::from_value(&value)?)
    }

    pub async fn delete_meeting(&self, meeting_id: Uuid) -> Result<DeleteStatus, CallError> {
        let value = self
            .transport
            .mutation(
                paths::DELETE_MEETING,
                json!({ "deviceId": self.device_id, "meetingId": id_string(meeting_id) }),
            )
            .await?;
        delete_status(&value)
    }

    fn changes_args(&self) -> Value {
        json!({ "deviceId": self.device_id })
    }

    pub async fn changes(&self) -> Result<Changes, CallError> {
        let value = self
            .transport
            .query(paths::CHANGES, self.changes_args())
            .await?;
        Ok(Changes::from_value(&value)?)
    }

    /// `changes`, subscribed: one item per change on June's side.
    pub async fn subscribe_changes(
        &self,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<Changes, CallError>> + Send>>, CallError> {
        let results = self
            .transport
            .subscribe(paths::CHANGES, self.changes_args())
            .await?;
        Ok(Box::pin(results.map(|result| {
            result.and_then(|value| Changes::from_value(&value).map_err(CallError::from))
        })))
    }

    pub async fn ack_deletions(
        &self,
        meeting_ids: &[Uuid],
        person_ids: &[Uuid],
    ) -> Result<(), CallError> {
        self.transport
            .mutation(
                paths::ACK_DELETIONS,
                json!({
                    "deviceId": self.device_id,
                    "meetingIds": meeting_ids.iter().copied().map(id_string).collect::<Vec<_>>(),
                    "personIds": person_ids.iter().copied().map(id_string).collect::<Vec<_>>(),
                }),
            )
            .await
            .map(drop)
    }

    pub async fn get_profile(&self, person_id: Uuid) -> Result<Option<Profile>, CallError> {
        let value = self
            .transport
            .query(
                paths::GET_PROFILE,
                json!({ "personId": id_string(person_id) }),
            )
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(Profile::from_value(&value)?))
    }

    pub async fn put_profile(&self, profile: &Profile) -> Result<PutAnswer, CallError> {
        let value = self
            .transport
            .mutation(
                paths::PUT_PROFILE,
                json!({ "deviceId": self.device_id, "profile": profile.to_value() }),
            )
            .await?;
        Ok(PutAnswer::from_value(&value)?)
    }

    pub async fn delete_profile(&self, person_id: Uuid) -> Result<DeleteStatus, CallError> {
        let value = self
            .transport
            .mutation(
                paths::DELETE_PROFILE,
                json!({ "deviceId": self.device_id, "personId": id_string(person_id) }),
            )
            .await?;
        delete_status(&value)
    }
}

fn delete_status(value: &Value) -> Result<DeleteStatus, CallError> {
    match value.get("status").and_then(Value::as_str) {
        Some("deleted") => Ok(DeleteStatus::Deleted),
        Some("unknown") => Ok(DeleteStatus::Unknown),
        other => Err(CallError::Wire(WireError::Answer(format!(
            "unknown delete status {other:?}"
        )))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_classified_by_code_and_message() {
        assert_eq!(
            classify(
                "Uncaught ConvexError: x",
                Some(&json!({"code": "unauthenticated"}))
            ),
            CallError::Unauthenticated
        );
        assert_eq!(
            classify("Error: Not authenticated\n    at handler", None),
            CallError::Unauthenticated
        );
        assert_eq!(
            classify(
                "Uncaught Error: meeting too large\n    at handler (steno/sync.ts:1)",
                None
            ),
            CallError::Refused("Uncaught Error: meeting too large".to_owned())
        );
    }

    /// A deployed backend redacts the top-level message; the data carries
    /// the reason.
    #[test]
    fn a_redacted_message_reads_the_error_s_data() {
        let redacted = "[Request ID: 3f2a9c] Server Error";
        assert_eq!(
            classify(
                redacted,
                Some(
                    &json!({"code": "consent_required", "message": "A voice profile needs consent."})
                )
            ),
            CallError::Refused("A voice profile needs consent. (consent_required)".to_owned())
        );
        assert_eq!(
            classify(redacted, Some(&json!({"code": "feature_hidden"}))),
            CallError::Refused("feature_hidden".to_owned())
        );
        assert_eq!(
            classify(
                redacted,
                Some(&json!({"code": "unauthenticated", "message": "Sign in to June."}))
            ),
            CallError::Unauthenticated
        );
        assert_eq!(
            classify(redacted, None),
            CallError::Refused(redacted.to_owned())
        );
    }

    #[test]
    fn json_arguments_become_convex_values() {
        let args = convex_args(json!({"a": 1, "b": [true, "x"], "c": {"d": null}})).unwrap();
        assert_eq!(args["a"], convex::Value::Float64(1.0));
        assert!(convex_args(json!([1])).is_err());
    }
}
