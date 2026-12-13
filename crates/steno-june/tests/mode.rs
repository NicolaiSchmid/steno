//! June mode as the app runs it (`JuneSync`): a sign-in saves the mode and
//! sends nothing until the user agrees to sync; syncing starts the loop and
//! sends every ready meeting, stopping it keeps the sign-in, sign-out stops
//! the loop before anything is forgotten, and local mode makes no call.

use std::sync::Arc;
use std::time::Duration;

use steno_core::testing::InMemorySecretStore;
use steno_core::{SecretStore as _, Store};
use steno_june::auth::{AuthError, TokenEndpoint, Tokens};
use steno_june::engine::Connect;
use steno_june::local::StoreLibrary;
use steno_june::session::refresh_token_key;
use steno_june::state::{MemoryStateStore, SharedState};
use steno_june::testing::FakeJune;
use steno_june::transport::{CallError, JuneApi};
use steno_june::wire::id_string;
use steno_june::{JuneEndpoints, JuneSync};
use uuid::Uuid;

struct Endpoint;

#[async_trait::async_trait]
impl TokenEndpoint for Endpoint {
    async fn exchange_code(&self, _: &str, _: &str, _: &str) -> Result<Tokens, AuthError> {
        unreachable!("the test signs in with tokens")
    }

    async fn refresh(&self, _: &str) -> Result<Tokens, AuthError> {
        Ok(tokens())
    }
}

fn tokens() -> Tokens {
    Tokens {
        access_token: "access".to_owned(),
        expires_at: chrono::Utc::now() + chrono::TimeDelta::hours(1),
        refresh_token: Some("refresh".to_owned()),
        user: Some(steno_june::auth::WorkosUser {
            id: "user_1".to_owned(),
            email: Some("ada@example.com".to_owned()),
            name: None,
        }),
    }
}

struct FakeConnect(FakeJune);

#[async_trait::async_trait]
impl Connect for FakeConnect {
    async fn connect(&self) -> Result<JuneApi, CallError> {
        Ok(JuneApi::new(Arc::new(self.0.clone()), Uuid::from_u128(5)))
    }
}

async fn wait_for(mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out");
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_waits_for_the_agreement_then_syncs_everything() {
    let store = Arc::new(Store::in_memory().unwrap());
    let secrets = Arc::new(InMemorySecretStore::new());
    let june = FakeJune::new();
    let sync = JuneSync::with_parts(
        store.clone(),
        secrets.clone(),
        Arc::new(SharedState::new(Box::new(MemoryStateStore::default()))),
        Arc::new(StoreLibrary::new(store.clone())),
        tokio::runtime::Handle::current(),
        Arc::new(Endpoint),
        Arc::new(FakeConnect(june.clone())),
    );
    // Local mode: nothing starts, nothing is called.
    sync.start();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(june.calls(), [] as [steno_june::testing::Call; 0]);
    assert!(!sync.status().signed_in);

    // A meeting from before the sign-in.
    let meeting = steno_core::testing::sample_data::meeting();
    store.save_meeting(&meeting).unwrap();

    let account = sync
        .finish_sign_in(&JuneEndpoints::production(), Arc::new(Endpoint), &tokens())
        .await
        .unwrap();
    assert_eq!(account.email.as_deref(), Some("ada@example.com"));
    assert!(store.settings().unwrap().june.is_some());
    assert_eq!(
        secrets
            .secret(&refresh_token_key())
            .await
            .unwrap()
            .as_deref(),
        Some("refresh")
    );
    // Signed in, not syncing: nothing reaches June, not even on a start.
    sync.start();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(june.calls(), [] as [steno_june::testing::Call; 0]);
    let status = sync.status();
    assert!(status.signed_in && !status.syncing);

    // Syncing: the past meeting goes.
    sync.start_syncing().await.unwrap();
    assert!(sync.status().syncing);
    wait_for(|| june.meeting(&id_string(meeting.id)).is_some()).await;

    // Stopping keeps the sign-in and calls nothing more.
    sync.stop_syncing().await.unwrap();
    let calls = june.calls().len();
    let status = sync.status();
    assert!(status.signed_in && !status.syncing);
    sync.start();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(june.calls().len(), calls);

    sync.start_syncing().await.unwrap();
    wait_for(|| june.calls().len() > calls).await;
    sync.sign_out().await.unwrap();
    let calls = june.calls().len();
    assert!(store.settings().unwrap().june.is_none());
    assert_eq!(secrets.secret(&refresh_token_key()).await.unwrap(), None);
    assert_eq!(sync.status().account, None);
    // The loop is gone: a change in June reaches nobody.
    june.delete_meeting_in_june("516eade8-40e5-4434-8aaf-9214a21a604e");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(june.calls().len(), calls);

    // A new sign-in asks again.
    sync.finish_sign_in(&JuneEndpoints::production(), Arc::new(Endpoint), &tokens())
        .await
        .unwrap();
    assert!(!sync.status().syncing);
}

#[tokio::test(flavor = "multi_thread")]
async fn syncing_needs_a_sign_in() {
    let store = Arc::new(Store::in_memory().unwrap());
    let sync = JuneSync::with_parts(
        store.clone(),
        Arc::new(InMemorySecretStore::new()),
        Arc::new(SharedState::new(Box::new(MemoryStateStore::default()))),
        Arc::new(StoreLibrary::new(store)),
        tokio::runtime::Handle::current(),
        Arc::new(Endpoint),
        Arc::new(FakeConnect(FakeJune::new())),
    );
    assert!(sync.start_syncing().await.is_err());
    assert!(!sync.status().syncing);
}
