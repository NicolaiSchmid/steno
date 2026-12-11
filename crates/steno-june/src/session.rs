//! The signed-in session: the refresh token in the secret store (the OS
//! keychain in the app), the access token in memory only. Convex asks for
//! a token on every (re)connect through [`TokenSource`]; the session
//! refreshes once the access token is within a minute of expiring, or when
//! Convex rejected it. One refresh at a time: `WorkOS` rotates the refresh
//! token, and the rotated one is stored before the new access token is
//! handed out, so a crash in between cannot strand the sign-in.

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use steno_core::{SecretKey, SecretStore};
use tokio::sync::Mutex;

use crate::auth::{AuthError, TokenEndpoint, Tokens};

/// The secret store key of the June refresh token.
pub const REFRESH_TOKEN_KEY: &str = "june-refresh-token";

#[must_use]
pub fn refresh_token_key() -> SecretKey {
    SecretKey(REFRESH_TOKEN_KEY.to_owned())
}

/// How long before its expiry an access token is replaced.
const REFRESH_MARGIN: TimeDelta = TimeDelta::seconds(60);

/// Where Convex gets the access token it authenticates with.
#[async_trait::async_trait]
pub trait TokenSource: Send + Sync {
    /// A token to authenticate with; `force` when the last one was refused
    /// or the socket reconnected.
    async fn access_token(&self, force: bool) -> Result<String, AuthError>;
}

/// A fixed token, for the `steno june` command against a test deployment.
pub struct StaticToken(pub String);

#[async_trait::async_trait]
impl TokenSource for StaticToken {
    async fn access_token(&self, _force: bool) -> Result<String, AuthError> {
        Ok(self.0.clone())
    }
}

/// The app's session over `WorkOS`.
pub struct Session {
    endpoint: Arc<dyn TokenEndpoint>,
    secrets: Arc<dyn SecretStore>,
    now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    current: Mutex<Option<(String, DateTime<Utc>)>>,
}

impl Session {
    #[must_use]
    pub fn new(endpoint: Arc<dyn TokenEndpoint>, secrets: Arc<dyn SecretStore>) -> Self {
        Self::with_clock(endpoint, secrets, Box::new(Utc::now))
    }

    #[must_use]
    pub fn with_clock(
        endpoint: Arc<dyn TokenEndpoint>,
        secrets: Arc<dyn SecretStore>,
        now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    ) -> Self {
        Session {
            endpoint,
            secrets,
            now,
            current: Mutex::new(None),
        }
    }

    /// Stores what a sign-in returned: the refresh token in the secret
    /// store, the access token here.
    pub async fn begin(&self, tokens: &Tokens) -> Result<(), AuthError> {
        let refresh = tokens
            .refresh_token
            .as_deref()
            .ok_or_else(|| AuthError::Refused("WorkOS returned no refresh token".to_owned()))?;
        self.secrets
            .set_secret(&refresh_token_key(), Some(refresh))
            .await
            .map_err(|error| AuthError::Storage(error.to_string()))?;
        *self.current.lock().await = Some((tokens.access_token.clone(), tokens.expires_at));
        Ok(())
    }

    /// Whether a refresh token is stored.
    pub async fn has_refresh_token(&self) -> Result<bool, AuthError> {
        Ok(self
            .secrets
            .secret(&refresh_token_key())
            .await
            .map_err(|error| AuthError::Storage(error.to_string()))?
            .is_some_and(|token| !token.is_empty()))
    }

    /// Forgets both tokens.
    pub async fn end(&self) -> Result<(), AuthError> {
        *self.current.lock().await = None;
        self.secrets
            .set_secret(&refresh_token_key(), None)
            .await
            .map_err(|error| AuthError::Storage(error.to_string()))
    }
}

#[async_trait::async_trait]
impl TokenSource for Session {
    async fn access_token(&self, force: bool) -> Result<String, AuthError> {
        let mut current = self.current.lock().await;
        let now = (self.now)();
        if !force
            && let Some((token, expires_at)) = current.as_ref()
            && *expires_at - REFRESH_MARGIN > now
        {
            return Ok(token.clone());
        }
        let stored = self
            .secrets
            .secret(&refresh_token_key())
            .await
            .map_err(|error| AuthError::Storage(error.to_string()))?
            .filter(|token| !token.is_empty())
            .ok_or(AuthError::SignedOut)?;
        let tokens = self.endpoint.refresh(&stored).await?;
        if let Some(rotated) = tokens.refresh_token.as_deref()
            && rotated != stored
        {
            self.secrets
                .set_secret(&refresh_token_key(), Some(rotated))
                .await
                .map_err(|error| AuthError::Storage(error.to_string()))?;
        }
        *current = Some((tokens.access_token.clone(), tokens.expires_at));
        Ok(tokens.access_token)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use steno_core::testing::InMemorySecretStore;

    use super::*;

    /// Rotates the refresh token on every call; refuses an old one.
    struct Rotating {
        calls: AtomicUsize,
        expires_at: DateTime<Utc>,
    }

    #[async_trait::async_trait]
    impl TokenEndpoint for Rotating {
        async fn exchange_code(&self, _: &str, _: &str, _: &str) -> Result<Tokens, AuthError> {
            unreachable!()
        }

        async fn refresh(&self, refresh_token: &str) -> Result<Tokens, AuthError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if refresh_token != format!("r{call}") {
                return Err(AuthError::SignedOut);
            }
            Ok(Tokens {
                access_token: format!("a{}", call + 1),
                expires_at: self.expires_at,
                refresh_token: Some(format!("r{}", call + 1)),
                user: None,
            })
        }
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(seconds, 0).unwrap()
    }

    #[tokio::test]
    async fn refreshes_near_expiry_and_stores_the_rotated_token_first() {
        let secrets = Arc::new(InMemorySecretStore::new());
        let endpoint = Arc::new(Rotating {
            calls: AtomicUsize::new(0),
            expires_at: at(10_000),
        });
        let session =
            Session::with_clock(endpoint.clone(), secrets.clone(), Box::new(|| at(1_000)));
        session
            .begin(&Tokens {
                access_token: "a0".to_owned(),
                expires_at: at(1_030),
                refresh_token: Some("r0".to_owned()),
                user: None,
            })
            .await
            .unwrap();
        // Within the margin: refreshed at once.
        assert_eq!(session.access_token(false).await.unwrap(), "a1");
        assert_eq!(
            secrets
                .secret(&refresh_token_key())
                .await
                .unwrap()
                .as_deref(),
            Some("r1")
        );
        // Fresh: kept.
        assert_eq!(session.access_token(false).await.unwrap(), "a1");
        assert_eq!(endpoint.calls.load(Ordering::SeqCst), 1);
        // Refused by Convex: forced.
        assert_eq!(session.access_token(true).await.unwrap(), "a2");
        session.end().await.unwrap();
        assert_eq!(session.access_token(true).await, Err(AuthError::SignedOut));
        assert!(!session.has_refresh_token().await.unwrap());
    }

    #[tokio::test]
    async fn a_revoked_refresh_token_signs_out() {
        let secrets = Arc::new(InMemorySecretStore::with([(
            refresh_token_key(),
            "stale".to_owned(),
        )]));
        let endpoint = Arc::new(Rotating {
            calls: AtomicUsize::new(0),
            expires_at: at(10_000),
        });
        let session = Session::with_clock(endpoint, secrets, Box::new(|| at(1_000)));
        assert_eq!(session.access_token(false).await, Err(AuthError::SignedOut));
    }
}
