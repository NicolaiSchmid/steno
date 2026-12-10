//! The June destination against an in-process stand-in for June's ingest
//! endpoint (the spike's wire contract, `artifacts/june-destination-spike.md`):
//! create, unchanged, revision, delete, the refusals, the retries, the
//! coordinator's rows, and the exact bytes on the wire.

mod common;

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use common::*;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use steno_adapters::june::{RetryPolicy, wire_body};
use steno_adapters::{DeliveryCoordinator, JuneDestination, JuneError};
use steno_core::content_hash::sha256;
use steno_core::testing::InMemorySecretStore;
use steno_core::{
    Delivery, DeliveryDispatcher as _, DeliveryReceipt, DeliveryStatus, Destination, Embedding,
    JuneSettings, MeetingExport, SecretKey, SecretStore, Settings, SpeakerAssignment, Store,
};
use tokio::net::TcpListener;

const TOKEN: &str = "test-ingest-token";
/// The producer the goldens carry, so a version bump does not move them.
const GOLDEN_PRODUCER: &str = "steno@0.11.0-rc.5";

/// One request as June saw it.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    content_type: Option<String>,
    digest: Option<String>,
    body: Vec<u8>,
}

#[derive(Debug, Clone)]
struct Item {
    id: String,
    revision: i64,
    hash: Vec<u8>,
}

/// June's ingest endpoint as the contract describes it, in memory.
#[derive(Default)]
struct June {
    items: Mutex<HashMap<String, Item>>,
    seq: Mutex<i64>,
    seen: Mutex<Vec<Seen>>,
    /// Answers given before the contract's own, first in first out.
    script: Mutex<VecDeque<(u16, Value)>>,
    max_body: Mutex<Option<usize>>,
}

impl June {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn script(&self, answers: &[(u16, Value)]) {
        self.script.lock().unwrap().extend(answers.iter().cloned());
    }

    fn next_seq(&self) -> i64 {
        let mut seq = self.seq.lock().unwrap();
        *seq += 1;
        *seq
    }

    fn answer(&self, seen: &Seen) -> (u16, Value) {
        if let Some(scripted) = self.script.lock().unwrap().pop_front() {
            return scripted;
        }
        if seen.authorization.as_deref() != Some(&format!("Bearer {TOKEN}")) {
            return (401, json!({"error": "bad token"}));
        }
        let Some(meeting_id) = seen.path.strip_prefix("/ingest/v1/steno/meetings/") else {
            return (404, json!({"error": "no route"}));
        };
        let key = meeting_id.to_ascii_lowercase();
        match seen.method.as_str() {
            "PUT" => self.put(&key, seen),
            "DELETE" => {
                let removed = self.items.lock().unwrap().remove(&key);
                let seq = self.next_seq();
                (
                    200,
                    json!({
                        "itemId": removed.as_ref().map_or_else(|| format!("item-{key}"), |item| item.id.clone()),
                        "seq": seq,
                        "status": if removed.is_some() { "deleted" } else { "unknown" },
                    }),
                )
            }
            _ => (405, json!({"error": "method"})),
        }
    }

    fn put(&self, key: &str, seen: &Seen) -> (u16, Value) {
        if self
            .max_body
            .lock()
            .unwrap()
            .is_some_and(|max| seen.body.len() > max)
        {
            return (413, json!({"error": "too large"}));
        }
        let Ok(body) = serde_json::from_slice::<Value>(&seen.body) else {
            return (400, json!({"error": "not JSON"}));
        };
        if body["wireVersion"] != 1 {
            return (400, json!({"error": "unknown wireVersion"}));
        }
        let export = &body["export"];
        if export["schemaVersion"] != 1 {
            return (400, json!({"error": "unknown schemaVersion"}));
        }
        if export.get("audio").is_some() {
            return (400, json!({"error": "audio must not be sent"}));
        }
        if export["meeting"]["id"]
            .as_str()
            .map(str::to_ascii_lowercase)
            != Some(key.to_owned())
        {
            return (400, json!({"error": "meeting id does not match the path"}));
        }
        // The export re-printed with Steno's printer hashes to the digest
        // the header carries: the bytes are deterministic.
        let hash = sha256(
            steno_core::json::to_compact_string(export)
                .unwrap()
                .as_bytes(),
        );
        let mut items = self.items.lock().unwrap();
        let (status, item) = match items.get(key) {
            Some(item) if item.hash == hash => ("unchanged", item.clone()),
            Some(item) => (
                "revised",
                Item {
                    revision: item.revision + 1,
                    hash,
                    ..item.clone()
                },
            ),
            None => (
                "created",
                Item {
                    id: format!("item-{key}"),
                    revision: 1,
                    hash,
                },
            ),
        };
        items.insert(key.to_owned(), item.clone());
        drop(items);
        let seq = self.next_seq();
        (
            200,
            json!({"itemId": item.id, "revision": item.revision, "seq": seq, "status": status}),
        )
    }
}

/// Serves `june` on a loopback port until the test ends.
async fn serve(june: Arc<June>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let june = Arc::clone(&june);
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let june = Arc::clone(&june);
                    async move {
                        let (parts, body) = request.into_parts();
                        let header = |name: &str| {
                            parts
                                .headers
                                .get(name)
                                .and_then(|value| value.to_str().ok())
                                .map(str::to_owned)
                        };
                        let seen = Seen {
                            method: parts.method.to_string(),
                            path: parts.uri.path().to_owned(),
                            authorization: header("authorization"),
                            content_type: header("content-type"),
                            digest: header("x-steno-content-sha256"),
                            body: body.collect().await?.to_bytes().to_vec(),
                        };
                        june.seen.lock().unwrap().push(seen.clone());
                        let (status, answer) = june.answer(&seen);
                        Ok::<_, hyper::Error>(
                            Response::builder()
                                .status(status)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(answer.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    address
}

fn quick() -> RetryPolicy {
    RetryPolicy {
        attempts: 3,
        first_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(5),
        timeout: Duration::from_secs(5),
    }
}

async fn stand_in() -> (Arc<June>, JuneDestination) {
    let june = Arc::new(June::default());
    let address = serve(Arc::clone(&june)).await;
    let destination =
        JuneDestination::with_fixed_token(&format!("http://{address}/"), TOKEN).with_retry(quick());
    (june, destination)
}

/// Steno's `meeting.json` golden, the export the wire fixtures start from.
fn fixture_export() -> MeetingExport {
    serde_json::from_slice(&fixture("exports/meeting-export.json")).unwrap()
}

/// The fixture after the user named "Speaker 2": confirmed as Jérôme, whose
/// name gained a surname.
fn renamed(mut export: MeetingExport) -> MeetingExport {
    let jerome = export.speakers[1].person_id().unwrap();
    export.speakers[1].assignment = SpeakerAssignment::Confirmed { person_id: jerome };
    let person = export.persons.iter_mut().find(|p| p.id == jerome).unwrap();
    "Jérôme Martin".clone_into(&mut person.display_name);
    export
}

fn compare_golden(name: &str, actual: &[u8]) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../Tests/Fixtures/snapshots/june")
        .join(name);
    if std::env::var("STENO_UPDATE_SNAPSHOTS").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
    }
    let expected =
        std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert_eq!(
        String::from_utf8_lossy(actual),
        String::from_utf8_lossy(&expected),
        "{name}; STENO_UPDATE_SNAPSHOTS=1 rewrites it"
    );
}

/// The body June receives for the fixture and for its renamed form, byte
/// for byte: the June side replays these files in its own tests.
#[test]
fn the_wire_bodies_match_their_goldens() {
    let created = wire_body(&fixture_export(), GOLDEN_PRODUCER).unwrap();
    compare_golden("put-created.json", &created.bytes);
    let revised = wire_body(&renamed(fixture_export()), GOLDEN_PRODUCER).unwrap();
    compare_golden("put-revised.json", &revised.bytes);
    assert_ne!(created.content_sha256, revised.content_sha256);
    assert_eq!(
        steno_adapters::june::producer(),
        format!("steno@{}", env!("CARGO_PKG_VERSION"))
    );
}

/// Nothing that names a file on this computer, no audio, no embedding and
/// no calendar id leaves it; everything else of the export does.
#[test]
fn the_body_carries_no_audio_paths_embeddings_or_calendar_ids() {
    let mut export = fixture_export();
    let marker = 0.123_456_7_f32;
    for speaker in &mut export.speakers {
        speaker.embedding = Some(Embedding(vec![marker; Embedding::DIMENSION]));
    }
    for person in &mut export.persons {
        person.embedding = Some(Embedding(vec![marker; Embedding::DIMENSION]));
    }
    let body = wire_body(&export, GOLDEN_PRODUCER).unwrap();
    let text = String::from_utf8(body.bytes.clone()).unwrap();
    for forbidden in [
        "file://",
        "/tmp/steno",
        "master.caf",
        "audio.m4a",
        ".wav",
        "mixdownURL",
        "sidecars16k",
        "sampleClipURL",
        "calendarEventID",
        "event-1",
        "embedding",
        "0.1234567",
    ] {
        assert!(!text.contains(forbidden), "{forbidden} is in the body");
    }
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["wireVersion"], 1);
    assert_eq!(value["producer"], GOLDEN_PRODUCER);
    assert!(value["export"].get("audio").is_none());
    assert_eq!(value["export"]["schemaVersion"], 1);
    assert_eq!(value["export"]["segments"].as_array().unwrap().len(), 3);
    assert_eq!(
        value["export"]["meeting"]["scratchpad"],
        "Nachfassen wegen Budget."
    );
    // What the export keeps decodes back as the export minus those fields.
    let back: MeetingExport = serde_json::from_value(value["export"].clone()).unwrap();
    assert!(back.audio.is_none() && back.meeting.calendar_event_id.is_none());
    assert!(back.speakers.iter().all(|s| s.sample_clip_url.is_none()));
    assert_eq!(back.segments, fixture_export().segments);
}

/// Create, then the same content again without a request, then June's own
/// "unchanged" when the receipt is gone, then a revision after a rename.
#[tokio::test(flavor = "multi_thread")]
async fn create_unchanged_and_revision() {
    let (june, destination) = stand_in().await;
    let export = fixture_export();
    let created = destination.deliver(&export, None).await.unwrap();
    let item = created.remote.clone().unwrap();
    assert_eq!(item.revision, 1);
    assert_eq!(item.item_id, "item-00000000-0000-0000-0000-000000000001");
    assert_eq!(created.root, destination.base_url());
    let seen = june.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "PUT");
    assert_eq!(
        seen[0].path,
        "/ingest/v1/steno/meetings/00000000-0000-0000-0000-000000000001"
    );
    assert_eq!(
        seen[0].authorization.as_deref(),
        Some("Bearer test-ingest-token")
    );
    assert_eq!(seen[0].content_type.as_deref(), Some("application/json"));
    let body = wire_body(&export, &steno_adapters::june::producer()).unwrap();
    assert_eq!(seen[0].body, body.bytes, "the bytes wire_body builds");
    assert_eq!(item.content_sha256, body.content_sha256);
    assert_eq!(
        seen[0].digest.as_deref(),
        Some(steno_adapters::june::wire::hex(&body.content_sha256).as_str())
    );

    // Same content, receipt held: no request, the same receipt.
    let again = destination.deliver(&export, Some(&created)).await.unwrap();
    assert_eq!(again, created);
    assert_eq!(june.seen().len(), 1, "no request for unchanged content");

    // A Steno update alone changes nothing June stores.
    let updated = destination.clone().with_producer("steno@99.0.0");
    let after_update = updated.deliver(&export, Some(&created)).await.unwrap();
    assert_eq!(after_update, created);
    assert_eq!(june.seen().len(), 1);

    // The receipt lost: June answers unchanged with the same revision.
    let lost = destination.deliver(&export, None).await.unwrap();
    assert_eq!(lost.remote, created.remote);
    assert_eq!(june.seen().len(), 2);

    // A speaker named: a new revision.
    let revised = destination
        .deliver(&renamed(export.clone()), Some(&created))
        .await
        .unwrap();
    let revision = revised.remote.unwrap();
    assert_eq!(revision.revision, 2);
    assert_eq!(revision.item_id, item.item_id);
    assert_ne!(revision.content_sha256, item.content_sha256);
    assert_eq!(june.seen().len(), 3);
}

/// A receipt from another June (the base URL changed) does not count.
#[tokio::test(flavor = "multi_thread")]
async fn a_receipt_from_another_base_url_is_delivered_again() {
    let (june, destination) = stand_in().await;
    let export = fixture_export();
    let mut created = destination.deliver(&export, None).await.unwrap();
    created.root = "https://other.june.example".to_owned();
    destination.deliver(&export, Some(&created)).await.unwrap();
    assert_eq!(june.seen().len(), 2);
}

/// Withdrawing sends a DELETE for a delivered meeting, nothing for one
/// June never got, and a second DELETE is still fine.
#[tokio::test(flavor = "multi_thread")]
async fn withdraw_deletes_what_was_delivered() {
    let (june, destination) = stand_in().await;
    let export = fixture_export();
    let id = export.meeting.id;
    destination.withdraw(id, None).await.unwrap();
    assert!(june.seen().is_empty(), "never delivered: nothing sent");

    let receipt = destination.deliver(&export, None).await.unwrap();
    destination.withdraw(id, Some(&receipt)).await.unwrap();
    destination.withdraw(id, Some(&receipt)).await.unwrap();
    let seen = june.seen();
    assert_eq!(
        seen.iter().map(|s| s.method.as_str()).collect::<Vec<_>>(),
        ["PUT", "DELETE", "DELETE"]
    );
    assert_eq!(seen[1].body, b"");
    assert!(june.items.lock().unwrap().is_empty());
}

/// 401, 400 and 413 fail at once with words for the user; 500 and 429 are
/// tried again, and fail once the attempts run out.
#[tokio::test(flavor = "multi_thread")]
async fn refusals_map_to_errors_and_only_server_errors_retry() {
    let export = fixture_export();

    let (june, destination) = stand_in().await;
    june.script(&[(401, json!({"error": "bad token"}))]);
    let error = destination.deliver_export(&export, None).await.unwrap_err();
    assert_eq!(error, JuneError::Unauthorized);
    assert!(error.to_string().contains("Sign in again"));
    assert_eq!(june.seen().len(), 1);

    let (june, destination) = stand_in().await;
    june.script(&[(400, json!({"error": "unknown schemaVersion 2"}))]);
    let error = destination.deliver_export(&export, None).await.unwrap_err();
    assert_eq!(
        error,
        JuneError::Rejected("unknown schemaVersion 2".to_owned())
    );
    assert_eq!(june.seen().len(), 1);

    let (june, destination) = stand_in().await;
    *june.max_body.lock().unwrap() = Some(100);
    let error = destination.deliver_export(&export, None).await.unwrap_err();
    let size = wire_body(&export, &steno_adapters::june::producer())
        .unwrap()
        .bytes
        .len();
    assert_eq!(error, JuneError::TooLarge(size));
    assert_eq!(june.seen().len(), 1);

    let (june, destination) = stand_in().await;
    june.script(&[(500, json!({})), (429, json!({}))]);
    let receipt = destination.deliver_export(&export, None).await.unwrap();
    assert_eq!(receipt.remote.unwrap().revision, 1);
    assert_eq!(june.seen().len(), 3, "two retries, then created");

    let (june, destination) = stand_in().await;
    june.script(&[(503, json!({})), (503, json!({})), (503, json!({}))]);
    let error = destination.deliver_export(&export, None).await.unwrap_err();
    assert_eq!(error, JuneError::Unavailable(503));
    assert_eq!(june.seen().len(), 3, "three attempts");
}

/// No token, a plain-http address off this computer, an unreachable June.
#[tokio::test(flavor = "multi_thread")]
async fn configuration_and_network_failures() {
    let export = fixture_export();
    let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    let settings = JuneSettings {
        base_url: "https://june.example".to_owned(),
        extra: serde_json::Map::new(),
    };
    let unsigned = JuneDestination::new(&settings, Arc::clone(&secrets));
    assert_eq!(
        unsigned.deliver_export(&export, None).await.unwrap_err(),
        JuneError::NotSignedIn
    );
    assert!(unsigned.validate().await.is_err());
    secrets
        .set_secret(&SecretKey(JuneSettings::TOKEN_KEY.to_owned()), Some(TOKEN))
        .await
        .unwrap();
    assert!(
        unsigned.validate().await.is_ok(),
        "the token is read at each use"
    );

    let plain = JuneDestination::with_fixed_token("http://june.example", TOKEN);
    assert!(matches!(
        plain.deliver_export(&export, None).await.unwrap_err(),
        JuneError::InvalidBaseUrl(_)
    ));

    let offline =
        JuneDestination::with_fixed_token(&closed_port().await, TOKEN).with_retry(quick());
    let error = offline.deliver_export(&export, None).await.unwrap_err();
    assert!(matches!(error, JuneError::Unreachable(_)), "{error}");
    assert!(error.to_string().contains("tries again later"));
}

/// A loopback URL nothing listens on.
async fn closed_port() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{address}")
}

/// What the coordinator does with June offline: the row fails with June's
/// words and keeps no receipt; the launch recovery picks a failed row up
/// only a day after the attempt, a pending one at once. Back online, the
/// next run delivers.
#[tokio::test(flavor = "multi_thread")]
async fn offline_june_leaves_a_failed_row_the_launch_retries_a_day_later() {
    let store = Arc::new(Store::in_memory().unwrap());
    store.save_settings(&Settings::default()).unwrap();
    let export = populate(&store);
    let now = export.meeting.updated_at;
    let offline = closed_port().await;
    let destination: Arc<dyn Destination> =
        Arc::new(JuneDestination::with_fixed_token(&offline, TOKEN).with_retry(quick()));
    let coordinator = DeliveryCoordinator::with_destinations(
        Arc::clone(&store),
        Box::new(move |_| vec![Arc::clone(&destination)]),
        Box::new(move || now),
    );
    let rows = coordinator.deliver_all(meeting_id()).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].destination_id, "june");
    let DeliveryStatus::Failed(message) = &rows[0].status else {
        panic!("{:?}", rows[0].status);
    };
    assert!(
        message.starts_with("June could not be reached"),
        "{message}"
    );
    assert!(rows[0].receipt.is_none());

    let hour = chrono::Duration::hours(1);
    assert!(
        store
            .meetings_with_unfinished_deliveries(now + hour, steno_pipeline_redeliver_after())
            .unwrap()
            .is_empty(),
        "a failed row waits a day"
    );
    assert_eq!(
        store
            .meetings_with_unfinished_deliveries(now + hour * 25, steno_pipeline_redeliver_after())
            .unwrap(),
        [meeting_id()]
    );
    coordinator.mark_pending(meeting_id());
    assert_eq!(
        store
            .meetings_with_unfinished_deliveries(now + hour, steno_pipeline_redeliver_after())
            .unwrap(),
        [meeting_id()],
        "a pending row goes at the next launch"
    );

    // Back online: delivered, the receipt stored and read back whole.
    let (_june, online) = stand_in().await;
    let online: Arc<dyn Destination> = Arc::new(online);
    let coordinator = DeliveryCoordinator::with_destinations(
        Arc::clone(&store),
        Box::new(move |_| vec![Arc::clone(&online)]),
        Box::new(move || now),
    );
    let rows = coordinator.deliver_all(meeting_id()).await;
    assert_eq!(rows[0].status, DeliveryStatus::Delivered);
    let stored: Vec<Delivery> = store.deliveries(meeting_id()).unwrap();
    assert_eq!(stored, rows);
    assert_eq!(
        stored[0]
            .receipt
            .as_ref()
            .unwrap()
            .remote
            .as_ref()
            .unwrap()
            .revision,
        1
    );
}

/// `REDELIVER_AFTER` of `steno-pipeline`, which this crate does not
/// depend on.
fn steno_pipeline_redeliver_after() -> chrono::TimeDelta {
    chrono::TimeDelta::hours(24)
}

/// A folder receipt's JSON is unchanged by the remote field; a remote one
/// carries it.
#[test]
fn receipts_keep_their_json() {
    let folder = DeliveryReceipt {
        root: "/vault".to_owned(),
        folder: "Meetings/x".to_owned(),
        files: Vec::new(),
        renderer_version: 2,
        warnings: Vec::new(),
        remote: None,
    };
    assert_eq!(
        serde_json::to_string(&folder).unwrap(),
        r#"{"root":"/vault","folder":"Meetings/x","files":[],"rendererVersion":2}"#
    );
    let remote = DeliveryReceipt {
        remote: Some(steno_core::RemoteItem {
            item_id: "item-1".to_owned(),
            revision: 3,
            content_sha256: vec![0xab; 32],
        }),
        ..folder
    };
    let text = serde_json::to_string(&remote).unwrap();
    assert!(
        text.contains(r#""remote":{"itemId":"item-1","revision":3,"contentSha256":""#),
        "{text}"
    );
    assert_eq!(
        serde_json::from_str::<DeliveryReceipt>(&text).unwrap(),
        remote
    );
}

/// The settings' factory adds June only when configured.
#[test]
fn the_settings_turn_june_on() {
    let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    let mut settings = Settings::default();
    assert!(DeliveryCoordinator::destinations_with_secrets(&settings, &secrets).is_empty());
    settings.june = Some(JuneSettings {
        base_url: "https://june.example".to_owned(),
        extra: serde_json::Map::new(),
    });
    let destinations = DeliveryCoordinator::destinations_with_secrets(&settings, &secrets);
    assert_eq!(
        destinations.iter().map(|d| d.id()).collect::<Vec<_>>(),
        ["june"]
    );
}
