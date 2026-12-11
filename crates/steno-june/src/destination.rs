//! June as a delivery destination: the coordinator hands it a finished
//! meeting at every export point, and it calls `putMeeting`. Text only:
//! the wire meeting carries no audio and no local paths
//! ([`crate::wire::wire_meeting`]).

use std::sync::Arc;
use std::time::Duration;

use steno_core::protocols::BoundaryResult;
use steno_core::{DeliveryReceipt, Destination, MeetingExport, MeetingStateKind, async_trait};

use crate::engine::Link;
use crate::local::{DESTINATION_ID, receipt};
use crate::transport::CallError;
use crate::wire::{PutStatus, wire_meeting};

/// Why June did not take a meeting, besides a failed call.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum DestinationError {
    #[error("June receives a meeting once it is ready")]
    NotReady,
    #[error("the meeting was deleted; Steno does not send it again")]
    Deleted,
    #[error("June deleted this meeting; Steno removes it from this computer too")]
    DeletedInJune,
}

/// The tries one delivery makes when June cannot be reached, and the
/// waits before the second and the third. The sync loop retries the row
/// later with its own backoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryPolicy {
    pub waits: Vec<Duration>,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            waits: vec![Duration::from_secs(1), Duration::from_secs(4)],
        }
    }
}

/// The `june` destination over a signed-in [`Link`].
pub struct JuneDestination {
    link: Arc<Link>,
    retry: RetryPolicy,
}

impl JuneDestination {
    #[must_use]
    pub fn new(link: Arc<Link>) -> Self {
        Self::with_retry(link, RetryPolicy::default())
    }

    #[must_use]
    pub fn with_retry(link: Arc<Link>, retry: RetryPolicy) -> Self {
        JuneDestination { link, retry }
    }

    async fn put(&self, meeting: &serde_json::Value) -> Result<crate::wire::PutAnswer, CallError> {
        // Held for every try, so sign-out waits for this call to end.
        let Some(_permit) = self.link.call_permit().await else {
            return Err(CallError::Unreachable(
                "Steno is signed out of June".to_owned(),
            ));
        };
        let mut waits = self.retry.waits.iter();
        loop {
            let outcome = match self.link.api() {
                Ok(api) => api.put_meeting(meeting.clone()).await,
                Err(error) => Err(error),
            };
            match (outcome, waits.next()) {
                (Err(error), Some(wait)) if error.is_transient() => tokio::time::sleep(*wait).await,
                (outcome, _) => return outcome,
            }
        }
    }

    /// [`Destination::deliver`] with the meeting's delivery lock already
    /// held.
    pub(crate) async fn deliver_locked(
        &self,
        meeting: &MeetingExport,
        previous: Option<&DeliveryReceipt>,
    ) -> BoundaryResult<DeliveryReceipt> {
        let id = meeting.meeting.id;
        if meeting.meeting.state.kind() != MeetingStateKind::Ready {
            return Err(Box::new(DestinationError::NotReady));
        }
        if self.link.state.read(|state| state.is_deleted(id)) {
            return Err(Box::new(DestinationError::Deleted));
        }
        let wire = wire_meeting(meeting).map_err(CallError::from)?;
        if let Some(previous) = previous
            && previous.root == self.link.receipt_root()
            && previous
                .remote
                .as_ref()
                .is_some_and(|remote| remote.content_sha256 == wire.content_sha256)
        {
            return Ok(previous.clone());
        }
        let answer = self.put(&wire.value).await?;
        if self.link.state.read(|state| state.is_deleted(id)) {
            // Deleted while it uploaded; the deletion goes next.
            return Err(Box::new(DestinationError::Deleted));
        }
        if answer.status == PutStatus::Deleted {
            self.link.meeting_deleted_in_june(id);
            return Err(Box::new(DestinationError::DeletedInJune));
        }
        Ok(receipt(
            &self.link.receipt_root(),
            id,
            answer.revision,
            wire.content_sha256,
        ))
    }
}

#[async_trait]
impl Destination for JuneDestination {
    fn id(&self) -> &str {
        DESTINATION_ID
    }

    async fn validate(&self) -> BoundaryResult<()> {
        self.link.api()?.whoami().await?;
        Ok(())
    }

    /// Takes the meeting's delivery lock and reads the export again under
    /// it: the export the coordinator read may be older than one the loop
    /// delivered meanwhile.
    async fn deliver(
        &self,
        meeting: &MeetingExport,
        previous: Option<&DeliveryReceipt>,
    ) -> BoundaryResult<DeliveryReceipt> {
        let _delivering = self.link.delivery_lock(meeting.meeting.id).await;
        // `None`: deleted meanwhile, or no longer ready. Never the stale
        // snapshot: a deletion confirmed in June must not be undone.
        let Some(fresh) = self.link.local.export(meeting.meeting.id).await? else {
            return Err(Box::new(
                if meeting.meeting.state.kind() == MeetingStateKind::Ready {
                    DestinationError::Deleted
                } else {
                    DestinationError::NotReady
                },
            ));
        };
        self.deliver_locked(&fresh, previous).await
    }
}
