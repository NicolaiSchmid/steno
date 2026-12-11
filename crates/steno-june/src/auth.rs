//! The June sign-in: `WorkOS` `AuthKit` with PKCE in the system browser,
//! the same client and endpoints as the June iPhone app
//! (`user_management/authorize`, then `user_management/authenticate`),
//! scopes `openid profile email offline_access`. The redirect is a loopback
//! listener on `127.0.0.1` ([`crate::loopback`]); Convex trusts the access
//! tokens `WorkOS` issues for this client.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, TimeDelta, Utc};
use rand::RngCore as _;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use url::Url;

use crate::config::JuneEndpoints;

/// How the user signs in: the buttons Steno shows, each a `WorkOS`
/// `provider` (`AuthKit`'s hosted page, or Google or Microsoft directly),
/// as the June iPhone app has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInMethod {
    /// `AuthKit`'s hosted page: email and password, sign-up, enterprise SSO.
    Email,
    Google,
    Microsoft,
}

impl SignInMethod {
    #[must_use]
    pub fn provider(self) -> &'static str {
        match self {
            SignInMethod::Email => "authkit",
            SignInMethod::Google => "GoogleOAuth",
            SignInMethod::Microsoft => "MicrosoftOAuth",
        }
    }

    /// The bridge's and the CLI's name for it.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "email" => Some(SignInMethod::Email),
            "google" => Some(SignInMethod::Google),
            "microsoft" => Some(SignInMethod::Microsoft),
            _ => None,
        }
    }
}

/// The scopes the June apps ask for; `offline_access` brings the refresh
/// token.
pub const SCOPES: &str = "openid profile email offline_access";

/// One sign-in attempt's PKCE verifier and CSRF state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
    pub state: String,
}

impl Pkce {
    /// A fresh verifier (32 random bytes, 43 characters) and state.
    #[must_use]
    pub fn new() -> Self {
        Pkce {
            verifier: random_token(32),
            state: random_token(16),
        }
    }

    /// `BASE64URL(SHA256(verifier))`, the S256 challenge.
    #[must_use]
    pub fn challenge(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()))
    }
}

impl Default for Pkce {
    fn default() -> Self {
        Self::new()
    }
}

fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    rand::rng().fill_bytes(&mut buffer);
    URL_SAFE_NO_PAD.encode(buffer)
}

/// The page the browser opens.
pub fn authorize_url(
    endpoints: &JuneEndpoints,
    method: SignInMethod,
    redirect_uri: &str,
    pkce: &Pkce,
) -> Result<Url, AuthError> {
    let mut url = Url::parse(&format!(
        "{}/user_management/authorize",
        endpoints.workos_api.trim_end_matches('/')
    ))
    .map_err(|error| AuthError::Config(error.to_string()))?;
    url.query_pairs_mut()
        .append_pair("client_id", &endpoints.client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("provider", method.provider())
        .append_pair("scope", SCOPES)
        .append_pair("code_challenge", &pkce.challenge())
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &pkce.state);
    Ok(url)
}

/// What a sign-in or a refresh failed on, in words for the user.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("June's sign-in is not set up correctly: {0}")]
    Config(String),
    #[error("the sign-in page could not be opened on this computer: {0}")]
    Listener(String),
    #[error("the sign-in did not finish within {0} minutes")]
    TimedOut(u64),
    #[error("the sign-in was cancelled")]
    Cancelled,
    #[error("the sign-in was refused: {0}")]
    Refused(String),
    /// The refresh token is no longer accepted: the user signs in again.
    #[error("June ended this sign-in; sign in again")]
    SignedOut,
    #[error("June's sign-in could not be reached: {0}")]
    Network(String),
    #[error("the sign-in token could not be stored: {0}")]
    Storage(String),
}

impl AuthError {
    /// Whether waiting and trying again can help.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, AuthError::Network(_) | AuthError::Storage(_))
    }
}

/// The account a sign-in belongs to, from `WorkOS`'s `user`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkosUser {
    pub id: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// An access token and when it stops working, plus the rotated refresh
/// token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub expires_at: DateTime<Utc>,
    pub refresh_token: Option<String>,
    pub user: Option<WorkosUser>,
}

/// `WorkOS`'s `authenticate` answer.
#[derive(Debug, Deserialize)]
struct AuthenticateResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    user: Option<RawUser>,
}

#[derive(Debug, Deserialize)]
struct RawUser {
    id: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
}

impl From<RawUser> for WorkosUser {
    fn from(raw: RawUser) -> Self {
        let name = [raw.first_name, raw.last_name]
            .into_iter()
            .flatten()
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        WorkosUser {
            id: raw.id,
            email: raw.email,
            name: (!name.is_empty()).then_some(name),
        }
    }
}

/// An access token's lifetime when it carries no readable `exp`: `WorkOS`'s
/// are five minutes, so a short guess refreshes early rather than late.
const ASSUMED_LIFETIME: TimeDelta = TimeDelta::minutes(5);

/// The claims of a JWT's payload, unverified: Convex verifies the token,
/// Steno only reads when it expires and whose it is.
#[must_use]
pub fn jwt_claims(token: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// When `token` expires, from its `exp`; `now + 5 min` without one.
#[must_use]
pub fn expiry(token: &str, now: DateTime<Utc>) -> DateTime<Utc> {
    jwt_claims(token)
        .and_then(|claims| claims.get("exp").and_then(serde_json::Value::as_i64))
        .and_then(|exp| DateTime::from_timestamp(exp, 0))
        .unwrap_or(now + ASSUMED_LIFETIME)
}

/// The token endpoint: code exchange and refresh. A trait so the session's
/// tests need no network.
#[async_trait::async_trait]
pub trait TokenEndpoint: Send + Sync {
    async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<Tokens, AuthError>;

    async fn refresh(&self, refresh_token: &str) -> Result<Tokens, AuthError>;
}

/// `WorkOS`'s `user_management/authenticate` over HTTPS.
pub struct WorkosTokenEndpoint {
    endpoints: JuneEndpoints,
    http: reqwest::Client,
}

/// How long one token request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

impl WorkosTokenEndpoint {
    pub fn new(endpoints: JuneEndpoints) -> Result<Self, AuthError> {
        let http = crate::http_client_builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(crate::user_agent())
            .build()
            .map_err(|error| AuthError::Config(error.to_string()))?;
        Ok(WorkosTokenEndpoint { endpoints, http })
    }

    async fn authenticate(&self, body: serde_json::Value) -> Result<Tokens, AuthError> {
        let url = format!(
            "{}/user_management/authenticate",
            self.endpoints.workos_api.trim_end_matches('/')
        );
        let response = self
            .http
            .post(url)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|error| AuthError::Network(error.to_string()))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| AuthError::Network(error.to_string()))?;
        tokens_from_answer(status.as_u16(), &text, Utc::now())
    }
}

/// Reads `authenticate`'s answer: 2xx with tokens, 400/401 with
/// `invalid_grant` when a refresh token is spent or revoked, else a refusal
/// or a server error. The body's text is never put in an error, as it may
/// echo a token; only `WorkOS`'s error code and description are.
pub(crate) fn tokens_from_answer(
    status: u16,
    body: &str,
    now: DateTime<Utc>,
) -> Result<Tokens, AuthError> {
    if (200..300).contains(&status) {
        let answer: AuthenticateResponse = serde_json::from_str(body)
            .map_err(|error| AuthError::Refused(format!("unreadable answer: {error}")))?;
        return Ok(Tokens {
            expires_at: expiry(&answer.access_token, now),
            access_token: answer.access_token,
            refresh_token: answer.refresh_token,
            user: answer.user.map(WorkosUser::from),
        });
    }
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let code = parsed
        .get("error")
        .or_else(|| parsed.get("code"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let description = parsed
        .get("error_description")
        .or_else(|| parsed.get("message"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if status >= 500 || status == 429 {
        return Err(AuthError::Network(format!("WorkOS answered {status}")));
    }
    if code == "invalid_grant" {
        return Err(AuthError::SignedOut);
    }
    let words = [code, description]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(": ");
    Err(AuthError::Refused(if words.is_empty() {
        format!("WorkOS answered {status}")
    } else {
        words
    }))
}

#[async_trait::async_trait]
impl TokenEndpoint for WorkosTokenEndpoint {
    async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<Tokens, AuthError> {
        self.authenticate(serde_json::json!({
            "client_id": self.endpoints.client_id,
            "grant_type": "authorization_code",
            "code": code,
            "code_verifier": verifier,
            "redirect_uri": redirect_uri,
        }))
        .await
    }

    async fn refresh(&self, refresh_token: &str) -> Result<Tokens, AuthError> {
        self.authenticate(serde_json::json!({
            "client_id": self.endpoints.client_id,
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
        }))
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(claims: &serde_json::Value) -> String {
        format!(
            "e30.{}.sig",
            URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes())
        )
    }

    #[test]
    fn the_challenge_is_the_rfc_7636_example() {
        // RFC 7636, appendix B.
        let pkce = Pkce {
            verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned(),
            state: "s".to_owned(),
        };
        assert_eq!(
            pkce.challenge(),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let fresh = Pkce::new();
        assert_eq!(fresh.verifier.len(), 43);
        assert_ne!(fresh.verifier, Pkce::new().verifier);
    }

    #[test]
    fn the_authorize_url_carries_the_june_apps_parameters() {
        let endpoints = JuneEndpoints::production();
        let pkce = Pkce {
            verifier: "v".to_owned(),
            state: "st".to_owned(),
        };
        let url = authorize_url(
            &endpoints,
            SignInMethod::Google,
            "http://127.0.0.1:47821/callback",
            &pkce,
        )
        .unwrap();
        assert_eq!(url.path(), "/user_management/authorize");
        let pairs: std::collections::BTreeMap<String, String> =
            url.query_pairs().into_owned().collect();
        assert_eq!(pairs["client_id"], endpoints.client_id);
        assert_eq!(pairs["provider"], "GoogleOAuth");
        assert_eq!(pairs["redirect_uri"], "http://127.0.0.1:47821/callback");
        assert_eq!(pairs["scope"], "openid profile email offline_access");
        assert_eq!(pairs["code_challenge_method"], "S256");
        assert_eq!(pairs["code_challenge"], pkce.challenge());
        assert_eq!(pairs["state"], "st");
        assert_eq!(pairs["response_type"], "code");
    }

    #[test]
    fn expiry_reads_exp_and_guesses_short_without_it() {
        let now = DateTime::from_timestamp(1_000, 0).unwrap();
        assert_eq!(
            expiry(
                &jwt(&serde_json::json!({"exp": 2_000, "sub": "user_1"})),
                now
            ),
            DateTime::from_timestamp(2_000, 0).unwrap()
        );
        assert_eq!(expiry("opaque", now), now + ASSUMED_LIFETIME);
    }

    #[test]
    fn answers_map_to_tokens_or_errors_without_echoing_the_body() {
        let now = DateTime::from_timestamp(1_000, 0).unwrap();
        let access = jwt(&serde_json::json!({"exp": 1_300}));
        let tokens = tokens_from_answer(
            200,
            &serde_json::json!({
                "access_token": access,
                "refresh_token": "r2",
                "user": {"id": "user_1", "email": "a@example.com", "first_name": "Ada", "last_name": "Lovelace"}
            })
            .to_string(),
            now,
        )
        .unwrap();
        assert_eq!(tokens.refresh_token.as_deref(), Some("r2"));
        assert_eq!(
            tokens.expires_at,
            DateTime::from_timestamp(1_300, 0).unwrap()
        );
        assert_eq!(tokens.user.unwrap().name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(
            tokens_from_answer(
                400,
                r#"{"error":"invalid_grant","refresh_token":"secret"}"#,
                now
            ),
            Err(AuthError::SignedOut)
        );
        assert_eq!(
            tokens_from_answer(503, "secret", now),
            Err(AuthError::Network("WorkOS answered 503".to_owned()))
        );
        let refused = tokens_from_answer(
            400,
            r#"{"error":"invalid_request","error_description":"bad redirect"}"#,
            now,
        )
        .unwrap_err();
        assert_eq!(
            refused,
            AuthError::Refused("invalid_request: bad redirect".to_owned())
        );
        assert!(!refused.to_string().contains("secret"));
    }
}
