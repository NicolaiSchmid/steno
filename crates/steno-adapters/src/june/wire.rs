//! The ingest body: `{"export": …, "producer": …, "wireVersion": 1}` in the
//! `StenoJSON` compact form (sorted keys, no whitespace), so the same
//! export always gives the same bytes.
//!
//! The export is the [`MeetingExport`] every destination receives minus what
//! must not leave the computer:
//! - `audio`: the asset's local file URLs (master, mixdown, 16 kHz
//!   sidecars) and its retention; audio never leaves the device.
//! - `speakers[].sampleClipURL`: the local file URL of a voice clip.
//! - `meeting.calendarEventID`: `EventKit`'s `eventIdentifier`, an id of
//!   the Mac's calendar store that means nothing elsewhere.
//!
//! Embeddings have no serde form, so they are never in the JSON.

use serde_json::{Value, json};
use steno_core::MeetingExport;
use steno_core::content_hash::sha256;

/// The body's own version, which June checks before it reads the export.
pub const WIRE_VERSION: i64 = 1;

/// `steno@<version>`, the `producer` June records with each revision.
#[must_use]
pub fn producer() -> String {
    format!("steno@{}", env!("CARGO_PKG_VERSION"))
}

/// The request body and the SHA-256 of the export inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireBody {
    pub bytes: Vec<u8>,
    /// SHA-256 of the compact export alone, without `producer` and
    /// `wireVersion`, so a Steno update with the same export is unchanged.
    pub content_sha256: Vec<u8>,
}

/// The export as it goes on the wire, with the local-only fields removed.
/// Serialised to text first so an `f32` keeps its shortest form, as
/// `meeting.json` does.
pub fn wire_export(export: &MeetingExport) -> Result<Value, serde_json::Error> {
    let mut value: Value = serde_json::from_str(&serde_json::to_string(export)?)?;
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
    Ok(value)
}

/// The body for `export` as `producer` sends it.
pub fn wire_body(export: &MeetingExport, producer: &str) -> Result<WireBody, serde_json::Error> {
    let export = wire_export(export)?;
    let content_sha256 = sha256(steno_core::json::to_compact_string(&export)?.as_bytes());
    let body = json!({
        "wireVersion": WIRE_VERSION,
        "producer": producer,
        "export": export,
    });
    Ok(WireBody {
        bytes: steno_core::json::to_compact_string(&body)?.into_bytes(),
        content_sha256,
    })
}

/// `bytes` as lowercase hex, the form headers and logs carry a digest in.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}
