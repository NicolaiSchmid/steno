//! The wire shapes of the Steno sync API: what a meeting and a voice
//! profile look like when they leave the computer, against the golden June
//! replays (`Tests/Fixtures/snapshots/june/`).

use std::path::PathBuf;

use serde_json::{Value, json};
use steno_core::{Embedding, MeetingExport, Person};
use steno_june::wire::{
    Changes, Consent, ConsentKind, EMBEDDING_MODEL, ItemState, Profile, PutAnswer, PutStatus,
    WireError, wire_meeting,
};
use uuid::Uuid;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Tests/Fixtures")
}

/// The synthetic meeting every adapter golden is rendered from.
fn export() -> MeetingExport {
    serde_json::from_slice(
        &std::fs::read(fixtures().join("meetings/produktstrategie.json")).unwrap(),
    )
    .unwrap()
}

/// Compares with the golden; `STENO_RECORD_FIXTURES=1` writes it.
fn assert_golden(actual: &str, relative: &str) {
    let path = fixtures().join(relative);
    if std::env::var_os("STENO_RECORD_FIXTURES").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
    }
    let golden = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert_eq!(actual, golden, "{relative} differs");
}

#[test]
fn the_meeting_on_the_wire_is_the_golden() {
    let wire = wire_meeting(&export()).unwrap();
    let text = steno_core::json::to_canonical_string(&wire.value).unwrap();
    assert_golden(&format!("{text}\n"), "snapshots/june/put-meeting.json");
    assert_eq!(wire.content_sha256.len(), 32);
}

#[test]
fn no_audio_no_paths_no_calendar_id_and_no_embeddings_leave() {
    let mut export = export();
    export.meeting.calendar_event_id = Some("EK-EVENT-1".to_owned());
    for person in &mut export.persons {
        person.embedding = Some(Embedding(vec![0.123_456_7; Embedding::DIMENSION]));
    }
    for speaker in &mut export.speakers {
        speaker.sample_clip_url = Some("file:///Users/ada/Audio/clip.wav".to_owned());
    }
    assert!(export.audio.is_some(), "the fixture has a mixdown");
    let wire = wire_meeting(&export).unwrap();
    let text = wire.value.to_string();
    for absent in [
        "\"audio\"",
        "file://",
        "sampleClipURL",
        "calendarEventID",
        "EK-EVENT-1",
        "0.1234567",
    ] {
        assert!(!text.contains(absent), "{absent} left the computer");
    }
    assert!(wire.value["meeting"]["title"].is_string());
}

#[test]
fn ids_are_lowercase_everywhere_in_the_meeting() {
    let mut export = export();
    export.meeting.id = Uuid::parse_str("516EADE8-40E5-4434-8AAF-9214A21A604E").unwrap();
    assert!(serde_json::to_string(&export).unwrap().contains("516EADE8"));
    let wire = wire_meeting(&export).unwrap();
    assert_eq!(
        wire.value["meeting"]["id"],
        "516eade8-40e5-4434-8aaf-9214a21a604e"
    );
    let uppercase_id = regex_free_uppercase_uuid(&wire.value);
    assert_eq!(uppercase_id, None);
}

#[test]
fn text_that_reads_like_a_uuid_is_left_alone() {
    let mut export = export();
    export.meeting.title = "516EADE8-40E5-4434-8AAF-9214A21A604E".to_owned();
    let wire = wire_meeting(&export).unwrap();
    assert_eq!(
        wire.value["meeting"]["title"],
        "516EADE8-40E5-4434-8AAF-9214A21A604E"
    );
}

/// The first string that is a UUID with an uppercase letter.
fn regex_free_uppercase_uuid(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if Uuid::parse_str(text).is_ok() && text.len() == 36 => {
            (text.to_ascii_lowercase() != *text).then(|| text.clone())
        }
        Value::Array(items) => items.iter().find_map(regex_free_uppercase_uuid),
        Value::Object(map) => map.values().find_map(regex_free_uppercase_uuid),
        _ => None,
    }
}

#[test]
fn the_same_meeting_hashes_the_same_and_an_edit_does_not() {
    let first = wire_meeting(&export()).unwrap();
    assert_eq!(first, wire_meeting(&export()).unwrap());
    let mut edited = export();
    edited.meeting.title.push('!');
    assert_ne!(
        wire_meeting(&edited).unwrap().content_sha256,
        first.content_sha256
    );
    // A change only in what is stripped is no revision.
    let mut local_only = export();
    local_only.meeting.calendar_event_id = Some("EK".to_owned());
    assert_eq!(
        wire_meeting(&local_only).unwrap().content_sha256,
        first.content_sha256
    );
}

#[test]
fn a_meeting_over_the_limits_is_refused_before_sending() {
    let mut export = export();
    let segment = export.segments[0].clone();
    export.segments = (0..8_193)
        .map(|n| {
            let mut segment = segment.clone();
            segment.id = Uuid::from_u128(n);
            segment
        })
        .collect();
    assert_eq!(
        wire_meeting(&export),
        Err(WireError::TooManyItems("segments".to_owned()))
    );
    let mut export = self::export();
    export.segments[0].text = "x".repeat(9 * 1024 * 1024);
    assert!(matches!(wire_meeting(&export), Err(WireError::TooLarge(_))));
}

fn person() -> Person {
    Person {
        id: Uuid::parse_str("0B7D2C8E-1A60-4E5A-9F0E-2D8C1B5A6F01").unwrap(),
        display_name: "Ada Lovelace".to_owned(),
        email: Some("ada@example.com".to_owned()),
        embedding: Some(Embedding(
            (0..Embedding::DIMENSION)
                .map(|index| f32::from(u16::try_from(index).unwrap()) / 256.0)
                .collect(),
        )),
        sample_count: 4,
        created_at: chrono::DateTime::UNIX_EPOCH,
    }
}

fn consent() -> Consent {
    Consent {
        kind: ConsentKind::Confirmed,
        statement_version: "2026-12-11".to_owned(),
        confirmed_at: chrono::DateTime::from_timestamp(1_765_400_000, 0).unwrap(),
    }
}

#[test]
fn a_profile_round_trips_with_its_consent_and_little_endian_values() {
    let profile = Profile::of(&person(), &consent()).unwrap();
    let value = profile.to_value();
    assert_eq!(value["personId"], "0b7d2c8e-1a60-4e5a-9f0e-2d8c1b5a6f01");
    assert_eq!(value["embedding"]["model"], EMBEDDING_MODEL);
    assert_eq!(value["embedding"]["dimension"], 256);
    assert_eq!(value["consent"]["kind"], "confirmed");
    assert_eq!(value["consent"]["confirmedAt"], "2025-12-10T20:53:20.000Z");
    // 1/256 as little-endian f32 is 00 00 80 3b.
    let bytes = base64_decode(value["embedding"]["values"].as_str().unwrap());
    assert_eq!(&bytes[4..8], &[0x00, 0x00, 0x80, 0x3b]);
    assert_eq!(Profile::from_value(&value).unwrap(), profile);

    let mut own = consent();
    own.kind = ConsentKind::Own;
    assert_eq!(
        Profile::of(&person(), &own).unwrap().to_value()["consent"]["kind"],
        "self"
    );
}

fn base64_decode(text: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap()
}

#[test]
fn a_profile_needs_a_full_voice_and_june_s_profile_needs_our_model() {
    let mut voiceless = person();
    voiceless.embedding = None;
    assert_eq!(Profile::of(&voiceless, &consent()), None);
    voiceless.embedding = Some(Embedding(vec![0.0; 3]));
    assert_eq!(Profile::of(&voiceless, &consent()), None);

    let mut value = Profile::of(&person(), &consent()).unwrap().to_value();
    value["embedding"]["model"] = json!("other-model");
    assert!(Profile::from_value(&value).is_err());
    let mut value = Profile::of(&person(), &consent()).unwrap().to_value();
    value["consent"]["confirmedAt"] = json!(1_765_400_000_000_i64);
    assert_eq!(
        Profile::from_value(&value).unwrap().consent.confirmed_at,
        consent().confirmed_at
    );
}

#[test]
fn answers_are_read_as_the_contract_writes_them() {
    assert_eq!(
        PutAnswer::from_value(&json!({"status": "revised", "revision": 3.0})).unwrap(),
        PutAnswer {
            status: PutStatus::Revised,
            revision: 3
        }
    );
    assert!(PutAnswer::from_value(&json!({"status": "maybe"})).is_err());
    let changes = Changes::from_value(&json!({
        "meetings": [{"meetingId": "516eade8-40e5-4434-8aaf-9214a21a604e", "revision": 2, "state": "deleted", "updatedAt": 1}],
        "profiles": [{"personId": "0b7d2c8e-1a60-4e5a-9f0e-2d8c1b5a6f01", "revision": "4", "state": "present", "updatedAt": 1}],
    }))
    .unwrap();
    assert_eq!(changes.meetings[0].state, ItemState::Deleted);
    assert_eq!(changes.profiles[0].revision, 4);
}
