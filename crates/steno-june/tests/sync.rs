//! The sync state machine against `FakeJune`, the Steno sync API in
//! memory, over a real store: upload, the four `putMeeting` answers, the
//! retries, deletions in both directions with their acknowledgements, and
//! voice profiles behind consent. No network.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use steno_core::testing::sample_data;
use steno_core::{
    AudioAsset, AudioFormat, AudioLane, AudioRetention, Delivery, DeliveryStatus, Destination as _,
    Meeting, MeetingState, Person, Store, derived_uuid,
};
use steno_june::destination::{DestinationError, RetryPolicy};
use steno_june::engine::{Connect, FAILED_ROW_RETRY, Link};
use steno_june::local::{DESTINATION_ID, LocalLibrary, StoreLibrary};
use steno_june::state::{MemoryStateStore, SharedState};
use steno_june::testing::FakeJune;
use steno_june::transport::{CallError, DeviceInfo, JuneApi, paths};
use steno_june::wire::{Changes, ConsentKind, id_string};
use steno_june::{JuneDestination, wire};
use tokio::sync::Notify;
use uuid::Uuid;

const DEPLOYMENT: &str = "https://june.test";

struct Harness {
    store: Arc<Store>,
    june: FakeJune,
    link: Arc<Link>,
    destination: JuneDestination,
    library: Arc<StoreLibrary>,
    folder: tempfile::TempDir,
}

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_765_400_000, 0).unwrap()
}

fn harness() -> Harness {
    harness_with_clock(Box::new(now))
}

fn harness_with_clock(clock: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>) -> Harness {
    let store = Arc::new(Store::in_memory().unwrap());
    let june = FakeJune::new();
    let state = Arc::new(SharedState::new(Box::new(MemoryStateStore::default())));
    let library = Arc::new(StoreLibrary::new(store.clone()));
    let link = Link::with_clock(DEPLOYMENT, state, library.clone(), clock);
    link.connected(JuneApi::new(Arc::new(june.clone()), link.device_id()));
    let destination = JuneDestination::with_retry(
        link.clone(),
        RetryPolicy {
            waits: vec![Duration::ZERO, Duration::ZERO],
        },
    );
    Harness {
        store,
        june,
        link,
        destination,
        library,
        folder: tempfile::tempdir().unwrap(),
    }
}

impl Harness {
    /// A ready meeting `n` with a recording in the temp folder.
    fn meeting(&self, n: u128) -> Meeting {
        let mut meeting = sample_data::meeting();
        meeting.id = Uuid::from_u128(0xABCD_0000 + n);
        meeting.title = format!("Meeting {n}");
        self.store.save_meeting(&meeting).unwrap();
        let folder = self
            .folder
            .path()
            .join(steno_core::json::uuid_string(meeting.id));
        std::fs::create_dir_all(&folder).unwrap();
        let master = folder.join("master.caf");
        std::fs::write(&master, b"audio").unwrap();
        self.store
            .save_asset(&AudioAsset {
                id: derived_uuid(meeting.id, "asset"),
                meeting_id: meeting.id,
                url: steno_core::paths::file_url(&master, false),
                format: AudioFormat::Caf48kFloat32,
                lanes: vec![AudioLane::Mic],
                sidecars_16k: std::collections::BTreeMap::new(),
                mixdown_url: None,
                retention: AudioRetention::KeepForever,
                expires_at: None,
            })
            .unwrap();
        meeting
    }

    fn recording(&self, meeting: &Meeting) -> std::path::PathBuf {
        self.folder
            .path()
            .join(steno_core::json::uuid_string(meeting.id))
            .join("master.caf")
    }

    /// What the delivery coordinator does: deliver and keep the row.
    async fn deliver(&self, meeting_id: Uuid) -> Delivery {
        let export = self.store.export(meeting_id).unwrap();
        let previous = self.library.june_delivery(meeting_id).await.unwrap();
        let receipt = previous.and_then(|row| row.receipt);
        let mut delivery = Delivery {
            id: Delivery::id_for(meeting_id, DESTINATION_ID),
            meeting_id,
            destination_id: DESTINATION_ID.to_owned(),
            status: DeliveryStatus::Pending,
            last_attempt_at: Some(now()),
            receipt: receipt.clone(),
        };
        match self.destination.deliver(&export, receipt.as_ref()).await {
            Ok(receipt) => {
                delivery.receipt = Some(receipt);
                delivery.status = DeliveryStatus::Delivered;
            }
            Err(error) => delivery.status = DeliveryStatus::Failed(error.to_string()),
        }
        let _ = self.store.save_delivery(&delivery);
        delivery
    }

    fn device(&self) -> String {
        id_string(self.link.device_id())
    }

    async fn changes(&self) -> Changes {
        self.link.api().unwrap().changes().await.unwrap()
    }

    fn person(&self, axis: usize, name: &str) -> Person {
        let person = sample_data::person(axis, name);
        self.store.save_person(&person).unwrap();
        person
    }
}

fn status(delivery: &Delivery) -> String {
    match &delivery.status {
        DeliveryStatus::Failed(message) => format!("failed: {message}"),
        other => format!("{:?}", other.kind()),
    }
}

#[tokio::test]
async fn created_then_unchanged_without_a_call_then_revised() {
    let harness = harness();
    let meeting = harness.meeting(1);
    let first = harness.deliver(meeting.id).await;
    assert_eq!(status(&first), "Delivered");
    let remote = first.receipt.as_ref().unwrap().remote.clone().unwrap();
    assert_eq!(remote.revision, 1);
    assert_eq!(remote.item_id, id_string(meeting.id));
    assert_eq!(first.receipt.as_ref().unwrap().root, DEPLOYMENT);
    assert_eq!(
        first.receipt.as_ref().unwrap().files,
        [] as [steno_core::DeliveredFile; 0]
    );
    let sent = &harness.june.calls_to(paths::PUT_MEETING)[0].args;
    assert_eq!(sent["meeting"]["meeting"]["id"], id_string(meeting.id));
    assert!(sent["meeting"].get("audio").is_none());

    // The same content: the receipt answers, June is not called.
    let again = harness.deliver(meeting.id).await;
    assert_eq!(again.receipt, first.receipt);
    assert_eq!(harness.june.calls_to(paths::PUT_MEETING).len(), 1);

    // A rename is a revision.
    let mut renamed = meeting.clone();
    renamed.title = "Renamed".to_owned();
    harness.store.save_meeting(&renamed).unwrap();
    let revised = harness.deliver(meeting.id).await;
    assert_eq!(
        revised.receipt.unwrap().remote.unwrap().revision,
        2,
        "June revised it"
    );
    assert_eq!(
        harness.june.meeting(&id_string(meeting.id)).unwrap().1["meeting"]["title"],
        "Renamed"
    );
}

#[tokio::test]
async fn a_lost_receipt_gets_june_s_unchanged_and_another_deployment_s_receipt_does_not_count() {
    let harness = harness();
    let meeting = harness.meeting(1);
    harness.deliver(meeting.id).await;
    harness
        .store
        .delete_deliveries(&[Delivery::id_for(meeting.id, DESTINATION_ID)])
        .unwrap();
    let again = harness.deliver(meeting.id).await;
    assert_eq!(status(&again), "Delivered");
    assert_eq!(again.receipt.unwrap().remote.unwrap().revision, 1);
    assert_eq!(harness.june.calls_to(paths::PUT_MEETING).len(), 2);

    let mut foreign = harness
        .library
        .june_delivery(meeting.id)
        .await
        .unwrap()
        .unwrap();
    foreign.receipt.as_mut().unwrap().root = "https://other.test".to_owned();
    harness.store.save_delivery(&foreign).unwrap();
    harness.deliver(meeting.id).await;
    assert_eq!(harness.june.calls_to(paths::PUT_MEETING).len(), 3);
}

#[tokio::test]
async fn only_ready_meetings_go() {
    let harness = harness();
    let mut meeting = harness.meeting(1);
    meeting.state = MeetingState::Failed {
        reason: "disk full at /Users/ada/x".to_owned(),
    };
    harness.store.save_meeting(&meeting).unwrap();
    let export = harness.store.export(meeting.id).unwrap();
    let error = harness
        .destination
        .deliver(&export, None)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), DestinationError::NotReady.to_string());
    assert_eq!(harness.june.calls(), [] as [steno_june::testing::Call; 0]);
}

/// Syncing means the whole library: a pass sends every ready meeting
/// that never went (no June row), oldest first, counting down; a meeting
/// not ready stays, and the next pass sends nothing again.
#[tokio::test]
async fn a_pass_sends_every_ready_meeting_that_never_went_oldest_first() {
    let harness = harness();
    let mut newer = harness.meeting(1);
    newer.started_at = now() - TimeDelta::days(1);
    harness.store.save_meeting(&newer).unwrap();
    let mut older = harness.meeting(2);
    older.started_at = now() - TimeDelta::days(30);
    harness.store.save_meeting(&older).unwrap();
    let mut failed = harness.meeting(3);
    failed.state = MeetingState::Failed {
        reason: "disk full".to_owned(),
    };
    harness.store.save_meeting(&failed).unwrap();

    harness
        .link
        .redeliver(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    let sent: Vec<String> = harness
        .june
        .calls_to(paths::PUT_MEETING)
        .iter()
        .map(|call| {
            call.args["meeting"]["meeting"]["id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(sent, [id_string(older.id), id_string(newer.id)]);
    for id in [older.id, newer.id] {
        let row = harness.library.june_delivery(id).await.unwrap().unwrap();
        assert_eq!(row.status, DeliveryStatus::Delivered);
    }
    assert!(
        harness
            .library
            .june_delivery(failed.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(harness.link.status().meetings_to_sync, 0);

    harness
        .link
        .redeliver(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    assert_eq!(harness.june.calls_to(paths::PUT_MEETING).len(), 2);
}

/// June unreachable halfway: the count keeps what is left for the next
/// pass.
#[tokio::test]
async fn an_outage_during_the_first_sync_keeps_the_rest_counted() {
    let harness = harness();
    for n in 1..=3 {
        harness.meeting(n);
    }
    harness.june.fail_next(std::iter::repeat_n(
        CallError::Unreachable("offline".to_owned()),
        3,
    ));
    let error = harness
        .link
        .redeliver(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap_err();
    assert!(error.is_transient());
    assert_eq!(harness.link.status().meetings_to_sync, 3);
}

#[tokio::test]
async fn transient_failures_are_retried_and_a_refusal_is_not() {
    let harness = harness();
    let meeting = harness.meeting(1);
    harness.june.fail_next([
        CallError::Unreachable("socket closed".to_owned()),
        CallError::Unreachable("socket closed".to_owned()),
    ]);
    assert_eq!(status(&harness.deliver(meeting.id).await), "Delivered");
    assert_eq!(harness.june.calls_to(paths::PUT_MEETING).len(), 3);

    let other = harness.meeting(2);
    harness.june.fail_next(std::iter::repeat_n(
        CallError::Unreachable("offline".to_owned()),
        3,
    ));
    let failed = harness.deliver(other.id).await;
    assert_eq!(
        status(&failed),
        "failed: June could not be reached: offline"
    );

    let third = harness.meeting(3);
    harness
        .june
        .fail_next([CallError::Refused("schemaVersion 2 unknown".to_owned())]);
    assert_eq!(
        status(&harness.deliver(third.id).await),
        "failed: June refused: schemaVersion 2 unknown"
    );
    assert_eq!(
        harness.june.calls_to(paths::PUT_MEETING).len(),
        3 + 3 + 1,
        "a refusal is sent once"
    );
}

#[tokio::test]
async fn the_loop_redelivers_failed_rows_without_waiting_a_day() {
    let harness = harness();
    let meeting = harness.meeting(1);
    harness.june.fail_next(std::iter::repeat_n(
        CallError::Unreachable("offline".to_owned()),
        3,
    ));
    let failed = harness.deliver(meeting.id).await;
    assert!(status(&failed).starts_with("failed"));
    // Inside the retry window: left alone.
    harness
        .link
        .redeliver(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    assert!(harness.june.meeting(&id_string(meeting.id)).is_none());
    // Older than the window (the row's attempt at `now`, the pass later):
    // a zero window stands in for the clock moving on.
    harness
        .link
        .redeliver(&harness.destination, TimeDelta::seconds(-1))
        .await
        .unwrap();
    assert!(harness.june.meeting(&id_string(meeting.id)).is_some());
    let row = harness
        .library
        .june_delivery(meeting.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status(&row), "Delivered");
}

#[tokio::test]
async fn a_pending_row_goes_on_the_next_pass() {
    let harness = harness();
    let meeting = harness.meeting(1);
    harness
        .store
        .save_delivery(&Delivery {
            id: Delivery::id_for(meeting.id, DESTINATION_ID),
            meeting_id: meeting.id,
            destination_id: DESTINATION_ID.to_owned(),
            status: DeliveryStatus::Pending,
            last_attempt_at: None,
            receipt: None,
        })
        .unwrap();
    harness
        .link
        .pass(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    assert!(harness.june.meeting(&id_string(meeting.id)).is_some());
}

#[tokio::test]
async fn a_deletion_in_june_deletes_here_keeps_nothing_and_is_acknowledged() {
    let harness = harness();
    let meeting = harness.meeting(1);
    harness.deliver(meeting.id).await;
    let recording = harness.recording(&meeting);
    assert!(recording.exists());

    harness.june.delete_meeting_in_june(&id_string(meeting.id));
    let changes = harness.changes().await;
    harness.link.apply_changes(&changes).await.unwrap();

    assert_eq!(harness.store.meeting(meeting.id).unwrap(), None);
    assert!(!recording.exists(), "the audio went");
    assert_eq!(
        harness.store.deliveries(meeting.id).unwrap(),
        [] as [steno_core::Delivery; 0]
    );
    assert!(
        harness
            .june
            .acknowledged(&harness.device(), &id_string(meeting.id))
    );
    assert_eq!(
        harness.changes().await.meetings,
        [] as [steno_june::wire::Change; 0]
    );
    assert!(
        !harness
            .link
            .sync_state()
            .deleted_in_june
            .contains(&meeting.id)
    );
}

#[tokio::test]
async fn put_answering_deleted_deletes_here_and_never_sends_again() {
    let harness = harness();
    let meeting = harness.meeting(1);
    harness.deliver(meeting.id).await;
    harness.june.delete_meeting_in_june(&id_string(meeting.id));
    let mut renamed = meeting.clone();
    renamed.title = "Edited after June deleted it".to_owned();
    harness.store.save_meeting(&renamed).unwrap();

    let answer = harness.deliver(meeting.id).await;
    assert_eq!(
        status(&answer),
        format!("failed: {}", DestinationError::DeletedInJune)
    );
    // The next pass deletes it here and acknowledges.
    harness
        .link
        .pass(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    assert_eq!(harness.store.meeting(meeting.id).unwrap(), None);
    assert!(
        harness
            .june
            .acknowledged(&harness.device(), &id_string(meeting.id))
    );
}

#[tokio::test]
async fn a_busy_meeting_june_deleted_waits_for_the_next_pass() {
    let harness = harness();
    let mut meeting = harness.meeting(1);
    harness.deliver(meeting.id).await;
    meeting.state = MeetingState::Processing;
    harness.store.save_meeting(&meeting).unwrap();
    harness.june.delete_meeting_in_june(&id_string(meeting.id));
    harness
        .link
        .apply_changes(&harness.changes().await)
        .await
        .unwrap();
    assert!(harness.store.meeting(meeting.id).unwrap().is_some());
    assert!(
        !harness
            .june
            .acknowledged(&harness.device(), &id_string(meeting.id))
    );

    meeting.state = MeetingState::Ready;
    harness.store.save_meeting(&meeting).unwrap();
    harness
        .link
        .pass(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    assert_eq!(harness.store.meeting(meeting.id).unwrap(), None);
    assert!(
        harness
            .june
            .acknowledged(&harness.device(), &id_string(meeting.id))
    );
}

#[tokio::test]
async fn a_deletion_here_reaches_june_once_it_is_reachable_and_is_never_resent() {
    let harness = harness();
    let meeting = harness.meeting(1);
    let export = harness.store.export(meeting.id).unwrap();
    harness.deliver(meeting.id).await;

    harness.link.meeting_deleted_here(meeting.id);
    harness
        .june
        .fail_next([CallError::Unreachable("offline".to_owned())]);
    assert!(harness.link.send_deletions().await.is_err());
    assert!(harness.june.meeting(&id_string(meeting.id)).is_some());

    // A delivery racing the delete is refused before any call.
    let calls = harness.june.calls().len();
    let refused = harness
        .destination
        .deliver(&export, None)
        .await
        .unwrap_err();
    assert_eq!(refused.to_string(), DestinationError::Deleted.to_string());
    assert_eq!(harness.june.calls().len(), calls);

    harness.link.send_deletions().await.unwrap();
    assert!(harness.june.is_tombstone(&id_string(meeting.id)));
    assert!(harness.link.sync_state().deleted_here.is_empty());
    // June asks no acknowledgement of the device that deleted it.
    assert_eq!(
        harness.changes().await.meetings,
        [] as [steno_june::wire::Change; 0]
    );
}

#[tokio::test]
async fn deleting_a_meeting_june_never_had_is_fine() {
    let harness = harness();
    harness.link.meeting_deleted_here(Uuid::from_u128(99));
    harness.link.send_deletions().await.unwrap();
    assert!(harness.link.sync_state().deleted_here.is_empty());
}

#[tokio::test]
async fn no_profile_leaves_without_consent() {
    let harness = harness();
    harness.person(1, "Ada");
    harness.link.push_profiles().await.unwrap();
    assert_eq!(
        harness.june.calls_to(paths::PUT_PROFILE),
        [] as [steno_june::testing::Call; 0]
    );
}

#[tokio::test]
async fn a_consented_profile_goes_once_and_again_when_it_changes() {
    let harness = harness();
    let ada = harness.person(1, "Ada");
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    harness.link.push_profiles().await.unwrap();
    harness.link.push_profiles().await.unwrap();
    let puts = harness.june.calls_to(paths::PUT_PROFILE);
    assert_eq!(puts.len(), 1);
    let sent = &puts[0].args["profile"];
    assert_eq!(sent["consent"]["kind"], "confirmed");
    assert_eq!(sent["consent"]["statementVersion"], wire::STATEMENT_VERSION);
    assert_eq!(sent["consent"]["confirmedAt"], "2025-12-10T20:53:20.000Z");
    assert_eq!(sent["personId"], id_string(ada.id));

    let mut more = ada.clone();
    more.sample_count = 2;
    harness.store.save_person(&more).unwrap();
    harness.link.push_profiles().await.unwrap();
    assert_eq!(harness.june.calls_to(paths::PUT_PROFILE).len(), 2);
}

#[tokio::test]
async fn withdrawing_consent_deletes_the_profile_in_june_and_keeps_the_voice_here() {
    let harness = harness();
    let ada = harness.person(1, "Ada");
    harness.link.set_consent(ada.id, Some(ConsentKind::Own));
    harness.link.push_profiles().await.unwrap();
    harness.link.set_consent(ada.id, None);
    harness
        .link
        .pass(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    assert!(harness.june.profile(&id_string(ada.id)).is_none());
    assert!(
        harness
            .store
            .person(ada.id)
            .unwrap()
            .unwrap()
            .embedding
            .is_some()
    );
    assert_eq!(harness.june.calls_to(paths::PUT_PROFILE).len(), 1);
}

#[tokio::test]
async fn a_profile_june_deleted_loses_its_voice_here_and_is_acknowledged() {
    let harness = harness();
    let ada = harness.person(1, "Ada");
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    harness.link.push_profiles().await.unwrap();
    harness.june.delete_profile_in_june(&id_string(ada.id));
    harness
        .link
        .apply_changes(&harness.changes().await)
        .await
        .unwrap();
    let kept = harness.store.person(ada.id).unwrap().unwrap();
    assert_eq!(kept.display_name, "Ada", "the person stays");
    assert_eq!(kept.embedding, None);
    assert!(
        harness
            .june
            .acknowledged(&harness.device(), &id_string(ada.id))
    );
    assert_eq!(harness.link.consent(ada.id), None);
    // Not sent back up.
    harness.link.push_profiles().await.unwrap();
    assert_eq!(harness.june.calls_to(paths::PUT_PROFILE).len(), 1);
}

#[tokio::test]
async fn a_profile_from_another_computer_comes_down_with_its_consent() {
    let harness = harness();
    let other = harness_profile();
    harness.june.add_profile(other.to_value());
    harness
        .link
        .apply_changes(&harness.changes().await)
        .await
        .unwrap();
    let person = harness.store.person(other.person_id).unwrap().unwrap();
    assert_eq!(person.display_name, "Grace");
    assert_eq!(person.embedding, Some(other.embedding.clone()));
    assert_eq!(
        harness.link.consent(other.person_id).unwrap().kind,
        ConsentKind::Confirmed
    );
    // Not sent back, and not fetched again for the same revision.
    harness.link.push_profiles().await.unwrap();
    harness
        .link
        .apply_changes(&harness.changes().await)
        .await
        .unwrap();
    assert_eq!(
        harness.june.calls_to(paths::PUT_PROFILE),
        [] as [steno_june::testing::Call; 0]
    );
    assert_eq!(harness.june.calls_to(paths::GET_PROFILE).len(), 1);
}

fn harness_profile() -> wire::Profile {
    wire::Profile {
        person_id: Uuid::from_u128(0x6000),
        display_name: "Grace".to_owned(),
        email: None,
        embedding: sample_data::embedding(7),
        sample_count: 3,
        consent: wire::Consent {
            kind: ConsentKind::Confirmed,
            statement_version: wire::STATEMENT_VERSION.to_owned(),
            confirmed_at: now(),
        },
    }
}

/// The loop over `FakeJune`: registers, follows `changes`, and applies a
/// deletion made in June while it runs.
#[tokio::test]
async fn the_loop_follows_changes_and_stops() {
    struct FakeConnect(FakeJune, Uuid);
    #[async_trait::async_trait]
    impl Connect for FakeConnect {
        async fn connect(&self) -> Result<JuneApi, CallError> {
            Ok(JuneApi::new(Arc::new(self.0.clone()), self.1))
        }
    }

    let harness = harness();
    let meeting = harness.meeting(1);
    harness.deliver(meeting.id).await;
    harness.link.disconnect();
    let stop = Arc::new(Notify::new());
    let destination = Arc::new(JuneDestination::new(harness.link.clone()));
    let task = tokio::spawn(harness.link.clone().run(
        Arc::new(FakeConnect(harness.june.clone(), Uuid::from_u128(5))),
        DeviceInfo {
            name: "Ada's Mac".to_owned(),
            platform: "macos".to_owned(),
            app_version: "0.11.0".to_owned(),
        },
        destination,
        stop.clone(),
    ));
    harness.june.delete_meeting_in_june(&id_string(meeting.id));
    wait_for(|| harness.store.meeting(meeting.id).unwrap().is_none()).await;
    let register = &harness.june.calls_to(paths::REGISTER_DEVICE)[0].args;
    assert_eq!(register["name"], "Ada's Mac");
    assert_eq!(register["deviceId"], id_string(Uuid::from_u128(5)));
    wait_for(|| harness.link.status().last_synced_at.is_some()).await;
    stop.notify_one();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
}

/// A sign-in June stopped accepting ends the loop and asks for a sign-in.
#[tokio::test]
async fn an_unauthenticated_answer_asks_to_sign_in_and_the_loop_recovers() {
    struct FakeConnect(FakeJune);
    #[async_trait::async_trait]
    impl Connect for FakeConnect {
        async fn connect(&self) -> Result<JuneApi, CallError> {
            Ok(JuneApi::new(Arc::new(self.0.clone()), Uuid::from_u128(5)))
        }
    }
    let harness = harness();
    harness.link.disconnect();
    harness.june.sign_out();
    let destination = Arc::new(JuneDestination::new(harness.link.clone()));
    let stop = Arc::new(Notify::new());
    let task = tokio::spawn(harness.link.clone().run(
        Arc::new(FakeConnect(harness.june.clone())),
        DeviceInfo {
            name: "Mac".to_owned(),
            platform: "macos".to_owned(),
            app_version: "0".to_owned(),
        },
        destination,
        stop.clone(),
    ));
    wait_for(|| harness.link.status().needs_sign_in).await;
    assert!(!harness.link.status().connected);
    assert!(!task.is_finished(), "the loop waits and tries again");
    stop.notify_one();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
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

#[tokio::test]
async fn consent_withdrawn_during_the_upload_still_deletes_the_profile_in_june() {
    let harness = harness();
    let ada = harness.person(1, "Ada");
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    let link = harness.link.clone();
    let person = ada.id;
    harness.june.before_answer(move |path, _| {
        if path == paths::PUT_PROFILE {
            link.set_consent(person, None);
        }
    });
    harness.link.push_profiles().await.unwrap();
    assert!(
        harness.june.profile(&id_string(ada.id)).is_some(),
        "it landed"
    );
    harness.link.send_deletions().await.unwrap();
    assert!(harness.june.profile(&id_string(ada.id)).is_none());
    assert_eq!(harness.link.consent(ada.id), None);
    harness.link.push_profiles().await.unwrap();
    assert_eq!(harness.june.calls_to(paths::PUT_PROFILE).len(), 1);
}

/// Sign-out closes the link: a delivery under way finishes first, and the
/// next one makes no call.
#[tokio::test(flavor = "multi_thread")]
async fn closing_waits_for_a_delivery_under_way_and_refuses_the_next() {
    let harness = Arc::new(harness());
    let first = harness.meeting(1);
    let second = harness.meeting(2);
    harness.june.before_answer(|path, _| {
        if path == paths::PUT_MEETING {
            std::thread::sleep(Duration::from_millis(300));
        }
    });
    let delivering = tokio::spawn({
        let harness = harness.clone();
        async move { harness.deliver(first.id).await }
    });
    wait_for(|| !harness.june.calls_to(paths::PUT_MEETING).is_empty()).await;
    harness.link.close().await;
    assert!(delivering.is_finished(), "close waited for the call");
    assert_eq!(status(&delivering.await.unwrap()), "Delivered");
    let refused = harness.deliver(second.id).await;
    assert_eq!(
        status(&refused),
        "failed: June could not be reached: Steno is signed out of June"
    );
    assert_eq!(harness.june.calls_to(paths::PUT_MEETING).len(), 1);
}

#[tokio::test]
async fn a_consent_withdrawn_while_another_profile_uploads_is_not_sent() {
    let harness = harness();
    let ada = harness.person(1, "Ada");
    let grace = harness.person(2, "Grace");
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    harness
        .link
        .set_consent(grace.id, Some(ConsentKind::Confirmed));
    let link = harness.link.clone();
    let ada_id = id_string(ada.id);
    // While the first upload runs, the other person's consent goes.
    harness.june.before_answer(move |path, args| {
        if path == paths::PUT_PROFILE {
            let other = if args["profile"]["personId"] == ada_id.as_str() {
                grace.id
            } else {
                ada.id
            };
            link.set_consent(other, None);
        }
    });
    harness.link.push_profiles().await.unwrap();
    let sent = harness.june.calls_to(paths::PUT_PROFILE);
    assert_eq!(sent.len(), 1, "only the first went");
}

/// With a consent confirmed after the deletion, June revives the profile.
#[tokio::test]
async fn consent_given_again_after_a_withdrawal_reaches_june() {
    let harness = harness_with_clock(Box::new(Utc::now));
    let ada = harness.person(1, "Ada");
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    harness.link.push_profiles().await.unwrap();
    harness.link.set_consent(ada.id, None);
    harness.link.send_deletions().await.unwrap();
    assert!(harness.june.profile(&id_string(ada.id)).is_none());
    tokio::time::sleep(Duration::from_millis(5)).await;
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    harness.link.push_profiles().await.unwrap();
    assert!(harness.june.profile(&id_string(ada.id)).is_some());
    assert!(harness.link.consent(ada.id).is_some());
    assert!(
        harness
            .store
            .person(ada.id)
            .unwrap()
            .unwrap()
            .embedding
            .is_some()
    );
}

/// June still refusing a profile (a consent no later than its deletion):
/// the consent goes, the voice stays here.
#[tokio::test]
async fn consent_given_again_after_a_withdrawal_keeps_the_voice_here() {
    let harness = harness();
    let ada = harness.person(1, "Ada");
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    harness.link.push_profiles().await.unwrap();
    harness.link.set_consent(ada.id, None);
    harness.link.send_deletions().await.unwrap();
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    harness
        .link
        .pass(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    // June refuses the profile it holds a tombstone for; the voice stays.
    assert!(
        harness
            .store
            .person(ada.id)
            .unwrap()
            .unwrap()
            .embedding
            .is_some()
    );
    assert_eq!(harness.link.consent(ada.id), None);
}

#[tokio::test]
async fn a_sync_as_another_account_forgets_the_previous_account_s_consents() {
    let harness = harness();
    let ada = harness.person(1, "Ada");
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    harness.link.meeting_deleted_here(Uuid::from_u128(77));
    harness.link.remember_account(steno_june::Account {
        user_id: "user_previous".to_owned(),
        email: None,
        name: None,
    });
    let grace = harness.person(2, "Grace");
    let report = harness
        .link
        .sync_once(
            &DeviceInfo {
                name: "cli".to_owned(),
                platform: "linux".to_owned(),
                app_version: "0".to_owned(),
            },
            &harness.destination,
            &[],
            &[(grace.id, ConsentKind::Confirmed)],
        )
        .await
        .unwrap();
    assert_eq!(report.account.user_id, "user_1");
    let sent: Vec<_> = harness
        .june
        .calls_to(paths::PUT_PROFILE)
        .into_iter()
        .map(|call| call.args["profile"]["personId"].clone())
        .collect();
    assert_eq!(sent, [serde_json::json!(id_string(grace.id))]);
    assert_eq!(
        harness.june.calls_to(paths::DELETE_MEETING),
        [] as [steno_june::testing::Call; 0]
    );
}

/// A recording another program holds is removed on a later pass, and the
/// deletion is acknowledged only then.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_resists_is_removed_later_before_the_acknowledgement() {
    use std::os::unix::fs::PermissionsExt as _;

    let harness = harness();
    let meeting = harness.meeting(1);
    harness.deliver(meeting.id).await;
    let recording = harness.recording(&meeting);
    // A folder whose entries cannot be removed holds the recording.
    let folder = recording.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(folder.join("probe"), b"").is_ok() {
        // Root ignores the mode: nothing resists, nothing to test.
        return;
    }

    harness.june.delete_meeting_in_june(&id_string(meeting.id));
    harness
        .link
        .apply_changes(&harness.changes().await)
        .await
        .unwrap();
    assert_eq!(harness.store.meeting(meeting.id).unwrap(), None);
    assert!(recording.exists(), "the folder resisted");
    assert!(
        !harness
            .june
            .acknowledged(&harness.device(), &id_string(meeting.id))
    );

    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    harness
        .link
        .pass(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    assert!(!recording.exists());
    assert!(
        harness
            .june
            .acknowledged(&harness.device(), &id_string(meeting.id))
    );
    assert!(harness.link.sync_state().leftover_files.is_empty());
}

/// A meeting deleted while its first upload runs: the deletion waits for
/// the upload, then removes what it created.
#[tokio::test]
async fn a_deletion_during_the_upload_follows_it() {
    let harness = harness();
    let meeting = harness.meeting(1);
    let link = harness.link.clone();
    let id = meeting.id;
    harness.june.before_answer(move |path, _| {
        if path == paths::PUT_MEETING {
            link.meeting_deleted_here(id);
        }
    });
    let delivered = harness.deliver(meeting.id).await;
    assert_eq!(
        status(&delivered),
        format!("failed: {}", DestinationError::Deleted)
    );
    assert!(harness.june.meeting(&id_string(meeting.id)).is_some());
    harness.link.send_deletions().await.unwrap();
    assert!(harness.june.is_tombstone(&id_string(meeting.id)));
}

#[tokio::test]
async fn a_retried_delivery_tells_the_app_and_receipts_belong_to_one_account() {
    let harness = harness();
    let meeting = harness.meeting(1);
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    harness.link.on_redelivered({
        let told = told.clone();
        Arc::new(move |id| told.lock().unwrap().push(id))
    });
    harness.link.remember_account(steno_june::Account {
        user_id: "user_1".to_owned(),
        email: None,
        name: None,
    });
    harness.june.fail_next(std::iter::repeat_n(
        CallError::Unreachable("offline".to_owned()),
        3,
    ));
    harness.deliver(meeting.id).await;
    harness
        .link
        .redeliver(&harness.destination, TimeDelta::seconds(-1))
        .await
        .unwrap();
    assert_eq!(*told.lock().unwrap(), [meeting.id]);
    let row = harness
        .library
        .june_delivery(meeting.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.receipt.unwrap().root, format!("{DEPLOYMENT}#user_1"));

    // Another account's receipt does not count: the meeting goes again.
    harness.link.remember_account(steno_june::Account {
        user_id: "user_2".to_owned(),
        email: None,
        name: None,
    });
    let puts = harness.june.calls_to(paths::PUT_MEETING).len();
    harness.deliver(meeting.id).await;
    assert_eq!(harness.june.calls_to(paths::PUT_MEETING).len(), puts + 1);
}

/// June takes at most 500 ids per kind in one acknowledgement.
#[tokio::test]
async fn many_june_deletions_are_acknowledged_in_batches() {
    let harness = harness();
    for n in 0..501 {
        harness
            .link
            .meeting_deleted_in_june(Uuid::from_u128(0xD000 + n));
    }
    harness
        .link
        .pass(&harness.destination, FAILED_ROW_RETRY)
        .await
        .unwrap();
    let acks: Vec<usize> = harness
        .june
        .calls_to(paths::ACK_DELETIONS)
        .iter()
        .map(|call| call.args["meetingIds"].as_array().unwrap().len())
        .collect();
    assert_eq!(acks, [500, 1]);
    assert_eq!(harness.link.sync_state().deleted_in_june.len(), 0);
}

/// `FakeJune` refuses more than 500 ids, as June does.
#[tokio::test]
async fn june_refuses_more_than_500_ids_in_one_acknowledgement() {
    let harness = harness();
    let ids: Vec<Uuid> = (0..501).map(|n| Uuid::from_u128(0xE000 + n)).collect();
    assert_eq!(
        harness.link.api().unwrap().ack_deletions(&ids, &[]).await,
        Err(CallError::Refused("too_many_ids".to_owned()))
    );
}

/// A profile June refuses does not hold up the meetings of the pass.
#[tokio::test]
async fn a_refused_profile_does_not_hold_up_the_meetings() {
    let harness = harness();
    let ada = harness.person(1, "Ada");
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    let meeting = harness.meeting(1);
    harness
        .store
        .save_delivery(&Delivery {
            id: Delivery::id_for(meeting.id, DESTINATION_ID),
            meeting_id: meeting.id,
            destination_id: DESTINATION_ID.to_owned(),
            status: DeliveryStatus::Pending,
            last_attempt_at: None,
            receipt: None,
        })
        .unwrap();
    harness
        .june
        .fail_next([CallError::Refused("feature_hidden".to_owned())]);
    let outcome = harness
        .link
        .pass(&harness.destination, FAILED_ROW_RETRY)
        .await;
    assert_eq!(
        outcome,
        Err(CallError::Refused("feature_hidden".to_owned()))
    );
    assert!(harness.june.meeting(&id_string(meeting.id)).is_some());
}

/// A delivery that waited while its meeting was deleted sends nothing.
#[tokio::test]
async fn a_delivery_of_a_meeting_deleted_meanwhile_sends_nothing() {
    let harness = harness();
    let meeting = harness.meeting(1);
    let export = harness.store.export(meeting.id).unwrap();
    harness.store.delete_meeting(meeting.id).unwrap();
    let refused = harness
        .destination
        .deliver(&export, None)
        .await
        .unwrap_err();
    assert_eq!(refused.to_string(), DestinationError::Deleted.to_string());
    assert_eq!(
        harness.june.calls_to(paths::PUT_MEETING),
        [] as [steno_june::testing::Call; 0]
    );
}

/// Consent given again while the profile's deletion runs is kept.
#[tokio::test]
async fn consent_renewed_during_the_deletion_is_kept() {
    // Ahead of June's clock, so the renewed consent dates after its
    // tombstone at millisecond precision.
    let harness = harness_with_clock(Box::new(|| Utc::now() + TimeDelta::seconds(1)));
    let ada = harness.person(1, "Ada");
    harness
        .link
        .set_consent(ada.id, Some(ConsentKind::Confirmed));
    harness.link.push_profiles().await.unwrap();
    harness.link.set_consent(ada.id, None);
    let link = harness.link.clone();
    let person = ada.id;
    harness.june.before_answer(move |path, _| {
        if path == paths::DELETE_PROFILE {
            link.set_consent(person, Some(ConsentKind::Confirmed));
        }
    });
    harness.link.send_deletions().await.unwrap();
    assert!(harness.link.consent(ada.id).is_some());
    tokio::time::sleep(Duration::from_millis(5)).await;
    harness.link.push_profiles().await.unwrap();
    assert!(harness.june.profile(&id_string(ada.id)).is_some());
}
