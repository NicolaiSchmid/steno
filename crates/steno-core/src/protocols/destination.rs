//! A one-way push target.

use async_trait::async_trait;

use super::BoundaryResult;
use uuid::Uuid;

use crate::{DeliveryReceipt, MeetingExport};

/// A one-way push target that renders its own artefacts from the
/// [`MeetingExport`]. With a `previous` receipt it overwrites only the files it
/// wrote before.
#[async_trait]
pub trait Destination: Send + Sync {
    /// The stable id the `delivery.destinationID` column carries.
    fn id(&self) -> &str;

    /// Checks the destination's settings without delivering anything.
    async fn validate(&self) -> BoundaryResult<()>;

    async fn deliver(
        &self,
        meeting: &MeetingExport,
        previous: Option<&DeliveryReceipt>,
    ) -> BoundaryResult<DeliveryReceipt>;

    /// Takes back what `previous` delivered for `meeting_id`, after the user
    /// deleted the meeting or turned the destination off. A folder
    /// destination leaves its files to the user and does nothing; a network
    /// destination asks the far side to delete its copy. Nothing calls it
    /// yet: the store's delete drops the delivery rows and their receipts
    /// without asking a destination (`Store::delete_meeting`).
    async fn withdraw(
        &self,
        _meeting_id: Uuid,
        _previous: Option<&DeliveryReceipt>,
    ) -> BoundaryResult<()> {
        Ok(())
    }
}
