//! June mode in the app's graph (`.plans/2026-12-11-june-sync.md`): the
//! [`JuneSync`] built over the store and the secret store, the delivery
//! coordinator that adds its `june` destination while signed in, and
//! [`HostJune`], the host's [`June`] service over it. Local mode, the
//! default, builds all of it and starts nothing: no call reaches June
//! before a sign-in.

use std::sync::Arc;

use chrono::Utc;
use steno_adapters::DeliveryCoordinator;
use steno_bridge::{JuneConsentKind, JuneConsentStatements, JuneSignInMethod};
use steno_core::protocols::BoundaryResult;
use steno_core::{AudioRetention, DeliveryStatus, SecretStore, StenoPaths, Store};
use steno_host::services::{June, JuneState, JuneVoice, Opener};
use steno_june::local::StoreLibrary;
use steno_june::state::{FileStateStore, SharedState};
use steno_june::transport::DeviceInfo;
use steno_june::wire::{CONSENT_STATEMENT, ConsentKind, OWN_VOICE_STATEMENT, STATEMENT_VERSION};
use steno_june::{JuneSync, SignInMethod};
use uuid::Uuid;

use crate::block_on;

/// June mode over the app's store and secrets, its state in
/// `june-sync.json` beside the database. Inert until
/// [`JuneSync::start`].
#[must_use]
pub fn june_sync(
    store: &Arc<Store>,
    secrets: &Arc<dyn SecretStore>,
    paths: &StenoPaths,
    version: &str,
    runtime: &tokio::runtime::Handle,
) -> Arc<JuneSync> {
    let state = Arc::new(SharedState::new(Box::new(
        FileStateStore::in_support_directory(&paths.support_directory),
    )));
    JuneSync::new(
        store.clone(),
        secrets.clone(),
        state,
        Arc::new(StoreLibrary::new(store.clone())),
        DeviceInfo {
            name: whoami::devicename()
                .ok()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| "Steno".to_owned()),
            platform: std::env::consts::OS.to_owned(),
            app_version: version.to_owned(),
        },
        runtime.clone(),
    )
}

/// The delivery coordinator over the settings' destinations, June's
/// included while June mode runs.
#[must_use]
pub fn delivery_coordinator(
    store: &Arc<Store>,
    june: Option<&Arc<JuneSync>>,
) -> DeliveryCoordinator {
    let Some(june) = june.cloned() else {
        return DeliveryCoordinator::new(store.clone());
    };
    DeliveryCoordinator::with_destinations(
        store.clone(),
        Box::new(move |settings| {
            let mut destinations = DeliveryCoordinator::destinations_for(settings);
            destinations.extend(june.destination_for(settings));
            destinations
        }),
        Box::new(Utc::now),
    )
}

/// Whether a meeting the sync loop just delivered to June still owes its
/// audio the deferred retention stamp: a finite rule, no expiry yet, and
/// every delivery done. The stamp is the pipeline's
/// (`ProcessingPipeline::redeliver`); without this the audio of a meeting
/// whose first June delivery failed would never expire.
#[must_use]
pub fn retention_owed(store: &Store, meeting_id: Uuid) -> bool {
    let Ok(Some(asset)) = store.asset(meeting_id) else {
        return false;
    };
    asset.retention != AudioRetention::KeepForever
        && asset.expires_at.is_none()
        && store.deliveries(meeting_id).is_ok_and(|rows| {
            rows.iter()
                .all(|row| row.status == DeliveryStatus::Delivered)
        })
}

/// The host's [`June`] over [`JuneSync`].
pub struct HostJune {
    pub sync: Arc<JuneSync>,
    pub store: Arc<Store>,
    pub opener: Arc<dyn Opener>,
}

fn method(method: JuneSignInMethod) -> SignInMethod {
    match method {
        JuneSignInMethod::Email => SignInMethod::Email,
        JuneSignInMethod::Google => SignInMethod::Google,
        JuneSignInMethod::Microsoft => SignInMethod::Microsoft,
    }
}

fn consent_kind(kind: JuneConsentKind) -> ConsentKind {
    match kind {
        JuneConsentKind::Own => ConsentKind::Own,
        JuneConsentKind::Confirmed => ConsentKind::Confirmed,
    }
}

impl June for HostJune {
    fn state(&self) -> JuneState {
        let status = self.sync.status();
        JuneState {
            signed_in: status.signed_in,
            syncing: status.syncing,
            meetings_to_sync: u32::try_from(status.sync.meetings_to_sync).unwrap_or(u32::MAX),
            signing_in: status.signing_in,
            email: status
                .account
                .as_ref()
                .and_then(|account| account.email.clone()),
            name: status.account.and_then(|account| account.name),
            needs_sign_in: status.sync.needs_sign_in,
            last_synced_at: status.sync.last_synced_at,
            sync_error: status.sync.last_error,
            voices_revision: status.profiles_fingerprint,
        }
    }

    fn sign_in(&self, chosen: JuneSignInMethod) -> BoundaryResult<()> {
        let opener = self.opener.clone();
        let open = move |url: &str| opener.open_url(url);
        block_on(
            self.sync.runtime(),
            self.sync.sign_in(method(chosen), &open),
        )?;
        Ok(())
    }

    fn cancel_sign_in(&self) {
        self.sync.cancel_sign_in();
    }

    fn sign_out(&self) -> BoundaryResult<()> {
        block_on(self.sync.runtime(), self.sync.sign_out())
    }

    fn start_sync(&self) -> BoundaryResult<()> {
        block_on(self.sync.runtime(), self.sync.start_syncing())
    }

    fn stop_sync(&self) -> BoundaryResult<()> {
        block_on(self.sync.runtime(), self.sync.stop_syncing())
    }

    fn voices(&self) -> Vec<JuneVoice> {
        let (persons, self_id) = match (
            self.store.persons(),
            self.store
                .settings()
                .map(|settings| settings.self_person_id),
        ) {
            (Ok(persons), Ok(self_id)) => (persons, self_id),
            (Err(error), _) | (_, Err(error)) => {
                tracing::warn!("June's voice list could not be read: {error}");
                return Vec::new();
            }
        };
        self.sync
            .voice_profiles(&persons, self_id)
            .into_iter()
            .map(|row| JuneVoice {
                person_id: row.person_id,
                name: row.display_name,
                is_me: row.is_self,
                consent: row.consent.map(|consent| match consent.kind {
                    ConsentKind::Own => JuneConsentKind::Own,
                    ConsentKind::Confirmed => JuneConsentKind::Confirmed,
                }),
                in_june: row.in_june,
            })
            .collect()
    }

    fn set_consent(&self, person_id: Uuid, consent: Option<JuneConsentKind>) {
        self.sync.set_consent(person_id, consent.map(consent_kind));
    }

    fn meeting_deleted(&self, meeting_id: Uuid) {
        self.sync.meeting_deleted_here(meeting_id);
    }

    fn statements(&self) -> JuneConsentStatements {
        JuneConsentStatements {
            version: STATEMENT_VERSION.to_owned(),
            own: OWN_VOICE_STATEMENT.to_owned(),
            confirmed: CONSENT_STATEMENT.to_owned(),
        }
    }
}
