//! The sync state machine, one [`Link`] per signed-in computer, shared by
//! the delivery destination ([`crate::JuneDestination`]) and the loop
//! ([`Link::run`]):
//!
//! - **Upload.** A finished meeting reaches June through the delivery
//!   coordinator's `june` row, at the same points as the Obsidian export
//!   (end of processing, summary re-run, renamed speakers, Re-export). A row
//!   left pending or failed is retried by the loop with backoff, not only
//!   at the next launch, and every ready meeting without a row (finished
//!   before syncing started, or while it was off) goes on the next pass.
//! - **Deletion in June.** `changes` reports a tombstone, or `putMeeting`
//!   answers `deleted`: the meeting's rows, audio and transcript go here
//!   (the vault note stays), then the deletion is acknowledged. A meeting
//!   recording or processing is retried on the next pass.
//! - **Deletion here.** The meeting's id is remembered, never sent again,
//!   and `deleteMeeting` is retried until June confirms.
//! - **Voice profiles.** A person's profile goes up only with a recorded
//!   consent, again whenever it changes; profiles June has and this
//!   computer does not, or in a newer revision, come down; a deletion on
//!   either side removes the voice here and in June, the person's name
//!   stays.

use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use futures_util::StreamExt as _;
use steno_core::{Delivery, DeliveryStatus, Person};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::destination::JuneDestination;
use crate::local::{DESTINATION_ID, LocalDelete, LocalLibrary};
use crate::state::{ProfileState, SharedState};
use crate::transport::{CallError, DeleteStatus, DeviceInfo, JuneApi};
use crate::wire::{Change, Changes, Consent, ConsentKind, ItemState, Profile, PutStatus};

/// What the settings show about the sync.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStatus {
    /// Connected and the last pass went through.
    pub connected: bool,
    /// When a pass last finished without an error.
    pub last_synced_at: Option<DateTime<Utc>>,
    /// The last pass's error, in words for the user.
    pub last_error: Option<String>,
    /// June stopped accepting the sign-in: the user signs in again.
    pub needs_sign_in: bool,
    /// Meetings the pass under way still has to send; the first sync of a
    /// large library counts down here.
    pub meetings_to_sync: usize,
}

/// The waits between passes after failures: 30 s doubling to 30 min, back
/// to 30 s after a pass that went through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    pub const FIRST: Duration = Duration::from_secs(30);
    pub const LONGEST: Duration = Duration::from_secs(30 * 60);
    /// The pass a healthy link runs on its own, for rows that failed
    /// while June was reachable.
    pub const HEALTHY: Duration = Duration::from_secs(5 * 60);

    #[must_use]
    pub fn new() -> Self {
        Backoff { failures: 0 }
    }

    /// The wait after one more failure.
    pub fn fail(&mut self) -> Duration {
        let wait = Self::FIRST
            .saturating_mul(1_u32 << self.failures.min(16))
            .min(Self::LONGEST);
        self.failures = self.failures.saturating_add(1);
        wait
    }

    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

/// The most ids of one kind `ackDeletions` takes in a call (June refuses
/// more with `too_many_ids`).
pub const ACK_BATCH: usize = 500;

/// How long a failed June row waits before a pass tries it again; a
/// pending row goes on the next pass. Long enough that a meeting June
/// refuses is not sent every few minutes, short enough that an outage
/// heals within the hour.
pub const FAILED_ROW_RETRY: TimeDelta = TimeDelta::minutes(10);

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

/// Told the meeting a pass delivered after its delivery failed or waited.
pub type RedeliveredHook = Arc<dyn Fn(Uuid) + Send + Sync>;

/// One signed-in computer's sync: the API (once connected), the local
/// library, the remembered state and the status the settings read.
pub struct Link {
    pub(crate) deployment: String,
    api: RwLock<Option<JuneApi>>,
    pub(crate) state: Arc<SharedState>,
    pub(crate) local: Arc<dyn LocalLibrary>,
    pub(crate) poke: Notify,
    status: Mutex<SyncStatus>,
    now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    /// Open until sign-out: every call the destination makes holds a read
    /// guard, so [`Link::close`] waits for the calls under way.
    calls: tokio::sync::RwLock<bool>,
    /// One delivery per meeting at a time, the coordinator's and the
    /// loop's alike, so an older export never lands after a newer one; a
    /// deletion of the meeting takes it too, so it follows the upload.
    deliveries: Mutex<std::collections::HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>,
    /// Told each meeting a pass delivered after it had failed or waited, so
    /// the app can finish what a delivery completes (the audio's deferred
    /// retention).
    redelivered: Mutex<Option<RedeliveredHook>>,
    /// Held by each local change the loop makes (a deletion June asked
    /// for, a voice saved or removed) for the change and its bookkeeping;
    /// [`Link::settle`] waits for them.
    local_changes: Arc<tokio::sync::RwLock<()>>,
}

impl Link {
    #[must_use]
    pub fn new(
        deployment: impl Into<String>,
        state: Arc<SharedState>,
        local: Arc<dyn LocalLibrary>,
    ) -> Arc<Self> {
        Self::with_clock(deployment, state, local, Box::new(Utc::now))
    }

    #[must_use]
    pub fn with_clock(
        deployment: impl Into<String>,
        state: Arc<SharedState>,
        local: Arc<dyn LocalLibrary>,
        now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Link {
            deployment: deployment.into(),
            api: RwLock::new(None),
            state,
            local,
            poke: Notify::new(),
            status: Mutex::new(SyncStatus::default()),
            now,
            calls: tokio::sync::RwLock::new(true),
            deliveries: Mutex::new(std::collections::HashMap::new()),
            redelivered: Mutex::new(None),
            local_changes: Arc::new(tokio::sync::RwLock::new(())),
        })
    }

    /// This computer's id in June.
    #[must_use]
    pub fn device_id(&self) -> Uuid {
        self.state.read(|state| state.device_id)
    }

    /// A copy of the remembered state.
    #[must_use]
    pub fn sync_state(&self) -> crate::state::SyncState {
        self.state.get()
    }

    /// Records the account the state belongs to, as a sign-in does.
    pub fn remember_account(&self, account: crate::transport::Account) {
        self.state.update(|state| state.account = Some(account));
    }

    /// The deployment this link syncs with.
    #[must_use]
    pub fn deployment(&self) -> &str {
        &self.deployment
    }

    /// The API once connected.
    pub fn api(&self) -> Result<JuneApi, CallError> {
        self.api
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| CallError::Unreachable("not connected to June yet".to_owned()))
    }

    /// Takes the API of a new connection.
    pub fn connected(&self, api: JuneApi) {
        *self.api.write().unwrap_or_else(PoisonError::into_inner) = Some(api);
    }

    /// Waits for the destination's calls under way, then refuses new ones:
    /// after this returns nothing of this link reaches June.
    pub async fn close(&self) {
        *self.calls.write().await = false;
        self.disconnect();
    }

    /// A destination call's permit; `None` once [`Link::close`] ran.
    pub(crate) async fn call_permit(&self) -> Option<tokio::sync::RwLockReadGuard<'_, bool>> {
        let permit = self.calls.read().await;
        (*permit).then_some(permit)
    }

    /// The `root` of this link's receipts: the deployment and the account,
    /// so a receipt another account's sign-in left never counts.
    #[must_use]
    pub fn receipt_root(&self) -> String {
        match self.state.read(|state| {
            state
                .account
                .as_ref()
                .map(|account| account.user_id.clone())
        }) {
            Some(user_id) => format!("{}#{user_id}", self.deployment),
            None => self.deployment.clone(),
        }
    }

    /// Calls `hook` with each meeting a pass delivered after its delivery
    /// had failed or waited.
    pub fn on_redelivered(&self, hook: RedeliveredHook) {
        *self
            .redelivered
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// The meeting's delivery lock, held from reading the export to keeping
    /// the receipt.
    pub(crate) async fn delivery_lock(&self, meeting_id: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .deliveries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(meeting_id)
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    /// Runs a local change and its bookkeeping as a task of its own, so a
    /// sync loop stopped meanwhile cannot drop it halfway: the store's
    /// blocking write would go on without its bookkeeping.
    async fn shielded<T: Send + 'static>(
        &self,
        change: impl std::future::Future<Output = T> + Send + 'static,
    ) -> Result<T, CallError> {
        let gate = self.local_changes.clone().read_owned().await;
        tokio::spawn(async move {
            let _gate = gate;
            change.await
        })
        .await
        .map_err(|error| CallError::Local(format!("a local change did not finish: {error}")))
    }

    /// Waits for the local changes under way: after this, the loop's
    /// last change and its bookkeeping are done.
    pub async fn settle(&self) {
        drop(self.local_changes.write().await);
    }

    /// Drops the connection: sign-out.
    pub fn disconnect(&self) {
        *self.api.write().unwrap_or_else(PoisonError::into_inner) = None;
        self.set_status(|status| status.connected = false);
    }

    #[must_use]
    pub fn status(&self) -> SyncStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_status(&self, change: impl FnOnce(&mut SyncStatus)) {
        change(&mut self.status.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// Records a pass's outcome for the settings.
    pub fn record(&self, outcome: &Result<(), CallError>) {
        let now = (self.now)();
        self.set_status(|status| match outcome {
            Ok(()) => {
                status.connected = true;
                status.last_synced_at = Some(now);
                status.last_error = None;
                status.needs_sign_in = false;
            }
            Err(error) => {
                status.connected = !error.is_transient();
                status.needs_sign_in = matches!(error, CallError::Unauthenticated);
                status.last_error = Some(error.to_string());
            }
        });
    }

    /// Asks the loop for a pass soon.
    pub fn poke(&self) {
        self.poke.notify_one();
    }

    // ─── Deletions ─────────────────────────────────────────────────────

    /// The user deleted the meeting here: it is never sent again and June
    /// is told on the next pass.
    pub fn meeting_deleted_here(&self, meeting_id: Uuid) {
        self.state.update(|state| {
            state.deleted_in_june.remove(&meeting_id);
            state.deleted_here.insert(meeting_id);
        });
        self.poke();
    }

    /// June deleted the meeting (`putMeeting` said so): deleted here on the
    /// next pass, then acknowledged.
    pub fn meeting_deleted_in_june(&self, meeting_id: Uuid) {
        self.state.update(|state| {
            state.deleted_here.remove(&meeting_id);
            state.deleted_in_june.insert(meeting_id);
        });
        self.poke();
    }

    /// Applies one `changes` answer: June's deletions here, then the
    /// acknowledgements, then the profiles June has in a newer revision.
    pub async fn apply_changes(&self, changes: &Changes) -> Result<(), CallError> {
        self.state.update(|state| {
            for change in changes.meetings.iter().filter(is_deleted) {
                state.deleted_here.remove(&change.id);
                state.deleted_in_june.insert(change.id);
            }
            for change in changes.profiles.iter().filter(is_deleted) {
                state.profiles_deleted_here.remove(&change.id);
                state.profiles_deleted_in_june.insert(change.id);
            }
        });
        self.finish_deletions_in_june().await?;
        for change in changes
            .profiles
            .iter()
            .filter(|change| change.state == ItemState::Present)
        {
            self.pull_profile(change).await?;
        }
        Ok(())
    }

    /// Deletes here what June deleted, then acknowledges what is gone.
    async fn finish_deletions_in_june(&self) -> Result<(), CallError> {
        let (meetings, profiles) = self.state.read(|state| {
            (
                state.deleted_in_june.iter().copied().collect::<Vec<_>>(),
                state
                    .profiles_deleted_in_june
                    .iter()
                    .copied()
                    .collect::<Vec<_>>(),
            )
        });
        let mut gone = Vec::new();
        for id in meetings {
            let leftovers = self
                .state
                .read(|state| state.leftover_files.get(&id).cloned());
            if let Some(leftovers) = leftovers {
                let still = self.local.remove_files(leftovers).await;
                let done = still.is_empty();
                self.state.update(|state| {
                    if done {
                        state.leftover_files.remove(&id);
                    } else {
                        state.leftover_files.insert(id, still);
                    }
                });
                if done {
                    gone.push(id);
                }
                continue;
            }
            let (local, state) = (self.local.clone(), self.state.clone());
            let outcome = self
                .shielded(async move {
                    let outcome = local.delete_meeting(id).await;
                    if let Ok(LocalDelete::Deleted { leftovers }) = &outcome
                        && !leftovers.is_empty()
                    {
                        // Acknowledged once the files are gone too.
                        state.update(|state| {
                            state.leftover_files.insert(id, leftovers.clone());
                        });
                    }
                    outcome
                })
                .await?;
            match outcome {
                Ok(LocalDelete::Deleted { leftovers }) if !leftovers.is_empty() => {}
                Ok(LocalDelete::Deleted { .. } | LocalDelete::Absent) => gone.push(id),
                Ok(LocalDelete::Busy) => {
                    tracing::info!("a meeting June deleted is busy here; deleted later");
                }
                Err(error) => tracing::warn!("a meeting June deleted could not go: {error}"),
            }
        }
        let mut voices_gone = Vec::new();
        for id in profiles {
            match self.remove_voice(id).await {
                Ok(()) => voices_gone.push(id),
                Err(error) => tracing::warn!("a voice June deleted could not go: {error}"),
            }
        }
        if gone.is_empty() && voices_gone.is_empty() {
            return Ok(());
        }
        let api = self.api()?;
        let (mut meetings, mut voices) = (gone.chunks(ACK_BATCH), voices_gone.chunks(ACK_BATCH));
        loop {
            let (meetings, voices) = (meetings.next().unwrap_or(&[]), voices.next().unwrap_or(&[]));
            if meetings.is_empty() && voices.is_empty() {
                return Ok(());
            }
            api.ack_deletions(meetings, voices).await?;
            self.state.update(|state| {
                for id in meetings {
                    state.deleted_in_june.remove(id);
                }
                for id in voices {
                    state.profiles_deleted_in_june.remove(id);
                    state.profiles.remove(id);
                }
            });
        }
    }

    /// Removes a person's voice here; the person and their name stay, as
    /// meetings point at them.
    async fn remove_voice(&self, person_id: Uuid) -> steno_core::protocols::BoundaryResult<()> {
        let local = self.local.clone();
        self.shielded(async move {
            if let Some(mut person) = local.person(person_id).await?
                && person.embedding.is_some()
            {
                person.embedding = None;
                person.sample_count = 0;
                local.save_person(person).await?;
            }
            Ok(())
        })
        .await?
    }

    /// Sends the deletions made here.
    pub async fn send_deletions(&self) -> Result<(), CallError> {
        let (meetings, profiles) = self.state.read(|state| {
            (
                state.deleted_here.iter().copied().collect::<Vec<_>>(),
                state
                    .profiles_deleted_here
                    .iter()
                    .copied()
                    .collect::<Vec<_>>(),
            )
        });
        if meetings.is_empty() && profiles.is_empty() {
            return Ok(());
        }
        let api = self.api()?;
        for id in meetings {
            // After any delivery of the meeting under way: the deletion
            // must not reach June before its upload.
            let _delivering = self.delivery_lock(id).await;
            if !self.state.read(|state| state.deleted_here.contains(&id)) {
                continue;
            }
            match api.delete_meeting(id).await? {
                DeleteStatus::Deleted | DeleteStatus::Unknown => {
                    self.state.update(|state| state.deleted_here.remove(&id));
                }
            }
        }
        for id in profiles {
            // Consent given again since: nothing to delete any more.
            if !self
                .state
                .read(|state| state.profiles_deleted_here.contains(&id))
            {
                continue;
            }
            match api.delete_profile(id).await? {
                DeleteStatus::Deleted | DeleteStatus::Unknown => {
                    let now = (self.now)();
                    self.state.update(|state| {
                        state.profiles_deleted_here.remove(&id);
                        match state.profiles.get_mut(&id) {
                            // Consent given again while the deletion ran:
                            // it still holds now, after the deletion, and
                            // is dated so; June revives the profile for a
                            // confirmation later than its tombstone.
                            Some(profile) if profile.consent.is_some() => {
                                if let Some(consent) = profile.consent.as_mut() {
                                    consent.confirmed_at = now;
                                }
                            }
                            _ => {
                                state.profiles.remove(&id);
                            }
                        }
                    });
                }
            }
        }
        Ok(())
    }

    // ─── Voice profiles ────────────────────────────────────────────────

    /// Records (`Some`) or withdraws (`None`) the consent for a person's
    /// voice profile. A withdrawn consent of a profile June has deletes it
    /// there; the voice stays on this computer.
    pub fn set_consent(&self, person_id: Uuid, kind: Option<ConsentKind>) {
        let now = (self.now)();
        self.state.update(|state| match kind {
            Some(kind) => {
                state.profiles_deleted_here.remove(&person_id);
                state.profiles.entry(person_id).or_default().consent = Some(Consent {
                    kind,
                    statement_version: crate::wire::STATEMENT_VERSION.to_owned(),
                    confirmed_at: now,
                });
            }
            // Queued whether or not June has it yet: an upload under way
            // may land after this, and June answers `unknown` otherwise.
            None => {
                if state.profiles.remove(&person_id).is_some() {
                    state.profiles_deleted_here.insert(person_id);
                }
            }
        });
        self.poke();
    }

    /// The consent recorded for `person_id`.
    #[must_use]
    pub fn consent(&self, person_id: Uuid) -> Option<Consent> {
        self.state.read(|state| {
            state
                .profiles
                .get(&person_id)
                .and_then(|profile| profile.consent.clone())
        })
    }

    /// Sends every consented profile that changed since June last took it.
    pub async fn push_profiles(&self) -> Result<(), CallError> {
        let persons = self.local.persons().await.map_err(local_error)?;
        let (consents, withdrawn) = self
            .state
            .read(|state| (state.profiles.clone(), state.profiles_deleted_here.clone()));
        let mut due = Vec::new();
        for person in &persons {
            let Some(ProfileState {
                consent: Some(consent),
                uploaded_hash,
                ..
            }) = consents.get(&person.id)
            else {
                continue;
            };
            if withdrawn.contains(&person.id) {
                continue;
            }
            if let Some(profile) = Profile::of(person, consent) {
                let hash = profile.content_hash();
                if uploaded_hash.as_deref() != Some(hash.as_str()) {
                    due.push((profile, hash));
                }
            }
        }
        if due.is_empty() {
            return Ok(());
        }
        let api = self.api()?;
        let mut refused = None;
        for (profile, hash) in due {
            // The consent as it is now: one withdrawn while an earlier
            // profile was uploading is not sent.
            let consented = self.state.read(|state| {
                !state.profiles_deleted_here.contains(&profile.person_id)
                    && state
                        .profiles
                        .get(&profile.person_id)
                        .is_some_and(|entry| entry.consent.is_some())
            });
            if !consented {
                continue;
            }
            let answer = match api.put_profile(&profile).await {
                Ok(answer) => answer,
                // June cannot be reached or the sign-in is gone: the pass
                // stops here.
                Err(error) if error.is_transient() || error == CallError::Unauthenticated => {
                    return Err(error);
                }
                // One profile June refuses does not hold up the others,
                // nor the pass's meetings; it is tried again next pass.
                Err(error) => {
                    tracing::warn!("June refused a voice profile: {error}");
                    refused.get_or_insert(error);
                    continue;
                }
            };
            if answer.status == PutStatus::Deleted {
                // June keeps a tombstone for this person and refuses the
                // profile: the consent goes, the voice stays here. A
                // deletion made in June arrives through `changes` and
                // removes the voice there; a tombstone of this computer's
                // own withdrawal must not.
                tracing::info!("June refused a voice profile it deleted before");
                self.state.update(|state| {
                    state.profiles.remove(&profile.person_id);
                });
            } else {
                self.state.update(|state| {
                    // Consent withdrawn while the upload ran: the queued
                    // deletion goes next, and nothing is recorded as sent.
                    if state.profiles_deleted_here.contains(&profile.person_id) {
                        return;
                    }
                    let entry = state.profiles.entry(profile.person_id).or_default();
                    entry.uploaded_hash = Some(hash);
                    entry.revision = Some(answer.revision);
                });
            }
        }
        refused.map_or(Ok(()), Err)
    }

    /// Brings a profile June has in a newer revision to this computer: the
    /// person is created or updated with June's name, email, voice and
    /// consent.
    async fn pull_profile(&self, change: &Change) -> Result<(), CallError> {
        let known = self.state.read(|state| {
            (
                state
                    .profiles
                    .get(&change.id)
                    .and_then(|profile| profile.revision),
                state.profiles_deleted_here.contains(&change.id),
            )
        });
        if known.1 || known.0.is_some_and(|revision| revision >= change.revision) {
            return Ok(());
        }
        let profile = match self.api()?.get_profile(change.id).await {
            Ok(Some(profile)) => profile,
            Ok(None) => return Ok(()),
            Err(CallError::Wire(error)) => {
                // Another embedding model or a shape this build does not
                // read: skipped for this revision, not retried in a loop.
                tracing::warn!("a voice profile from June was skipped: {error}");
                self.state.update(|state| {
                    state.profiles.entry(change.id).or_default().revision = Some(change.revision);
                });
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let existing = self
            .local
            .person(profile.person_id)
            .await
            .map_err(local_error)?;
        let person = Person {
            id: profile.person_id,
            display_name: profile.display_name.clone(),
            email: profile
                .email
                .clone()
                .or_else(|| existing.as_ref().and_then(|person| person.email.clone())),
            embedding: Some(profile.embedding.clone()),
            sample_count: profile.sample_count,
            created_at: existing
                .as_ref()
                .map_or_else(|| (self.now)(), |person| person.created_at),
        };
        let (local, state, revision) = (self.local.clone(), self.state.clone(), change.revision);
        self.shielded(async move {
            local.save_person(person).await.map_err(local_error)?;
            let hash = profile.content_hash();
            state.update(|state| {
                // Withdrawn here while the profile came down: June deletes it next.
                if state.profiles_deleted_here.contains(&profile.person_id) {
                    return;
                }
                let entry = state.profiles.entry(profile.person_id).or_default();
                entry.consent = Some(profile.consent.clone());
                entry.uploaded_hash = Some(hash);
                entry.revision = Some(revision);
            });
            Ok(())
        })
        .await?
    }

    // ─── Meetings ──────────────────────────────────────────────────────

    /// Delivers one ready meeting through `destination` as the delivery
    /// coordinator does and saves its June row (unless the meeting was
    /// deleted meanwhile). `None` when the meeting is not ready; else the
    /// call's outcome, a failure kept in the row.
    async fn deliver_one(
        &self,
        destination: &JuneDestination,
        meeting_id: Uuid,
    ) -> Result<Option<Result<(), CallError>>, CallError> {
        let _delivering = self.delivery_lock(meeting_id).await;
        let Some(export) = self.local.export(meeting_id).await.map_err(local_error)? else {
            return Ok(None);
        };
        let receipt = self
            .local
            .june_delivery(meeting_id)
            .await
            .map_err(local_error)?
            .and_then(|row| row.receipt);
        let mut delivery = Delivery {
            id: Delivery::id_for(meeting_id, DESTINATION_ID),
            meeting_id,
            destination_id: DESTINATION_ID.to_owned(),
            status: DeliveryStatus::Pending,
            last_attempt_at: Some((self.now)()),
            receipt: receipt.clone(),
        };
        let outcome = match destination.deliver_locked(&export, receipt.as_ref()).await {
            Ok(receipt) => {
                delivery.receipt = Some(receipt);
                delivery.status = DeliveryStatus::Delivered;
                Ok(())
            }
            Err(error) => {
                delivery.status = DeliveryStatus::Failed(error.to_string());
                Err(error
                    .downcast_ref::<CallError>()
                    .cloned()
                    .unwrap_or_else(|| CallError::Local(error.to_string())))
            }
        };
        if !self.state.read(|state| state.is_deleted(meeting_id)) {
            let _ = self.local.save_delivery(delivery).await;
        }
        Ok(Some(outcome))
    }

    /// Delivers the meetings June is owed (never sent, or a row still
    /// owed), through `destination`, as the delivery coordinator would, and
    /// saves each row.
    pub async fn redeliver(
        &self,
        destination: &JuneDestination,
        retry_after: TimeDelta,
    ) -> Result<(), CallError> {
        let now = (self.now)();
        let backlog = self
            .local
            .june_backlog(now, retry_after)
            .await
            .map_err(local_error)?;
        // Counts down per meeting done with; one left for the next pass
        // (June or the sign-in gone) stays counted.
        let mut left = backlog.len();
        self.set_status(|status| status.meetings_to_sync = left);
        for meeting_id in backlog {
            match self.deliver_one(destination, meeting_id).await? {
                Some(Ok(())) => {
                    let hook = self
                        .redelivered
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    if let Some(hook) = hook {
                        hook(meeting_id);
                    }
                }
                // June is gone or the sign-in is: the rest waits for the
                // next pass, so the loop gets back to its backoff at once.
                Some(Err(error)) if error.is_transient() || error == CallError::Unauthenticated => {
                    return Err(error);
                }
                _ => {}
            }
            left -= 1;
            self.set_status(|status| status.meetings_to_sync = left);
        }
        Ok(())
    }

    /// One pass: deletions both ways, profiles both ways, the backlog.
    pub async fn pass(
        &self,
        destination: &JuneDestination,
        retry_after: TimeDelta,
    ) -> Result<(), CallError> {
        self.send_deletions().await?;
        self.finish_deletions_in_june().await?;
        // A profile June refuses is reported after the meetings went.
        let profiles = match self.push_profiles().await {
            Err(error) if error.is_transient() || error == CallError::Unauthenticated => {
                return Err(error);
            }
            other => other,
        };
        self.redeliver(destination, retry_after).await?;
        profiles
    }

    /// One pass outside the loop, for `steno june sync`: registers the
    /// device, reads the account (another account than the state's starts
    /// fresh), records `consents`, applies `changes` once, sends the
    /// deletions and profiles, then delivers `meetings` (each one ready
    /// meeting, its June row saved as the coordinator would) and the
    /// backlog.
    pub async fn sync_once(
        &self,
        device: &DeviceInfo,
        destination: &JuneDestination,
        meetings: &[Uuid],
        consents: &[(Uuid, ConsentKind)],
    ) -> Result<SyncReport, CallError> {
        let api = self.api()?;
        api.register_device(device).await?;
        let account = api.whoami().await?;
        // Another account than the state remembers: its consents, queued
        // deletions and delivery rows belong to the previous one.
        let switched = self
            .state
            .update(|state| state.enter(&account, &self.deployment));
        if switched {
            self.local
                .forget_june_deliveries()
                .await
                .map_err(local_error)?;
        }
        for &(person_id, kind) in consents {
            self.set_consent(person_id, Some(kind));
        }
        let changes = api.changes().await?;
        self.apply_changes(&changes).await?;
        let mut delivered = Vec::new();
        for &meeting_id in meetings {
            let outcome = self
                .deliver_one(destination, meeting_id)
                .await?
                .ok_or_else(|| {
                    CallError::Local(format!("{meeting_id} is not a ready meeting here"))
                })?;
            delivered.push((meeting_id, outcome.err().map(|error| error.to_string())));
        }
        self.pass(destination, FAILED_ROW_RETRY).await?;
        self.record(&Ok(()));
        Ok(SyncReport {
            account,
            changes,
            delivered,
            state: self.state.get(),
        })
    }

    // ─── The loop ──────────────────────────────────────────────────────

    /// Runs until `stop` is notified: connects through `connect`, registers
    /// the device, follows `changes` and runs a pass on every change, every
    /// poke and every [`Backoff::HEALTHY`]; after a failure it waits as
    /// [`Backoff`] says and reconnects when the connection failed.
    pub async fn run(
        self: Arc<Self>,
        connect: Arc<dyn Connect>,
        device: DeviceInfo,
        destination: Arc<JuneDestination>,
        stop: Arc<Notify>,
    ) {
        let mut backoff = Backoff::new();
        loop {
            let outcome = self
                .session(&*connect, &device, &destination, &stop, &mut backoff)
                .await;
            let outcome = match outcome {
                Ok(()) => return,
                Err(error) => Err(error),
            };
            self.record(&outcome);
            if matches!(outcome, Err(CallError::Unauthenticated)) {
                // Settings asks for a sign-in, but the loop keeps trying
                // on its backoff with a new connection: a refused token
                // cannot always be told from an unstable connection, and
                // a refresh that works later recovers on its own.
                self.disconnect();
            }
            let wait = backoff.fail();
            tokio::select! {
                () = stop.notified() => return,
                () = tokio::time::sleep(wait) => {}
                () = self.poke.notified() => {}
            }
        }
    }

    /// One connection's life; `Ok` only when stopped.
    async fn session(
        &self,
        connect: &dyn Connect,
        device: &DeviceInfo,
        destination: &JuneDestination,
        stop: &Notify,
        backoff: &mut Backoff,
    ) -> Result<(), CallError> {
        let api = if let Ok(api) = self.api() {
            api
        } else {
            let api = connect.connect().await?;
            self.connected(api.clone());
            api
        };
        api.register_device(device).await?;
        let account = api.whoami().await?;
        self.state
            .update(|state| state.enter(&account, &self.deployment));
        let mut changes = api.subscribe_changes().await?;
        // One schedule for the healthy pass, kept across changes and pokes,
        // so traffic never postpones it.
        let mut healthy = tokio::time::interval_at(
            tokio::time::Instant::now() + Backoff::HEALTHY,
            Backoff::HEALTHY,
        );
        healthy.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let outcome = tokio::select! {
                () = stop.notified() => return Ok(()),
                next = changes.next() => match next {
                    None => return Err(CallError::Unreachable("June closed the subscription".to_owned())),
                    Some(Err(error)) => Err(error),
                    Some(Ok(changes)) => match self.apply_changes(&changes).await {
                        Ok(()) => self.pass(destination, FAILED_ROW_RETRY).await,
                        Err(error) => Err(error),
                    },
                },
                () = self.poke.notified() => self.pass(destination, FAILED_ROW_RETRY).await,
                _ = healthy.tick() => self.pass(destination, FAILED_ROW_RETRY).await,
            };
            match outcome {
                Ok(()) => {
                    backoff.reset();
                    self.record(&Ok(()));
                }
                Err(error) if error.is_transient() => return Err(error),
                Err(CallError::Unauthenticated) => return Err(CallError::Unauthenticated),
                // A refusal or an unreadable answer: shown, the loop goes on.
                Err(error) => self.record(&Err(error)),
            }
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // `Iterator::filter`'s shape.
fn is_deleted(change: &&Change) -> bool {
    change.state == ItemState::Deleted
}

#[allow(clippy::needless_pass_by_value)]
fn local_error(error: steno_core::protocols::BoxError) -> CallError {
    CallError::Local(format!("this computer's library: {error}"))
}

/// What [`Link::sync_once`] saw and left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub account: crate::transport::Account,
    pub changes: Changes,
    /// Each meeting asked for, with why it failed, if it did.
    pub delivered: Vec<(Uuid, Option<String>)>,
    pub state: crate::state::SyncState,
}

/// Opens a connection to June for the loop.
#[async_trait::async_trait]
pub trait Connect: Send + Sync {
    async fn connect(&self) -> Result<JuneApi, CallError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_to_its_cap_and_resets() {
        let mut backoff = Backoff::new();
        let waits: Vec<u64> = (0..9).map(|_| backoff.fail().as_secs()).collect();
        assert_eq!(waits, [30, 60, 120, 240, 480, 960, 1_800, 1_800, 1_800]);
        backoff.reset();
        assert_eq!(backoff.fail(), Backoff::FIRST);
    }
}
