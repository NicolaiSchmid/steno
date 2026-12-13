//! What the sync remembers between launches, in `june-sync.json` under the
//! support directory (not the shared database, so the Swift app's schema
//! and its settings rewrite stay untouched): the device id, the account,
//! the deletions still to send or to carry out, the consents and what
//! each profile last looked like on either side. Written atomically after
//! every change; a file that cannot be read starts over with a new device
//! id, which June treats as a new device.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::transport::Account;
use crate::wire::Consent;

/// One profile's sync state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileState {
    /// The recorded consent; without one the profile stays on the computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<Consent>,
    /// [`crate::wire::Profile::content_hash`] of what June last accepted
    /// from this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploaded_hash: Option<String>,
    /// The revision June last reported or accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
}

/// The file's content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    /// This computer's id in June, made once.
    #[serde(rename = "deviceID")]
    pub device_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// The deployment the bookkeeping below belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployment: Option<String>,
    /// The user agreed to sync with June after signing in: the loop runs
    /// and every ready meeting goes. Signed in without it, nothing is sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub syncing: bool,
    /// Meetings deleted in Steno whose `deleteMeeting` has not gone
    /// through: never sent again, retried until June confirms.
    #[serde(default)]
    pub deleted_here: BTreeSet<Uuid>,
    /// Meetings June deleted that are still on this computer (busy when
    /// the deletion came) or not yet acknowledged.
    #[serde(default)]
    pub deleted_in_june: BTreeSet<Uuid>,
    /// Files of meetings June deleted that could not be removed yet; the
    /// deletion is acknowledged once they are gone.
    #[serde(default)]
    pub leftover_files: BTreeMap<Uuid, Vec<PathBuf>>,
    /// Profiles whose consent was withdrawn here, until `deleteProfile`
    /// went through.
    #[serde(default)]
    pub profiles_deleted_here: BTreeSet<Uuid>,
    /// Profiles June deleted, applied here, not yet acknowledged.
    #[serde(default)]
    pub profiles_deleted_in_june: BTreeSet<Uuid>,
    #[serde(default)]
    pub profiles: BTreeMap<Uuid, ProfileState>,
}

impl SyncState {
    #[must_use]
    pub fn new() -> Self {
        SyncState {
            device_id: Uuid::new_v4(),
            account: None,
            deployment: None,
            syncing: false,
            deleted_here: BTreeSet::new(),
            deleted_in_june: BTreeSet::new(),
            leftover_files: BTreeMap::new(),
            profiles_deleted_here: BTreeSet::new(),
            profiles_deleted_in_june: BTreeSet::new(),
            profiles: BTreeMap::new(),
        }
    }

    /// Whether the meeting must not be sent: deleted on either side.
    #[must_use]
    pub fn is_deleted(&self, meeting_id: Uuid) -> bool {
        self.deleted_here.contains(&meeting_id) || self.deleted_in_june.contains(&meeting_id)
    }

    /// Records the account and deployment a session syncs with. Another
    /// account or deployment than the one remembered starts over (as
    /// [`SyncState::sign_out`]): its consents, revisions and queued
    /// deletions belong to the previous one. True when it started over.
    pub fn enter(&mut self, account: &Account, deployment: &str) -> bool {
        let switched = self.account.as_ref().is_some_and(|previous| {
            previous.user_id != account.user_id || self.deployment.as_deref() != Some(deployment)
        });
        if switched {
            self.sign_out();
        }
        self.account = Some(account.clone());
        self.deployment = Some(deployment.to_owned());
        switched
    }

    /// Sign-out: everything but the device id goes, the consents too: they
    /// were given for the account signed in then, and the next sign-in may
    /// be another one.
    pub fn sign_out(&mut self) {
        *self = SyncState {
            device_id: self.device_id,
            ..SyncState::new()
        };
    }
}

impl Default for SyncState {
    fn default() -> Self {
        Self::new()
    }
}

/// Where the state lives.
pub trait StateStore: Send + Sync {
    fn load(&self) -> SyncState;
    fn save(&self, state: &SyncState) -> std::io::Result<()>;
}

/// `june-sync.json` beside the database.
pub struct FileStateStore {
    path: PathBuf,
}

impl FileStateStore {
    pub const FILE_NAME: &'static str = "june-sync.json";

    #[must_use]
    pub fn in_support_directory(support: &Path) -> Self {
        FileStateStore {
            path: support.join(Self::FILE_NAME),
        }
    }

    /// The state at `path`.
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        FileStateStore { path }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl StateStore for FileStateStore {
    fn load(&self) -> SyncState {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(
                    "{} is unreadable, starting over: {error}",
                    self.path.display()
                );
                SyncState::new()
            }),
            Err(_) => SyncState::new(),
        }
    }

    fn save(&self, state: &SyncState) -> std::io::Result<()> {
        let text = steno_core::json::to_canonical_string(state)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = self.path.with_extension("json.tmp");
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, &self.path)
    }
}

/// In memory, for the tests and the `steno june` command.
#[derive(Default)]
pub struct MemoryStateStore {
    state: Mutex<Option<SyncState>>,
}

impl StateStore for MemoryStateStore {
    fn load(&self) -> SyncState {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert_with(SyncState::new)
            .clone()
    }

    fn save(&self, state: &SyncState) -> std::io::Result<()> {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state.clone());
        Ok(())
    }
}

/// The state behind one lock, saved after every change.
pub struct SharedState {
    store: Box<dyn StateStore>,
    state: Mutex<SyncState>,
}

impl SharedState {
    #[must_use]
    pub fn new(store: Box<dyn StateStore>) -> Self {
        let state = store.load();
        let shared = SharedState {
            store,
            state: Mutex::new(state),
        };
        // Written at once, so a new device id stays the same.
        if let Err(error) = shared.store.save(&shared.lock()) {
            tracing::warn!("June sync state could not be saved: {error}");
        }
        shared
    }

    /// A copy of the state now.
    #[must_use]
    pub fn get(&self) -> SyncState {
        self.lock().clone()
    }

    /// Reads a part of the state.
    pub fn read<T>(&self, read: impl FnOnce(&SyncState) -> T) -> T {
        read(&self.lock())
    }

    /// Changes the state and saves it; a failed save is logged, and the
    /// change holds in memory until the next save.
    pub fn update<T>(&self, change: impl FnOnce(&mut SyncState) -> T) -> T {
        let mut state = self.lock();
        let before = state.clone();
        let outcome = change(&mut state);
        if *state != before
            && let Err(error) = self.store.save(&state)
        {
            tracing::warn!("June sync state could not be saved: {error}");
        }
        outcome
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SyncState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;

    use super::*;
    use crate::wire::ConsentKind;

    #[test]
    fn the_file_keeps_the_device_and_the_bookkeeping() {
        let folder = tempfile::tempdir().unwrap();
        let first = SharedState::new(Box::new(FileStateStore::in_support_directory(
            folder.path(),
        )));
        let device = first.get().device_id;
        let meeting = Uuid::from_u128(7);
        first.update(|state| {
            state.deleted_here.insert(meeting);
            state.profiles.insert(
                Uuid::from_u128(9),
                ProfileState {
                    consent: Some(Consent {
                        kind: ConsentKind::Own,
                        statement_version: "v".to_owned(),
                        confirmed_at: DateTime::UNIX_EPOCH,
                    }),
                    ..ProfileState::default()
                },
            );
        });
        let again = SharedState::new(Box::new(FileStateStore::in_support_directory(
            folder.path(),
        )));
        assert_eq!(again.get(), first.get());
        assert_eq!(again.get().device_id, device);
        assert!(again.get().is_deleted(meeting));
    }

    #[test]
    fn a_new_device_id_is_written_at_once() {
        let folder = tempfile::tempdir().unwrap();
        let first = SharedState::new(Box::new(FileStateStore::in_support_directory(
            folder.path(),
        )))
        .get()
        .device_id;
        let again = SharedState::new(Box::new(FileStateStore::in_support_directory(
            folder.path(),
        )))
        .get()
        .device_id;
        assert_eq!(first, again);
    }

    #[test]
    fn an_unreadable_file_starts_over() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(FileStateStore::FILE_NAME), "{").unwrap();
        let state = FileStateStore::in_support_directory(folder.path()).load();
        assert!(state.deleted_here.is_empty());
    }

    #[test]
    fn sign_out_keeps_the_device_only() {
        let mut state = SyncState::new();
        let device = state.device_id;
        state.account = Some(Account {
            user_id: "u".to_owned(),
            email: None,
            name: None,
        });
        state.deleted_in_june.insert(Uuid::from_u128(1));
        state.profiles.insert(
            Uuid::from_u128(2),
            ProfileState {
                consent: Some(Consent {
                    kind: ConsentKind::Confirmed,
                    statement_version: "v".to_owned(),
                    confirmed_at: DateTime::UNIX_EPOCH,
                }),
                uploaded_hash: Some("h".to_owned()),
                revision: Some(3),
            },
        );
        state.sign_out();
        assert_eq!(state.device_id, device);
        assert!(state.account.is_none() && state.deleted_in_june.is_empty());
        assert!(state.profiles.is_empty());
    }
}
