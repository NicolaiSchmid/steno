//! One snapshot per Settings section. Each carries the section's subtitle
//! for the Settings sidebar so the page never derives status text.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use steno_core::json::{iso_time, iso_time_opt, uuid_text};
use steno_core::string_enum;
use uuid::Uuid;

use crate::envelope::{BridgeTopic, PermissionKind, PermissionState};
use crate::snapshots::Snapshot;

// settings.general

string_enum! {
    pub enum GeneralLoginItem {
        NotRegistered = "notRegistered",
        Enabled = "enabled",
        RequiresApproval = "requiresApproval",
        NotFound = "notFound",
    }
}

string_enum! {
    pub enum GeneralUpdatesOutcome {
        NotChecked = "notChecked",
        UpToDate = "upToDate",
        Available = "available",
        Failed = "failed",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneralUpdates {
    pub can_check: bool,
    pub automatically_checks: bool,
    pub automatically_downloads: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "iso_time_opt"
    )]
    pub last_check_at: Option<DateTime<Utc>>,
    pub outcome: GeneralUpdatesOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Where updates come from when a package manager delivers them, which
    /// the Updates row shows instead of its check and its switches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_note: Option<String>,
}

/// A summary template with the sentence shown under the picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
}

string_enum! {
    pub enum GeneralAcknowledgementGroup {
        SpeechModels = "speechModels",
        Libraries = "libraries",
    }
}

/// One line of the Acknowledgements dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralAcknowledgement {
    pub group: GeneralAcknowledgementGroup,
    pub name: String,
    pub licence: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneralSettingsSnapshot {
    pub subtitle: String,
    pub version: String,
    pub login_item: GeneralLoginItem,
    /// The line under launch at login when the system starts the app and
    /// owns the setting; the page then shows the switch on and locked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_item_note: Option<String>,
    pub detection_enabled: bool,
    #[serde(rename = "defaultTemplateID")]
    pub default_template_id: String,
    pub templates: Vec<GeneralTemplate>,
    pub calendar_permission: PermissionState,
    pub requesting_calendar: bool,
    pub updates: GeneralUpdates,
    pub acknowledgements: Vec<GeneralAcknowledgement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_details: Option<String>,
}

impl Snapshot for GeneralSettingsSnapshot {
    const TOPIC: BridgeTopic = BridgeTopic::SettingsGeneral;
}

// settings.recording

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingDevice {
    pub uid: String,
    pub name: String,
}

string_enum! {
    pub enum RetentionMode {
        DeleteAfterProcessing = "deleteAfterProcessing",
        KeepDays = "keepDays",
        KeepForever = "keepForever",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingRetention {
    pub mode: RetentionMode,
    pub days: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingPermission {
    pub kind: PermissionKind,
    pub state: PermissionState,
    pub is_requesting: bool,
    /// The system audio test was refused, or stopped, because a recording
    /// is under way: its tone would be in the recording. Left out when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waits_for_recording: bool,
}

string_enum! {
    /// Whether `folder_usage_bytes` is a figure, still being measured, or
    /// could not be measured.
    pub enum RecordingFolderUsage {
        Measuring = "measuring",
        Measured = "measured",
        Unavailable = "unavailable",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingSettingsSnapshot {
    pub subtitle: String,
    pub devices: Vec<RecordingDevice>,
    /// Absent means the system default input.
    #[serde(
        rename = "inputDeviceUID",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub input_device_uid: Option<String>,
    pub audio_folder_path: String,
    pub audio_folder_name: String,
    pub folder_usage: RecordingFolderUsage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_usage_bytes: Option<i64>,
    pub retention: RecordingRetention,
    /// The sentence under the retention picker for the current rule.
    pub retention_footnote: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_forever_count: Option<i64>,
    pub permissions: Vec<RecordingPermission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_details: Option<String>,
}

impl Snapshot for RecordingSettingsSnapshot {
    const TOPIC: BridgeTopic = BridgeTopic::SettingsRecording;
}

// settings.transcription

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptionEngine {
    pub id: String,
    pub name: String,
}

string_enum! {
    pub enum TranscriptionAssetState {
        Absent = "absent",
        Downloading = "downloading",
        Installed = "installed",
        Failed = "failed",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionAsset {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub state: TranscriptionAssetState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_fraction: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionSettingsSnapshot {
    pub subtitle: String,
    #[serde(rename = "engineID")]
    pub engine_id: String,
    pub engines: Vec<TranscriptionEngine>,
    pub shows_engine_picker: bool,
    pub assets: Vec<TranscriptionAsset>,
    pub all_installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_details: Option<String>,
}

impl Snapshot for TranscriptionSettingsSnapshot {
    const TOPIC: BridgeTopic = BridgeTopic::SettingsTranscription;
}

// settings.summaries

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummariesPreset {
    pub id: String,
    pub title: String,
    #[serde(rename = "needsAPIKey")]
    pub needs_api_key: bool,
    pub shows_server_field: bool,
    pub model_placeholder: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummariesTestResult {
    pub ok: bool,
    pub message: String,
}

string_enum! {
    /// Where the host keeps a saved API key: the platform keyring (the
    /// Keychain, the Windows credential store, the Secret Service) or the
    /// owner-only secrets file (Linux without a keyring).
    pub enum SummariesKeyStore {
        Keyring = "keyring",
        File = "file",
    }
}

string_enum! {
    pub enum SummariesCodexSignIn {
        NotChecked = "notChecked",
        SignedIn = "signedIn",
        Unavailable = "unavailable",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummariesCodexModel {
    pub slug: String,
    pub name: String,
}

/// The Codex preset, which summarises through the Codex sign-in on this Mac
/// instead of an API key: what that sign-in looks like, whether the user has
/// confirmed using it, and the model list once confirmed. Set only while
/// that preset is selected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummariesCodex {
    pub confirmed: bool,
    pub sign_in: SummariesCodexSignIn,
    /// The account line while signed in; the reason while unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_detail: Option<String>,
    /// The picked model slug; empty until the list arrives or the user picks.
    pub model: String,
    pub models: Vec<SummariesCodexModel>,
    pub is_loading_models: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummariesSettingsSnapshot {
    pub subtitle: String,
    pub presets: Vec<SummariesPreset>,
    #[serde(rename = "presetID")]
    pub preset_id: String,
    #[serde(rename = "baseURL")]
    pub base_url: String,
    pub model: String,
    pub context_tokens: String,
    pub default_context_tokens: i64,
    #[serde(rename = "hasAPIKey")]
    pub has_api_key: bool,
    pub is_configured: bool,
    pub is_testing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_result: Option<SummariesTestResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<SummariesCodex>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_details: Option<String>,
    /// Where a saved key lives; absent when the host does not say or has not
    /// chosen yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_store: Option<SummariesKeyStore>,
}

impl Snapshot for SummariesSettingsSnapshot {
    const TOPIC: BridgeTopic = BridgeTopic::SettingsSummaries;
}

// settings.export

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSettingsSnapshot {
    pub subtitle: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_name: Option<String>,
    pub people_folder: String,
    pub include_audio: bool,
    pub task_tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_message: Option<String>,
    pub saved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_details: Option<String>,
}

impl Snapshot for ExportSettingsSnapshot {
    const TOPIC: BridgeTopic = BridgeTopic::SettingsExport;
}

// settings.iphone

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneDevice {
    #[serde(with = "uuid_text")]
    pub id: Uuid,
    pub name: String,
    #[serde(with = "iso_time")]
    pub paired_at: DateTime<Utc>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "iso_time_opt"
    )]
    pub last_seen_at: Option<DateTime<Utc>>,
}

string_enum! {
    pub enum PhoneListenerState {
        Unavailable = "unavailable",
        Stopped = "stopped",
        Starting = "starting",
        Listening = "listening",
        Failed = "failed",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneListener {
    pub state: PhoneListenerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhonePairing {
    #[serde(with = "iso_time")]
    pub expires_at: DateTime<Utc>,
    /// The QR code as a base64 PNG; the page draws it in an `img`.
    #[serde(rename = "qrPNGBase64")]
    pub qr_png_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneReceipt {
    #[serde(rename = "deviceID", with = "uuid_text")]
    pub device_id: Uuid,
    #[serde(rename = "recordingID", with = "uuid_text")]
    pub recording_id: Uuid,
    pub received_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<i64>,
}

string_enum! {
    /// Why phone handover is off and waits for the user: Steno never makes a
    /// new pairing over the one the paired phones know.
    pub enum PhoneWaitingReason {
        /// The previous version's pairing did not come over: macOS refused
        /// its export, the export failed, or the step was put off.
        ImportDenied = "importDenied",
        /// This computer's pairing could not be read: a refused prompt, a
        /// locked keyring.
        Unreadable = "unreadable",
        /// The pairing the phones know is no longer stored, though a phone
        /// is paired or its fingerprint is recorded.
        Missing = "missing",
        /// Another pairing is stored than the one the phones know, or, with
        /// none recorded, one no paired phone knows.
        Replaced = "replaced",
        /// With no pairing recorded, the paired phones do not all know one
        /// pairing, but some know one.
        PartlyReplaced = "partlyReplaced",
        /// A file in Steno's data folder could not be opened; only a fix
        /// outside the app helps.
        FileNotOpened = "fileNotOpened",
        /// With no pairing recorded, a pairing starts after now on this
        /// computer's clock, so which one the phones know cannot be told.
        ClockBehind = "clockBehind",
    }
}

/// Phone handover waits: the section offers Try again and Pair again
/// instead of a new pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneWaiting {
    pub reason: PhoneWaitingReason,
    /// What happened and what to do, in the section's words.
    pub message: String,
    /// Try again or Pair again is under way; a keychain prompt may be up.
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneSettingsSnapshot {
    pub subtitle: String,
    #[serde(rename = "macID", default, skip_serializing_if = "Option::is_none")]
    pub mac_id: Option<String>,
    pub devices: Vec<PhoneDevice>,
    pub listener: PhoneListener,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing: Option<PhonePairing>,
    pub receipts: Vec<PhoneReceipt>,
    /// Set while phone handover waits for Try again or Pair again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<PhoneWaiting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_details: Option<String>,
}

impl Snapshot for PhoneSettingsSnapshot {
    const TOPIC: BridgeTopic = BridgeTopic::SettingsPhone;
}

// settings.june

/// The signed-in June account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JuneAccount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// One person with a voice, and whether June may keep their profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JuneVoiceProfile {
    #[serde(rename = "personID", with = "uuid_text")]
    pub person_id: Uuid,
    pub name: String,
    /// The person is the user.
    pub is_me: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<crate::commands::JuneConsentKind>,
    /// June holds this profile.
    pub in_june: bool,
}

/// The statements a consent confirms, and their version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JuneConsentStatements {
    pub version: String,
    /// For the user's own voice.
    pub own: String,
    /// For someone else's.
    pub confirmed: String,
}

/// June mode: signed out (local mode), signing in, signed in and asking
/// whether to sync, or syncing with the sync's state and the voice
/// profiles (`.plans/2026-12-13-june-full-sync.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(
    clippy::struct_excessive_bools,
    reason = "the wire format's flags, one key each, as the contract has them"
)]
pub struct JuneSettingsSnapshot {
    pub subtitle: String,
    pub signed_in: bool,
    /// Signed in and the user agreed to sync: every ready meeting goes to
    /// June. Signed in without it, nothing is sent and the card asks.
    pub syncing: bool,
    /// Meetings the sync still has to send in its pass under way.
    pub meetings_to_sync: u32,
    /// The browser is open on the sign-in page.
    pub signing_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<JuneAccount>,
    /// Signed in, but June no longer accepts the sign-in.
    pub needs_sign_in: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "iso_time_opt"
    )]
    pub last_synced_at: Option<DateTime<Utc>>,
    /// Why the last sync did not go through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_error: Option<String>,
    pub profiles: Vec<JuneVoiceProfile>,
    pub statements: JuneConsentStatements,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_details: Option<String>,
}

impl Snapshot for JuneSettingsSnapshot {
    const TOPIC: BridgeTopic = BridgeTopic::SettingsJune;
}
