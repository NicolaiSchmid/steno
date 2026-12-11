//! The computer's side of the sync: the meetings and persons in Steno's
//! database, and the meeting's files. [`StoreLibrary`] is the product's;
//! the engine's tests use it over an in-memory store.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use steno_core::protocols::BoundaryResult;
use steno_core::{
    Delivery, DeliveryReceipt, DeliveryStatus, MeetingExport, MeetingStateKind, Person, Store,
    StoreError,
};
use uuid::Uuid;

/// The delivery rows' destination id for June.
pub const DESTINATION_ID: &str = "june";

/// What a local delete did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalDelete {
    /// The rows went; `leftovers` are the files that could not be removed
    /// (a file another program holds open), tried again later.
    Deleted { leftovers: Vec<PathBuf> },
    /// No such meeting here.
    Absent,
    /// Recording or processing: tried again later.
    Busy,
}

/// The database and files the sync reads and changes.
#[async_trait::async_trait]
pub trait LocalLibrary: Send + Sync {
    /// Removes the meeting's rows, its audio and its transcript. A note it
    /// was exported to in the user's vault stays: the vault is the user's.
    async fn delete_meeting(&self, id: Uuid) -> BoundaryResult<LocalDelete>;

    /// Removes `paths`; returns the ones still there.
    async fn remove_files(&self, paths: Vec<PathBuf>) -> Vec<PathBuf>;

    async fn persons(&self) -> BoundaryResult<Vec<Person>>;

    async fn person(&self, id: Uuid) -> BoundaryResult<Option<Person>>;

    async fn save_person(&self, person: Person) -> BoundaryResult<()>;

    /// The person who is "me", whose profile's consent is `self`.
    async fn self_person_id(&self) -> BoundaryResult<Option<Uuid>>;

    /// Ready meetings whose June delivery is pending, or failed and last
    /// tried before `now - retry_after`, oldest first.
    async fn june_backlog(
        &self,
        now: DateTime<Utc>,
        retry_after: TimeDelta,
    ) -> BoundaryResult<Vec<Uuid>>;

    async fn export(&self, id: Uuid) -> BoundaryResult<Option<MeetingExport>>;

    async fn june_delivery(&self, id: Uuid) -> BoundaryResult<Option<Delivery>>;

    async fn save_delivery(&self, delivery: Delivery) -> BoundaryResult<()>;

    /// Drops every June row and its receipt: after a sign-out the next
    /// account starts with nothing delivered.
    async fn forget_june_deliveries(&self) -> BoundaryResult<()>;
}

/// [`LocalLibrary`] over Steno's store.
pub struct StoreLibrary {
    store: Arc<Store>,
}

impl StoreLibrary {
    #[must_use]
    pub fn new(store: Arc<Store>) -> Self {
        StoreLibrary { store }
    }
}

/// Removes `paths`; returns the ones still there.
fn remove_all(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|path| match remove(path) {
            Ok(()) => false,
            Err(error) => {
                tracing::warn!("a deleted meeting's file stayed: {error}");
                true
            }
        })
        .collect()
}

/// Removes a file, or a folder with everything in it; a missing one is
/// fine.
fn remove(path: &PathBuf) -> std::io::Result<()> {
    let outcome = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match outcome {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[async_trait::async_trait]
impl LocalLibrary for StoreLibrary {
    async fn delete_meeting(&self, id: Uuid) -> BoundaryResult<LocalDelete> {
        // The rows and the files in one blocking step: a sync loop stopped
        // meanwhile cannot leave the rows gone and the audio on disk.
        Ok(self
            .store
            .writing(move |store| match store.meeting(id)? {
                None => Ok(LocalDelete::Absent),
                Some(_) => match store.delete_meeting(id) {
                    Ok(deleted) => Ok(LocalDelete::Deleted {
                        leftovers: remove_all(deleted.files_to_remove(id)),
                    }),
                    Err(StoreError::MeetingBusy(..)) => Ok(LocalDelete::Busy),
                    Err(error) => Err(error),
                },
            })
            .await?)
    }

    async fn remove_files(&self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        remove_all(paths)
    }

    async fn persons(&self) -> BoundaryResult<Vec<Person>> {
        Ok(self.store.reading(Store::persons).await?)
    }

    async fn person(&self, id: Uuid) -> BoundaryResult<Option<Person>> {
        Ok(self.store.reading(move |store| store.person(id)).await?)
    }

    async fn save_person(&self, person: Person) -> BoundaryResult<()> {
        Ok(self
            .store
            .writing(move |store| store.save_person(&person))
            .await?)
    }

    async fn self_person_id(&self) -> BoundaryResult<Option<Uuid>> {
        Ok(self
            .store
            .reading(|store| store.settings().map(|settings| settings.self_person_id))
            .await?)
    }

    async fn june_backlog(
        &self,
        now: DateTime<Utc>,
        retry_after: TimeDelta,
    ) -> BoundaryResult<Vec<Uuid>> {
        Ok(self
            .store
            .reading(move |store| {
                let candidates = store.meetings_with_unfinished_deliveries(now, retry_after)?;
                let mut backlog = Vec::new();
                for id in candidates {
                    let june = store
                        .deliveries(id)?
                        .into_iter()
                        .find(|delivery| delivery.destination_id == DESTINATION_ID);
                    if let Some(delivery) = june
                        && is_due(&delivery, now, retry_after)
                    {
                        backlog.push(id);
                    }
                }
                Ok(backlog)
            })
            .await?)
    }

    async fn export(&self, id: Uuid) -> BoundaryResult<Option<MeetingExport>> {
        Ok(self
            .store
            .reading(move |store| match store.meeting(id)? {
                Some(meeting) if meeting.state.kind() == MeetingStateKind::Ready => {
                    store.export(id).map(Some)
                }
                _ => Ok(None),
            })
            .await?)
    }

    async fn june_delivery(&self, id: Uuid) -> BoundaryResult<Option<Delivery>> {
        Ok(self
            .store
            .reading(move |store| {
                Ok(store
                    .deliveries(id)?
                    .into_iter()
                    .find(|delivery| delivery.destination_id == DESTINATION_ID))
            })
            .await?)
    }

    async fn save_delivery(&self, delivery: Delivery) -> BoundaryResult<()> {
        Ok(self
            .store
            .writing(move |store| store.save_delivery(&delivery))
            .await?)
    }

    async fn forget_june_deliveries(&self) -> BoundaryResult<()> {
        Ok(self
            .store
            .writing(|store| {
                let ids: Vec<Uuid> = store
                    .meeting_ids()?
                    .into_iter()
                    .map(|meeting_id| Delivery::id_for(meeting_id, DESTINATION_ID))
                    .collect();
                store.delete_deliveries(&ids)
            })
            .await?)
    }
}

/// Whether a June row is owed another try at `now`.
fn is_due(delivery: &Delivery, now: DateTime<Utc>, retry_after: TimeDelta) -> bool {
    match delivery.status {
        DeliveryStatus::Pending => true,
        DeliveryStatus::Delivered => false,
        DeliveryStatus::Failed(_) => delivery
            .last_attempt_at
            .is_none_or(|at| at < now - retry_after || at > now),
    }
}

/// The receipt a June delivery leaves: no files; `root` is the deployment,
/// `folder` the meeting's id in June, and `remote` what June holds.
#[must_use]
pub fn receipt(
    deployment: &str,
    meeting_id: Uuid,
    revision: i64,
    content_sha256: Vec<u8>,
) -> DeliveryReceipt {
    let item_id = crate::wire::id_string(meeting_id);
    DeliveryReceipt {
        root: deployment.to_owned(),
        folder: item_id.clone(),
        files: Vec::new(),
        renderer_version: crate::WIRE_VERSION,
        warnings: Vec::new(),
        remote: Some(steno_core::RemoteItem {
            item_id,
            revision,
            content_sha256,
        }),
    }
}
