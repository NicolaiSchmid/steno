//! What crosses to June, in the shapes of the Steno sync API (June's plan
//! `.plans/2026-12-11-inbox-log-steno-sync.md`, "Steno sync API"): the
//! meeting as Steno's `MeetingExport` minus what must not leave the
//! computer, the voice profile with its consent, and the answers.
//!
//! Removed from the meeting (the spike's findings, kept):
//! - `audio`: the asset's local file URLs and its retention; audio never
//!   leaves the computer.
//! - `speakers[].sampleClipURL`: the local file URL of a voice clip.
//! - `meeting.calendarEventID`: the Mac calendar store's id, meaningless
//!   elsewhere.
//!
//! Embeddings have no serde form, so they are never in a meeting. Every
//! id field in the meeting is written lowercase, the form the API names
//! ids in, so a speaker's suggested person id matches the profile's.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use steno_core::content_hash::sha256;
use steno_core::{Embedding, MeetingExport, Person};
use uuid::Uuid;

/// The largest argument a Convex mutation takes (June's cap on
/// `putMeeting`).
pub const MAX_ARGUMENT_BYTES: usize = 8 * 1024 * 1024;
/// The most elements a Convex array holds.
pub const MAX_ARRAY_LENGTH: usize = 8_192;

/// Why a meeting or a profile cannot go to June as it is.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum WireError {
    #[error("the meeting could not be encoded: {0}")]
    Encode(String),
    #[error("the meeting is too large for June ({0} bytes, at most 8 MiB)")]
    TooLarge(usize),
    #[error("the meeting has more than {MAX_ARRAY_LENGTH} {0}, more than June takes")]
    TooManyItems(String),
    #[error("June's answer could not be read: {0}")]
    Answer(String),
}

/// An id as the API spells it: lowercase, hyphenated.
#[must_use]
pub fn id_string(id: Uuid) -> String {
    id.hyphenated().to_string()
}

/// The meeting as it goes to `putMeeting`, and the SHA-256 of its compact
/// `StenoJSON`, which the receipt keeps so the same content is not sent
/// twice.
#[derive(Debug, Clone, PartialEq)]
pub struct WireMeeting {
    pub value: Value,
    pub content_sha256: Vec<u8>,
}

/// The export with the local-only fields removed and ids lowercased.
/// Serialised to text first so an `f32` keeps its shortest form, as
/// `meeting.json` does.
pub fn wire_meeting(export: &MeetingExport) -> Result<WireMeeting, WireError> {
    let text =
        serde_json::to_string(export).map_err(|error| WireError::Encode(error.to_string()))?;
    let mut value: Value =
        serde_json::from_str(&text).map_err(|error| WireError::Encode(error.to_string()))?;
    if let Some(object) = value.as_object_mut() {
        object.remove("audio");
        if let Some(meeting) = object.get_mut("meeting").and_then(Value::as_object_mut) {
            meeting.remove("calendarEventID");
        }
        if let Some(speakers) = object.get_mut("speakers").and_then(Value::as_array_mut) {
            for speaker in speakers.iter_mut().filter_map(Value::as_object_mut) {
                speaker.remove("sampleClipURL");
            }
        }
    }
    lowercase_ids(&mut value);
    check_arrays(&value, "items")?;
    let compact = steno_core::json::to_compact_string(&value)
        .map_err(|error| WireError::Encode(error.to_string()))?;
    if compact.len() > MAX_ARGUMENT_BYTES {
        return Err(WireError::TooLarge(compact.len()));
    }
    Ok(WireMeeting {
        content_sha256: sha256(compact.as_bytes()),
        value,
    })
}

/// Lowercases the UUIDs in id fields: `id` and every key ending in `ID`
/// (`meetingID`, `personID`, `assigneePersonID`, …), and the lists under a
/// key ending in `IDs`. Text a user wrote is never touched, even when it
/// reads like a UUID.
fn lowercase_ids(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(lowercase_ids),
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if key == "id" || key.ends_with("ID") {
                    lowercase_id(item);
                } else if key.ends_with("IDs")
                    && let Value::Array(ids) = item
                {
                    ids.iter_mut().for_each(lowercase_id);
                } else {
                    lowercase_ids(item);
                }
            }
        }
        _ => {}
    }
}

fn lowercase_id(value: &mut Value) {
    if let Value::String(text) = value
        && text.len() == 36
        && let Some(id) = steno_core::json::parse_uuid(text)
    {
        *text = id_string(id);
    }
}

fn check_arrays(value: &Value, name: &str) -> Result<(), WireError> {
    match value {
        Value::Array(items) => {
            if items.len() > MAX_ARRAY_LENGTH {
                return Err(WireError::TooManyItems(name.to_owned()));
            }
            items.iter().try_for_each(|item| check_arrays(item, name))
        }
        Value::Object(map) => map
            .iter()
            .try_for_each(|(key, item)| check_arrays(item, key)),
        _ => Ok(()),
    }
}

/// What `putMeeting` and `putProfile` answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutStatus {
    Created,
    Revised,
    Unchanged,
    /// June deleted the item: the device deletes its copy.
    Deleted,
}

/// `{ status, revision }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PutAnswer {
    pub status: PutStatus,
    pub revision: i64,
}

impl PutAnswer {
    pub fn from_value(value: &Value) -> Result<Self, WireError> {
        let status = match value.get("status").and_then(Value::as_str) {
            Some("created") => PutStatus::Created,
            Some("revised") => PutStatus::Revised,
            Some("unchanged") => PutStatus::Unchanged,
            Some("deleted") => PutStatus::Deleted,
            other => return Err(WireError::Answer(format!("unknown status {other:?}"))),
        };
        Ok(PutAnswer {
            status,
            revision: value.get("revision").and_then(integer).unwrap_or(0),
        })
    }
}

/// A Convex number (a float64 on the wire) or an exported int64 (a
/// string) as an `i64`.
#[must_use]
pub fn integer(value: &Value) -> Option<i64> {
    match value {
        #[allow(clippy::cast_possible_truncation)]
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64)),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

/// Whether an item in `changes` is there or was deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemState {
    Present,
    Deleted,
}

/// One meeting or profile in `changes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub id: Uuid,
    pub revision: i64,
    pub state: ItemState,
}

/// `changes`' answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub meetings: Vec<Change>,
    pub profiles: Vec<Change>,
}

impl Changes {
    pub fn from_value(value: &Value) -> Result<Self, WireError> {
        Ok(Changes {
            meetings: changes_of(value, "meetings", "meetingId")?,
            profiles: changes_of(value, "profiles", "personId")?,
        })
    }
}

fn changes_of(value: &Value, list: &str, id_key: &str) -> Result<Vec<Change>, WireError> {
    let Some(items) = value.get(list) else {
        return Ok(Vec::new());
    };
    let items = items
        .as_array()
        .ok_or_else(|| WireError::Answer(format!("{list} is not a list")))?;
    items
        .iter()
        .map(|item| {
            let id = item
                .get(id_key)
                .and_then(Value::as_str)
                .and_then(|text| Uuid::parse_str(text).ok())
                .ok_or_else(|| WireError::Answer(format!("{list}: no {id_key}")))?;
            let state = match item.get("state").and_then(Value::as_str) {
                Some("deleted") => ItemState::Deleted,
                Some("present") => ItemState::Present,
                other => {
                    return Err(WireError::Answer(format!(
                        "{list}: unknown state {other:?}"
                    )));
                }
            };
            Ok(Change {
                id,
                revision: item.get("revision").and_then(integer).unwrap_or(0),
                state,
            })
        })
        .collect()
}

/// Who confirmed a voice profile's consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConsentKind {
    /// The profile is the user's own voice.
    #[serde(rename = "self")]
    Own,
    /// The user confirmed the person agreed.
    Confirmed,
}

/// The recorded consent a profile needs before it leaves the computer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Consent {
    pub kind: ConsentKind,
    /// [`STATEMENT_VERSION`] at the time of the confirmation.
    pub statement_version: String,
    #[serde(with = "steno_core::json::iso_time")]
    pub confirmed_at: DateTime<Utc>,
}

/// The version of the statements below; a change to their words is a new
/// version, and June keeps which one a consent was given under.
pub const STATEMENT_VERSION: &str = "2026-12-11";
/// What the user confirms for their own voice.
pub const OWN_VOICE_STATEMENT: &str =
    "This is my own voice. June may keep it to recognise me in my meetings.";
/// What the user confirms for someone else's voice.
pub const CONSENT_STATEMENT: &str =
    "This person agreed that June keeps their voice profile to recognise them in my meetings.";

/// A voice profile as `putProfile` takes it and `getProfile` returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub person_id: Uuid,
    pub display_name: String,
    pub email: Option<String>,
    pub embedding: Embedding,
    pub sample_count: i64,
    pub consent: Consent,
}

/// The model the embeddings come from (`steno-diarize`'s `WeSpeaker`
/// ResNet34-LM, 256 values); a profile from another model is
/// not comparable and is not applied.
pub const EMBEDDING_MODEL: &str = "wespeaker-resnet34-lm";

impl Profile {
    /// The profile of `person`, who has a voice and a consent.
    #[must_use]
    pub fn of(person: &Person, consent: &Consent) -> Option<Self> {
        let embedding = person.embedding.clone()?;
        (embedding.0.len() == Embedding::DIMENSION).then(|| Profile {
            person_id: person.id,
            display_name: person.display_name.clone(),
            email: person.email.clone(),
            embedding,
            sample_count: person.sample_count,
            consent: consent.clone(),
        })
    }

    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut value = json!({
            "personId": id_string(self.person_id),
            "displayName": self.display_name,
            "embedding": {
                "model": EMBEDDING_MODEL,
                "dimension": self.embedding.0.len(),
                "values": STANDARD.encode(self.embedding.to_bytes()),
            },
            "sampleCount": self.sample_count,
            "consent": {
                "kind": match self.consent.kind {
                    ConsentKind::Own => "self",
                    ConsentKind::Confirmed => "confirmed",
                },
                "statementVersion": self.consent.statement_version,
                "confirmedAt": steno_core::json::format_date(self.consent.confirmed_at),
            },
        });
        if let (Some(email), Some(object)) = (&self.email, value.as_object_mut()) {
            object.insert("email".to_owned(), Value::String(email.clone()));
        }
        value
    }

    /// SHA-256 of the profile's compact JSON, so an unchanged profile is
    /// not sent again.
    #[must_use]
    pub fn content_hash(&self) -> String {
        hex(&sha256(
            steno_core::json::to_compact_string(&self.to_value())
                .unwrap_or_default()
                .as_bytes(),
        ))
    }

    pub fn from_value(value: &Value) -> Result<Self, WireError> {
        let text = |key: &str| value.get(key).and_then(Value::as_str);
        let person_id = text("personId")
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or_else(|| WireError::Answer("profile: no personId".to_owned()))?;
        let embedding = value
            .get("embedding")
            .ok_or_else(|| WireError::Answer("profile: no embedding".to_owned()))?;
        let model = embedding.get("model").and_then(Value::as_str);
        if model != Some(EMBEDDING_MODEL) {
            return Err(WireError::Answer(format!(
                "profile: embedding model {model:?} is not {EMBEDDING_MODEL}"
            )));
        }
        let bytes = embedding
            .get("values")
            .and_then(Value::as_str)
            .and_then(|values| STANDARD.decode(values).ok())
            .ok_or_else(|| WireError::Answer("profile: unreadable embedding".to_owned()))?;
        let values = Embedding::from_bytes(&bytes)
            .filter(|values| values.0.len() == Embedding::DIMENSION)
            .ok_or_else(|| WireError::Answer("profile: embedding of the wrong size".to_owned()))?;
        let consent = value
            .get("consent")
            .ok_or_else(|| WireError::Answer("profile: no consent".to_owned()))?;
        let kind = match consent.get("kind").and_then(Value::as_str) {
            Some("self") => ConsentKind::Own,
            Some("confirmed") => ConsentKind::Confirmed,
            other => return Err(WireError::Answer(format!("profile: consent {other:?}"))),
        };
        let confirmed_at = consent
            .get("confirmedAt")
            .and_then(|at| match at {
                Value::String(text) => steno_core::json::parse_date(text),
                // Convex code may store milliseconds since the epoch.
                other => integer(other).and_then(DateTime::from_timestamp_millis),
            })
            .ok_or_else(|| WireError::Answer("profile: consent without a time".to_owned()))?;
        Ok(Profile {
            person_id,
            display_name: text("displayName").unwrap_or_default().to_owned(),
            email: text("email").map(str::to_owned),
            embedding: values,
            sample_count: value.get("sampleCount").and_then(integer).unwrap_or(0),
            consent: Consent {
                kind,
                statement_version: consent
                    .get("statementVersion")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                confirmed_at,
            },
        })
    }
}

/// `bytes` as lowercase hex.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}
