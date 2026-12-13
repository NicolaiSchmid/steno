//! [`JuneSync`]: June mode for the app. It signs in and out, persists the
//! mode in the settings (`june`), and once the user agreed to sync
//! (`.plans/2026-12-13-june-full-sync.md`) runs the sync loop and hands the
//! delivery coordinator the `june` destination. Local mode, the default,
//! and a sign-in without that agreement never start the loop and make no
//! call to June.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use steno_core::protocols::BoundaryResult;
use steno_core::{Destination, Person, SecretStore, Settings, Store};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::auth::{
    AuthError, Pkce, SignInMethod, TokenEndpoint, WorkosTokenEndpoint, authorize_url,
};
use crate::config::JuneEndpoints;
use crate::destination::JuneDestination;
use crate::engine::{Connect, Link, RedeliveredHook, SyncStatus};
use crate::local::LocalLibrary;
use crate::loopback::Loopback;
use crate::session::{Session, TokenSource};
use crate::state::SharedState;
use crate::transport::{Account, CallError, ConvexTransport, DeviceInfo, JuneApi};
use crate::wire::{Consent, ConsentKind};

/// How long sign-out waits for the loop's step under way before it drops
/// it.
pub const STOP_PATIENCE: Duration = Duration::from_secs(10);

/// How long the browser has to come back.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// What Settings and onboarding show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JuneStatus {
    /// Signed in: June mode.
    pub signed_in: bool,
    /// Signed in and the user agreed to sync: the loop runs and every
    /// ready meeting goes to June.
    pub syncing: bool,
    /// A sign-in is waiting for the browser.
    pub signing_in: bool,
    pub account: Option<Account>,
    pub sync: SyncStatus,
    /// The deployment signed in to.
    pub deployment: Option<String>,
    /// Moves whenever a consent or a profile's sync state changes, so the
    /// settings reload the voice rows the loop changed in the background.
    pub profiles_fingerprint: u64,
}

/// One person with a voice, for the consent question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceProfileRow {
    pub person_id: Uuid,
    pub display_name: String,
    /// The person is "me".
    pub is_self: bool,
    pub consent: Option<Consent>,
    /// June has this profile (it went up or came down).
    pub in_june: bool,
}

struct Running {
    link: Arc<Link>,
    destination: Arc<JuneDestination>,
    stop: Arc<Notify>,
    session: Arc<Session>,
    task: tokio::task::JoinHandle<()>,
}

/// June mode.
pub struct JuneSync {
    store: Arc<Store>,
    secrets: Arc<dyn SecretStore>,
    state: Arc<SharedState>,
    local: Arc<dyn LocalLibrary>,
    device: DeviceInfo,
    runtime: tokio::runtime::Handle,
    running: Mutex<Option<Running>>,
    sign_in: Mutex<Option<Arc<Notify>>>,
    /// Moves on every sign-out; a sign-in started before it does not finish.
    /// Held while a sign-in finishes or a sign-out runs, so the two never
    /// interleave.
    lifecycle: tokio::sync::Mutex<u64>,
    redelivered: Mutex<Option<RedeliveredHook>>,
    /// Builds the token endpoint for a deployment's client; replaced in
    /// tests.
    token_endpoint: Box<MakeTokenEndpoint>,
    /// Opens a connection for the loop; replaced in tests.
    connector: Box<MakeConnect>,
}

type MakeTokenEndpoint =
    dyn Fn(&JuneEndpoints) -> Result<Arc<dyn TokenEndpoint>, AuthError> + Send + Sync;
type MakeConnect =
    dyn Fn(&JuneEndpoints, Arc<dyn TokenSource>, Uuid) -> Arc<dyn Connect> + Send + Sync;

/// The Convex client as the loop's connection.
struct ConvexConnect {
    deployment: String,
    tokens: Arc<dyn TokenSource>,
    device_id: Uuid,
}

#[async_trait::async_trait]
impl Connect for ConvexConnect {
    async fn connect(&self) -> Result<JuneApi, CallError> {
        let transport = ConvexTransport::connect(&self.deployment, self.tokens.clone()).await?;
        Ok(JuneApi::new(Arc::new(transport), self.device_id))
    }
}

impl JuneSync {
    /// June mode over the app's store, secrets and the state in `state`.
    /// Does nothing until [`JuneSync::start`].
    #[must_use]
    pub fn new(
        store: Arc<Store>,
        secrets: Arc<dyn SecretStore>,
        state: Arc<SharedState>,
        local: Arc<dyn LocalLibrary>,
        device: DeviceInfo,
        runtime: tokio::runtime::Handle,
    ) -> Arc<Self> {
        Arc::new(JuneSync {
            store,
            secrets,
            state,
            local,
            device,
            runtime,
            running: Mutex::new(None),
            sign_in: Mutex::new(None),
            lifecycle: tokio::sync::Mutex::new(0),
            redelivered: Mutex::new(None),
            token_endpoint: Box::new(|endpoints| {
                Ok(Arc::new(WorkosTokenEndpoint::new(endpoints.clone())?)
                    as Arc<dyn TokenEndpoint>)
            }),
            connector: Box::new(|endpoints, tokens, device_id| {
                Arc::new(ConvexConnect {
                    deployment: endpoints.convex_url.clone(),
                    tokens,
                    device_id,
                }) as Arc<dyn Connect>
            }),
        })
    }

    /// [`JuneSync::new`] with its own token endpoint and connection, for
    /// tests.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_parts(
        store: Arc<Store>,
        secrets: Arc<dyn SecretStore>,
        state: Arc<SharedState>,
        local: Arc<dyn LocalLibrary>,
        runtime: tokio::runtime::Handle,
        token_endpoint: Arc<dyn TokenEndpoint>,
        connect: Arc<dyn Connect>,
    ) -> Arc<Self> {
        Arc::new(JuneSync {
            store,
            secrets,
            state,
            local,
            device: DeviceInfo {
                name: "Test".to_owned(),
                platform: "test".to_owned(),
                app_version: "0".to_owned(),
            },
            runtime,
            running: Mutex::new(None),
            sign_in: Mutex::new(None),
            lifecycle: tokio::sync::Mutex::new(0),
            redelivered: Mutex::new(None),
            token_endpoint: Box::new(move |_| Ok(token_endpoint.clone())),
            connector: Box::new(move |_, _, _| connect.clone()),
        })
    }

    fn running(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the loop when the settings say June mode, the user agreed to
    /// sync and it is not running. A failure to start is logged; local mode
    /// is unaffected.
    pub fn start(&self) {
        if !self.state.read(|state| state.syncing) {
            return;
        }
        let settings = match self.store.settings() {
            Ok(settings) => settings,
            Err(error) => {
                tracing::warn!("June mode could not read the settings: {error}");
                return;
            }
        };
        let Some(june) = settings.june else {
            return;
        };
        let mut running = self.running();
        if running.is_some() {
            return;
        }
        let endpoints = JuneEndpoints::from_settings(&june);
        let endpoint = match (self.token_endpoint)(&endpoints) {
            Ok(endpoint) => endpoint,
            Err(error) => {
                tracing::warn!("June mode could not start: {error}");
                return;
            }
        };
        let session = Arc::new(Session::new(endpoint, self.secrets.clone()));
        let link = Link::new(
            endpoints.convex_url.clone(),
            self.state.clone(),
            self.local.clone(),
        );
        if let Some(hook) = self
            .redelivered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            link.on_redelivered(hook);
        }
        let destination = Arc::new(JuneDestination::new(link.clone()));
        let stop = Arc::new(Notify::new());
        let device_id = self.state.read(|state| state.device_id);
        let connect = (self.connector)(&endpoints, session.clone(), device_id);
        let task = self.runtime.spawn(link.clone().run(
            connect,
            self.device.clone(),
            destination.clone(),
            stop.clone(),
        ));
        *running = Some(Running {
            link,
            destination,
            stop,
            session,
            task,
        });
    }

    /// Stops the loop and waits until it ended: a call under way is
    /// dropped at its next wait, so nothing reaches June and nothing is
    /// written to the state after this returns. The mode stays as the
    /// settings say.
    pub async fn stop(&self) {
        let running = self.running().take();
        if let Some(running) = running {
            // The loop ends at its next turn, after the step under way (a
            // local deletion, a voice saved) finished with its
            // bookkeeping; one still waiting for June after
            // `STOP_PATIENCE` is dropped.
            running.stop.notify_one();
            let mut task = running.task;
            if tokio::time::timeout(STOP_PATIENCE, &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
            // A local change the abort cut off finishes with its
            // bookkeeping first.
            running.link.settle().await;
            // A pipeline delivery may still be sending through the
            // destination: wait for it, and refuse the next.
            running.link.close().await;
        }
    }

    /// Syncs with June from now on, as the user agreed after signing in:
    /// remembered across launches, the loop starts and sends every ready
    /// meeting. Refused while signed out.
    pub async fn start_syncing(&self) -> BoundaryResult<()> {
        let _lifecycle = self.lifecycle.lock().await;
        let signed_in = self
            .store
            .settings()
            .is_ok_and(|settings| settings.june.is_some());
        if !signed_in {
            return Err("Steno is not signed in to June.".into());
        }
        self.state.update(|state| state.syncing = true);
        self.start();
        Ok(())
    }

    /// Stops syncing and stays signed in: the loop stops, and the June
    /// delivery rows go, so syncing again compares every meeting with June
    /// afresh. The meetings already in June stay there.
    pub async fn stop_syncing(&self) -> BoundaryResult<()> {
        let _lifecycle = self.lifecycle.lock().await;
        self.state.update(|state| state.syncing = false);
        self.stop().await;
        self.local.forget_june_deliveries().await
    }

    /// The `june` destination while June mode runs; `None` in local mode.
    #[must_use]
    pub fn destination_for(&self, settings: &Settings) -> Option<Arc<dyn Destination>> {
        settings.june.as_ref()?;
        self.running()
            .as_ref()
            .map(|running| running.destination.clone() as Arc<dyn Destination>)
    }

    /// Signs in through the system browser: `open` opens the page, the
    /// loopback listener takes the answer. On success the mode is saved
    /// and the loop starts.
    pub async fn sign_in(
        &self,
        method: SignInMethod,
        open: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<Account, AuthError> {
        let endpoints = JuneEndpoints::for_new_sign_in();
        let cancel = Arc::new(Notify::new());
        // One attempt at a time: a new one cancels the one before.
        if let Some(previous) = self
            .sign_in
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(cancel.clone())
        {
            previous.notify_one();
        }
        let outcome = self.sign_in_with(&endpoints, method, open, &cancel).await;
        let mut current = self.sign_in.lock().unwrap_or_else(PoisonError::into_inner);
        if current
            .as_ref()
            .is_some_and(|slot| Arc::ptr_eq(slot, &cancel))
        {
            *current = None;
        }
        outcome
    }

    async fn sign_in_with(
        &self,
        endpoints: &JuneEndpoints,
        method: SignInMethod,
        open: &(dyn Fn(&str) + Send + Sync),
        cancel: &Notify,
    ) -> Result<Account, AuthError> {
        let generation = *self.lifecycle.lock().await;
        let pkce = Pkce::new();
        let loopback = Loopback::bind(&endpoints.redirect_ports).await?;
        let redirect_uri = loopback.redirect_uri();
        let url = authorize_url(endpoints, method, &redirect_uri, &pkce)?;
        open(url.as_str());
        let code = tokio::select! {
            code = loopback.code(&pkce.state) => code?,
            () = tokio::time::sleep(SIGN_IN_TIMEOUT) => {
                return Err(AuthError::TimedOut(SIGN_IN_TIMEOUT.as_secs() / 60));
            }
            () = cancel.notified() => return Err(AuthError::Cancelled),
        };
        let endpoint = (self.token_endpoint)(endpoints)?;
        let tokens = tokio::select! {
            tokens = endpoint.exchange_code(&code, &pkce.verifier, &redirect_uri) => tokens?,
            () = cancel.notified() => return Err(AuthError::Cancelled),
        };
        let lifecycle = self.lifecycle.lock().await;
        let superseded = !self
            .sign_in
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|slot| std::ptr::eq(Arc::as_ptr(slot), cancel));
        if *lifecycle != generation || superseded {
            // Signed out while the browser was open: this sign-in is void.
            return Err(AuthError::Cancelled);
        }
        self.finish(endpoints, endpoint, &tokens).await
    }

    /// Stores a sign-in's tokens, saves the mode and starts the loop.
    pub async fn finish_sign_in(
        &self,
        endpoints: &JuneEndpoints,
        endpoint: Arc<dyn TokenEndpoint>,
        tokens: &crate::auth::Tokens,
    ) -> Result<Account, AuthError> {
        let _lifecycle = self.lifecycle.lock().await;
        self.finish(endpoints, endpoint, tokens).await
    }

    /// [`JuneSync::finish_sign_in`] under the lifecycle lock.
    async fn finish(
        &self,
        endpoints: &JuneEndpoints,
        endpoint: Arc<dyn TokenEndpoint>,
        tokens: &crate::auth::Tokens,
    ) -> Result<Account, AuthError> {
        self.stop().await;
        let session = Session::new(endpoint, self.secrets.clone());
        session.begin(tokens).await?;
        let account = tokens.user.clone().map_or_else(
            || Account {
                user_id: crate::auth::jwt_claims(&tokens.access_token)
                    .and_then(|claims| claims.get("sub")?.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                email: None,
                name: None,
            },
            |user| Account {
                user_id: user.id,
                email: user.email,
                name: user.name,
            },
        );
        let settings = endpoints.to_settings();
        let store = self.store.clone();
        store
            .writing(move |store| {
                let mut stored = store.settings()?;
                stored.june = Some(settings);
                store.save_settings(&stored)
            })
            .await
            .map_err(|error| AuthError::Storage(error.to_string()))?;
        let fresh = self.state.update(|state| {
            let new = state.account.is_none();
            state.enter(&account, &endpoints.convex_url) || new
        });
        if fresh {
            // A new sign-in or another account: no June row from before
            // belongs to it (a delivery that ended after the last sign-out
            // may have left one), so nothing is retried or taken as
            // delivered; meetings go to it afresh. Signing in again as the
            // same account keeps the rows.
            self.local
                .forget_june_deliveries()
                .await
                .map_err(|error| AuthError::Storage(error.to_string()))?;
        }
        self.start();
        Ok(account)
    }

    /// Calls `hook` with each meeting the loop delivered after its June
    /// delivery had failed or waited (see [`Link::on_redelivered`]).
    pub fn on_redelivered(&self, hook: RedeliveredHook) {
        *self
            .redelivered
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// Cancels a sign-in waiting for the browser.
    pub fn cancel_sign_in(&self) {
        if let Some(cancel) = self
            .sign_in
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            cancel.notify_one();
        }
    }

    /// Signs out: the loop stops, the refresh token and the sync's
    /// bookkeeping go, the settings return to local mode. Every meeting
    /// and voice on this computer stays.
    pub async fn sign_out(&self) -> BoundaryResult<()> {
        // A sign-in waiting for the browser or exchanging its code ends here.
        let mut lifecycle = self.lifecycle.lock().await;
        *lifecycle += 1;
        self.cancel_sign_in();
        let session = self
            .running()
            .as_ref()
            .map(|running| running.session.clone());
        self.stop().await;
        match session {
            Some(session) => session.end().await?,
            None => {
                self.secrets
                    .set_secret(&crate::session::refresh_token_key(), None)
                    .await?;
            }
        }
        self.state.update(crate::state::SyncState::sign_out);
        self.local.forget_june_deliveries().await?;
        let store = self.store.clone();
        store
            .writing(|store| {
                let mut stored = store.settings()?;
                stored.june = None;
                store.save_settings(&stored)
            })
            .await?;
        Ok(())
    }

    /// The mode, the account and the sync's state.
    #[must_use]
    pub fn status(&self) -> JuneStatus {
        let settings = self.store.settings().ok();
        let signed_in = settings
            .as_ref()
            .is_some_and(|settings| settings.june.is_some());
        let running = self.running();
        JuneStatus {
            signed_in,
            syncing: signed_in && self.state.read(|state| state.syncing),
            signing_in: self
                .sign_in
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some(),
            account: self.state.read(|state| state.account.clone()),
            sync: running
                .as_ref()
                .map(|running| running.link.status())
                .unwrap_or_default(),
            deployment: settings.and_then(|settings| settings.june.map(|june| june.convex_url)),
            profiles_fingerprint: self.state.read(|state| {
                use std::hash::{Hash as _, Hasher as _};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                state.profiles.hash(&mut hasher);
                state.profiles_deleted_here.hash(&mut hasher);
                hasher.finish()
            }),
        }
    }

    /// The user deleted a meeting here. Signed in but not syncing, the
    /// deletion is remembered and goes once syncing starts (June may have
    /// the meeting from an earlier sync).
    pub fn meeting_deleted_here(&self, meeting_id: Uuid) {
        if let Some(running) = self.running().as_ref() {
            running.link.meeting_deleted_here(meeting_id);
        } else {
            self.state.update(|state| {
                if state.account.is_some() {
                    state.deleted_in_june.remove(&meeting_id);
                    state.deleted_here.insert(meeting_id);
                }
            });
        }
    }

    /// Records or withdraws a person's consent; see [`Link::set_consent`].
    pub fn set_consent(&self, person_id: Uuid, kind: Option<ConsentKind>) {
        if let Some(running) = self.running().as_ref() {
            running.link.set_consent(person_id, kind);
        } else {
            tracing::info!("consent ignored outside June mode");
        }
    }

    /// The persons with a voice and their consent, "me" first, then by
    /// name.
    pub fn voice_profiles(
        &self,
        persons: &[Person],
        self_id: Option<Uuid>,
    ) -> Vec<VoiceProfileRow> {
        let profiles = self.state.read(|state| state.profiles.clone());
        let mut rows: Vec<VoiceProfileRow> = persons
            .iter()
            .filter(|person| person.embedding.is_some())
            .map(|person| {
                let profile = profiles.get(&person.id);
                VoiceProfileRow {
                    person_id: person.id,
                    display_name: person.display_name.clone(),
                    is_self: Some(person.id) == self_id,
                    consent: profile.and_then(|profile| profile.consent.clone()),
                    in_june: profile.is_some_and(|profile| profile.revision.is_some()),
                }
            })
            .collect();
        rows.sort_by(|left, right| {
            right
                .is_self
                .cmp(&left.is_self)
                .then_with(|| left.display_name.cmp(&right.display_name))
        });
        rows
    }

    /// The runtime the loop runs on, for callers that block on a call.
    #[must_use]
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }
}
