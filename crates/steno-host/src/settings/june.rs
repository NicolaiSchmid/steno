//! June mode in Settings and onboarding: the account, the sync's state and
//! the consent per voice profile (`.plans/2026-12-11-june-sync.md`). Built
//! only when the services offer June ([`Services::june`]); without it the
//! topic is never published and the page shows local mode alone.

use steno_bridge::{JuneAccount, JuneSettingsSnapshot, JuneVoiceProfile};

use super::SectionError;
use crate::services::{JuneState, JuneVoice, Services};

#[derive(Debug, Default)]
pub struct JuneSettingsViewModel {
    pub state: JuneState,
    pub voices: Vec<JuneVoice>,
    pub errors: SectionError,
}

/// The section's line when the sign-in did not finish.
pub const SIGN_IN_FAILED: &str = "Steno could not sign in to June.";
/// The section's line when the sign-out did not finish.
pub const SIGN_OUT_FAILED: &str = "Steno could not sign out of June.";
/// The section's line when syncing did not start.
pub const START_SYNC_FAILED: &str = "Steno could not start syncing with June.";
/// The section's line when syncing did not stop.
pub const STOP_SYNC_FAILED: &str = "Steno could not stop syncing with June.";

impl JuneSettingsViewModel {
    /// The account and sync state as the service has them now; true when
    /// they moved.
    pub fn refresh(&mut self, services: &Services) -> bool {
        let Some(june) = &services.june else {
            return false;
        };
        let state = june.state();
        let changed = state != self.state;
        if state.voices_revision != self.state.voices_revision {
            self.voices = june.voices();
        }
        self.state = state;
        changed
    }

    /// The voices from the store, with their consents.
    pub fn load_voices(&mut self, services: &Services) {
        if let Some(june) = &services.june {
            self.voices = june.voices();
        }
    }

    /// A finished sign-in or sign-out: its error, if any, and the state
    /// after it.
    pub fn finish(
        &mut self,
        outcome: steno_core::protocols::BoundaryResult<()>,
        failed: &str,
        services: &Services,
    ) {
        match outcome {
            Ok(()) => self.errors.clear(),
            Err(error) => self.errors.fail(failed, error),
        }
        self.refresh(services);
        self.load_voices(services);
    }

    /// The sidebar's line.
    #[must_use]
    pub fn subtitle(&self) -> String {
        if !self.state.signed_in {
            return "Local only".to_owned();
        }
        match (&self.state.email, &self.state.name) {
            (Some(email), _) => format!("Signed in as {email}"),
            (None, Some(name)) => format!("Signed in as {name}"),
            (None, None) => "Signed in".to_owned(),
        }
    }
}

/// The `settings.june` snapshot; `None` where the host offers no June.
#[must_use]
pub fn snapshot(
    model: &JuneSettingsViewModel,
    services: &Services,
) -> Option<JuneSettingsSnapshot> {
    let june = services.june.as_ref()?;
    let state = &model.state;
    Some(JuneSettingsSnapshot {
        subtitle: model.subtitle(),
        signed_in: state.signed_in,
        syncing: state.signed_in && state.syncing,
        meetings_to_sync: if state.signed_in && state.syncing {
            state.meetings_to_sync
        } else {
            0
        },
        signing_in: state.signing_in,
        account: (state.signed_in && (state.email.is_some() || state.name.is_some())).then(|| {
            JuneAccount {
                email: state.email.clone(),
                name: state.name.clone(),
            }
        }),
        needs_sign_in: state.signed_in && state.needs_sign_in,
        last_synced_at: state.last_synced_at.filter(|_| state.signed_in),
        sync_error: state.sync_error.clone().filter(|_| state.signed_in),
        // Consents are sent by the sync: asked for only while syncing.
        profiles: if state.signed_in && state.syncing {
            model
                .voices
                .iter()
                .map(|voice| JuneVoiceProfile {
                    person_id: voice.person_id,
                    name: voice.name.clone(),
                    is_me: voice.is_me,
                    consent: voice.consent,
                    in_june: voice.in_june,
                })
                .collect()
        } else {
            Vec::new()
        },
        statements: june.statements(),
        error: model.errors.error.clone(),
        error_details: model.errors.details.clone(),
    })
}
