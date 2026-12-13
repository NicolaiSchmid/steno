//! Topics, methods and the four envelopes. Snapshots flow host to page as
//! events; commands flow page to host as method calls with a reply.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use steno_core::{MeetingStateKind, StoreError, string_enum};

string_enum! {
    /// Topics the host publishes; every publish carries a full snapshot.
    pub enum BridgeTopic {
        App = "app",
        Recording = "recording",
        Progress = "progress",
        MeetingsList = "meetings.list",
        MeetingDetail = "meeting.detail",
        SettingsGeneral = "settings.general",
        SettingsRecording = "settings.recording",
        SettingsTranscription = "settings.transcription",
        SettingsSummaries = "settings.summaries",
        SettingsExport = "settings.export",
        SettingsPhone = "settings.iphone",
        Onboarding = "onboarding",
        /// June mode (`.plans/2026-12-11-june-sync.md`): published only by a
        /// host that offers it, so a page without this snapshot shows local
        /// mode alone. The Swift host never publishes it.
        SettingsJune = "settings.june",
    }
}

string_enum! {
    /// Methods the page may call; params and replies are in `commands.rs`.
    pub enum BridgeMethod {
        PageReady = "page.ready",
        PageLayout = "page.layout",

        MeetingsSetFilter = "meetings.setFilter",
        MeetingsSetTagFilter = "meetings.setTagFilter",
        MeetingsSetQuery = "meetings.setQuery",
        MeetingsSelect = "meetings.select",
        MeetingsDelete = "meetings.delete",
        /// "Regenerate title": a new title for the meeting from its stored
        /// summary, from the list's context menu or the detail's menu. A
        /// refusal is the reply's error.
        MeetingsRegenerateTitle = "meetings.regenerateTitle",

        MeetingSetTab = "meeting.setTab",
        MeetingSetTags = "meeting.setTags",
        MeetingSetTemplate = "meeting.setTemplate",
        MeetingRerunSummary = "meeting.rerunSummary",
        MeetingReexport = "meeting.reexport",
        /// "Process again": the selected failed meeting runs from the start
        /// with its recording. Replies `ConfirmReply`: `confirmed` only when
        /// a run started, not on a declined prompt or a refusal.
        MeetingProcessAgain = "meeting.processAgain",
        MeetingSetKeepAudio = "meeting.setKeepAudio",
        MeetingDeleteRecordingNow = "meeting.deleteRecordingNow",
        MeetingSaveNotes = "meeting.saveNotes",
        MeetingRevealRecording = "meeting.revealRecording",
        MeetingRevealExport = "meeting.revealExport",

        SpeakersOptions = "speakers.options",
        SpeakersSelect = "speakers.select",
        SpeakersPlay = "speakers.play",
        SpeakersStop = "speakers.stop",
        /// No to a voice suggestion: the person is not suggested for that
        /// voice again.
        SpeakersReject = "speakers.reject",
        /// Remove name: the voice is unnamed again in this meeting.
        SpeakersClear = "speakers.clear",
        /// Not a person: the voice leaves the counts and voice memory.
        SpeakersDismiss = "speakers.dismiss",
        /// A dismissed voice back among the people to name.
        SpeakersRestore = "speakers.restore",
        /// Undo a combine, or "Separate again": the combined voice is its
        /// own voice again, with the paragraphs it still has.
        SpeakersSeparate = "speakers.separate",

        /// "This paragraph": one turn to another voice.
        TranscriptSetTurnSpeaker = "transcript.setTurnSpeaker",
        /// The turn's own audio from the meeting's recording.
        TranscriptPlayTurn = "transcript.playTurn",

        RecordingStart = "recording.start",
        RecordingStop = "recording.stop",
        RecordingToggle = "recording.toggle",
        RecordingKeepGoing = "recording.keepGoing",
        RecordingClearMessages = "recording.clearMessages",

        SetupDismissBanner = "setup.dismissBanner",

        SettingsGeneralSetLaunchAtLogin = "settings.general.setLaunchAtLogin",
        SettingsGeneralSetDetection = "settings.general.setDetectionEnabled",
        SettingsGeneralSetDefaultTemplate = "settings.general.setDefaultTemplate",
        SettingsGeneralRequestCalendar = "settings.general.requestCalendar",
        SettingsGeneralSetAutomaticUpdates = "settings.general.setAutomaticUpdates",
        SettingsGeneralOpenLoginItems = "settings.general.openLoginItems",
        /// `SetStringParams`; an empty value means the system default input.
        SettingsRecordingSetInputDevice = "settings.recording.setInputDevice",
        SettingsRecordingRefreshDevices = "settings.recording.refreshDevices",
        SettingsRecordingChooseFolder = "settings.recording.chooseFolder",
        SettingsRecordingRevealFolder = "settings.recording.revealFolder",
        SettingsRecordingSetRetention = "settings.recording.setRetention",
        SettingsRecordingRequestPermission = "settings.recording.requestPermission",
        SettingsTranscriptionSetEngine = "settings.transcription.setEngine",
        SettingsTranscriptionDownload = "settings.transcription.download",
        SettingsTranscriptionRemove = "settings.transcription.remove",
        SettingsSummariesSelectPreset = "settings.summaries.selectPreset",
        SettingsSummariesUpdate = "settings.summaries.update",
        SettingsSummariesSave = "settings.summaries.save",
        SettingsSummariesTest = "settings.summaries.test",
        SettingsSummariesConfirmCodex = "settings.summaries.confirmCodex",
        SettingsSummariesRefreshCodexStatus = "settings.summaries.refreshCodexStatus",
        SettingsSummariesRefreshCodexModels = "settings.summaries.refreshCodexModels",
        /// `SetStringParams`: the model slug.
        SettingsSummariesSelectCodexModel = "settings.summaries.selectCodexModel",
        SettingsSummariesStopUsingCodex = "settings.summaries.stopUsingCodex",
        SettingsExportSetEnabled = "settings.export.setEnabled",
        SettingsExportChooseVault = "settings.export.chooseVault",
        SettingsExportUpdate = "settings.export.update",
        SettingsExportSave = "settings.export.save",
        SettingsPhoneBeginPairing = "settings.iphone.beginPairing",
        SettingsPhoneCancelPairing = "settings.iphone.cancelPairing",
        SettingsPhoneRevoke = "settings.iphone.revoke",
        /// Try again while phone handover waits: reads this computer's
        /// pairing again, and on the Mac asks for the previous version's.
        SettingsPhoneTryAgain = "settings.iphone.tryAgain",
        /// Pair again while phone handover waits: removes the paired phones
        /// and makes a new pairing. Replies `ConfirmReply`.
        SettingsPhonePairAgain = "settings.iphone.pairAgain",
        /// "Sign in with June": opens June's sign-in page (every way in:
        /// Google, Microsoft, email, single sign-on) in the browser and
        /// waits for it.
        SettingsJuneSignIn = "settings.june.signIn",
        SettingsJuneCancelSignIn = "settings.june.cancelSignIn",
        /// Stops the sync and returns to local mode; every meeting stays on
        /// this computer. Replies `ConfirmReply`.
        SettingsJuneSignOut = "settings.june.signOut",
        /// "Sync with June now" after signing in: every ready meeting goes
        /// to June from now on.
        SettingsJuneStartSync = "settings.june.startSync",
        /// Stops syncing and stays signed in; the meetings in June stay
        /// there. Replies `ConfirmReply`.
        SettingsJuneStopSync = "settings.june.stopSync",
        /// Records or withdraws the consent for one voice profile.
        /// `JuneConsentParams`.
        SettingsJuneSetConsent = "settings.june.setConsent",

        OnboardingRequest = "onboarding.request",
        OnboardingSkip = "onboarding.skip",
        /// Reads every permission's state again ("Check again" after System Settings).
        OnboardingRefresh = "onboarding.refresh",
        OnboardingAdvance = "onboarding.advance",
        OnboardingBack = "onboarding.back",
        /// The onboarding window's own Summaries save (the row collapses once saved).
        OnboardingSaveSummaries = "onboarding.saveSummaries",
        OnboardingConfirmSummariesWithCodex = "onboarding.confirmSummariesWithCodex",
        /// The folder panel; a chosen folder is saved as the vault at once.
        /// Replies `ChosenPathReply`.
        OnboardingChooseVault = "onboarding.chooseVault",
        /// Saves the vault row as it stands (a retry after a refused folder).
        OnboardingSaveVault = "onboarding.saveVault",
        OnboardingSkipSetup = "onboarding.skipSetup",
        OnboardingFinish = "onboarding.finish",
        /// The import step (Mac, after an update from the Swift app): reads
        /// the old app's API key and handover identity; also its Try again.
        OnboardingImport = "onboarding.import",
        /// The import step's Not now: no prompt comes up, phone handover
        /// waits, and the step returns at the next launch.
        OnboardingSkipImport = "onboarding.skipImport",
        /// The vault row's Open System Settings when the write was refused
        /// (Mac only).
        OnboardingOpenFilesAndFolders = "onboarding.openFilesAndFolders",

        UpdatesCheck = "updates.check",
        SystemOpenUrl = "system.openURL",
        SystemOpenSystemSettings = "system.openSystemSettings",
        WindowOpen = "window.open",
        WindowClose = "window.close",
        UiConfirmDestructive = "ui.confirmDestructive",
    }
}

/// One call from the page. `id` is echoed in the reply so the page can match
/// promises; `params` is the method's params type, or absent / `null`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeRequest {
    pub id: String,
    pub method: BridgeMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl BridgeRequest {
    pub fn new(id: impl Into<String>, method: BridgeMethod, params: Option<Value>) -> Self {
        Self {
            id: id.into(),
            method,
            params,
        }
    }
}

/// The host's answer. At most one of `result` and `error` is set; neither for
/// a method without a reply value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeReply {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<BridgeError>,
}

impl BridgeReply {
    /// A reply without a value.
    pub fn empty(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            result: None,
            error: None,
        }
    }

    pub fn result(id: impl Into<String>, result: Value) -> Self {
        Self {
            id: id.into(),
            result: Some(result),
            error: None,
        }
    }

    pub fn error(id: impl Into<String>, error: BridgeError) -> Self {
        Self {
            id: id.into(),
            result: None,
            error: Some(error),
        }
    }
}

string_enum! {
    pub enum BridgeErrorCode {
        UnknownMethod = "unknownMethod",
        InvalidParams = "invalidParams",
        NotFound = "notFound",
        Failed = "failed",
        Cancelled = "cancelled",
        /// A `speakers.select` without `combine` that would join another
        /// voice of the meeting; the message names that voice.
        WouldCombine = "wouldCombine",
        /// The page acted on a transcript or a voice that changed since its
        /// snapshot (a move, a combine, Process again); the message says
        /// what to refresh.
        Stale = "stale",
    }
}

/// A contract or host error the page receives in the reply envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct BridgeError {
    pub code: BridgeErrorCode,
    pub message: String,
}

impl BridgeError {
    pub fn new(code: BridgeErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn unknown_method(message: impl Into<String>) -> Self {
        Self::new(BridgeErrorCode::UnknownMethod, message)
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(BridgeErrorCode::InvalidParams, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(BridgeErrorCode::NotFound, message)
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(BridgeErrorCode::Failed, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(BridgeErrorCode::Cancelled, message)
    }

    pub fn would_combine(message: impl Into<String>) -> Self {
        Self::new(BridgeErrorCode::WouldCombine, message)
    }

    pub fn stale(message: impl Into<String>) -> Self {
        Self::new(BridgeErrorCode::Stale, message)
    }

    /// The error for a method a host does not route; the `BridgeHost`
    /// defaults return it.
    pub fn not_answered(method: BridgeMethod) -> Self {
        Self::unknown_method(format!("The host does not answer {method}."))
    }
}

/// The store's errors on the contract's codes, so a host returns them with
/// `?`. Not-found and still-busy get fixed user-facing messages; a lock past
/// the busy timeout ([`StoreError::is_busy`]) is a retryable `failed`;
/// everything else is `failed` with the store's own description.
impl From<StoreError> for BridgeError {
    fn from(error: StoreError) -> Self {
        if error.is_busy() {
            return Self::failed("The database is busy. Try again in a moment.");
        }
        match error {
            StoreError::MeetingNotFound(_) => Self::not_found("No meeting with that id is listed."),
            StoreError::MeetingBusy(_, MeetingStateKind::Recording) => {
                Self::failed("This meeting is still recording.")
            }
            StoreError::MeetingBusy(_, _) => Self::failed("This meeting is still being processed."),
            other => Self::failed(other.to_string()),
        }
    }
}

/// One publish from the host. The page dispatches on `topic` and decodes
/// `payload` as that topic's snapshot type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeEvent {
    pub topic: BridgeTopic,
    pub payload: Value,
}

impl BridgeEvent {
    pub fn new(topic: BridgeTopic, payload: Value) -> Self {
        Self { topic, payload }
    }

    /// A snapshot as an event.
    pub fn snapshot<T: Serialize + ?Sized>(
        topic: BridgeTopic,
        snapshot: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            topic,
            payload: serde_json::to_value(snapshot)?,
        })
    }
}

// Shared vocabulary.

string_enum! {
    pub enum PermissionKind {
        Microphone = "microphone",
        SystemAudio = "systemAudio",
        Calendar = "calendar",
        LocalNetwork = "localNetwork",
    }
}

impl PermissionKind {
    /// The permissions `platform` has, in onboarding's order: all four on
    /// the Mac, the microphone and the firewall on Windows, the microphone
    /// on Linux. The web UI's `READS_CALENDAR` must agree (`tests/fixtures.rs`).
    #[must_use]
    pub const fn for_platform(platform: Platform) -> &'static [PermissionKind] {
        match platform {
            Platform::Macos => PermissionKind::ALL,
            Platform::Windows => &[PermissionKind::Microphone, PermissionKind::LocalNetwork],
            Platform::Linux => &[PermissionKind::Microphone],
        }
    }
}

string_enum! {
    pub enum PermissionState {
        Unknown = "unknown",
        Granted = "granted",
        Denied = "denied",
    }
}

string_enum! {
    pub enum SettingsSection {
        General = "general",
        Recording = "recording",
        Transcription = "transcription",
        Summaries = "summaries",
        Export = "export",
        Phone = "iphone",
    }
}

string_enum! {
    pub enum BridgeWindow {
        Main = "main",
        Settings = "settings",
        Onboarding = "onboarding",
    }
}

string_enum! {
    pub enum MeetingSource {
        Call = "call",
        InPerson = "inPerson",
        Phone = "phone",
    }
}

string_enum! {
    pub enum MeetingState {
        Recording = "recording",
        Queued = "queued",
        Processing = "processing",
        Ready = "ready",
        Failed = "failed",
    }
}

string_enum! {
    pub enum CaptureMode {
        Call = "call",
        InPerson = "inPerson",
    }
}

/// `steno_core`'s type, re-exported: the Tauri shell sets its raw value as
/// `window.__STENO_PLATFORM__`; a page with nothing set is the Swift app's.
pub use steno_core::Platform;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::json;

    #[test]
    fn methods_and_topics_use_dotted_lower_camel_names() {
        fn dotted_lower_camel(raw: &str) -> bool {
            raw.split('.').all(|part| {
                let mut chars = part.chars();
                chars.next().is_some_and(|c| c.is_ascii_lowercase())
                    && chars.all(|c| c.is_ascii_alphanumeric())
            })
        }
        for method in BridgeMethod::ALL {
            assert!(dotted_lower_camel(method.as_str()), "{method}");
        }
        for topic in BridgeTopic::ALL {
            assert!(dotted_lower_camel(topic.as_str()), "{topic}");
        }
    }

    #[test]
    fn raw_values_round_trip_through_from_str_and_serde() {
        for method in BridgeMethod::ALL {
            assert_eq!(method.as_str().parse::<BridgeMethod>().unwrap(), *method);
            let encoded = serde_json::to_value(method).unwrap();
            assert_eq!(encoded, Value::String(method.as_str().to_owned()));
            assert_eq!(
                serde_json::from_value::<BridgeMethod>(encoded).unwrap(),
                *method
            );
        }
        for topic in BridgeTopic::ALL {
            assert_eq!(topic.as_str().parse::<BridgeTopic>().unwrap(), *topic);
        }
        let error = "meetings.explode".parse::<BridgeMethod>().unwrap_err();
        assert_eq!(
            error.to_string(),
            "unknown BridgeMethod case \"meetings.explode\""
        );
    }

    #[test]
    fn error_codes_are_the_contract_strings() {
        let codes: Vec<&str> = BridgeErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(
            codes,
            [
                "unknownMethod",
                "invalidParams",
                "notFound",
                "failed",
                "cancelled",
                "wouldCombine",
                "stale"
            ]
        );
        let error = BridgeError::not_answered(BridgeMethod::MeetingSetTab);
        assert_eq!(error.code, BridgeErrorCode::UnknownMethod);
        assert_eq!(error.message, "The host does not answer meeting.setTab.");
        assert_eq!(
            error.to_string(),
            "unknownMethod: The host does not answer meeting.setTab."
        );
    }

    #[test]
    fn request_without_params_omits_the_key_and_accepts_null() {
        let request = BridgeRequest::new("req-1", BridgeMethod::RecordingStop, None);
        assert_eq!(
            json::to_compact_string(&request).unwrap(),
            r#"{"id":"req-1","method":"recording.stop"}"#
        );
        let with_null: BridgeRequest =
            serde_json::from_str(r#"{"id":"req-1","method":"recording.stop","params":null}"#)
                .unwrap();
        assert_eq!(with_null, request);
    }

    #[test]
    fn reply_sets_at_most_one_side() {
        assert_eq!(
            json::to_compact_string(&BridgeReply::empty("r")).unwrap(),
            r#"{"id":"r"}"#
        );
        assert_eq!(
            json::to_compact_string(&BridgeReply::result("r", json!({"confirmed": true}))).unwrap(),
            r#"{"id":"r","result":{"confirmed":true}}"#
        );
        assert_eq!(
            json::to_compact_string(&BridgeReply::error(
                "r",
                BridgeError::not_found("No meeting.")
            ))
            .unwrap(),
            r#"{"error":{"code":"notFound","message":"No meeting."},"id":"r"}"#
        );
        let decoded: BridgeReply =
            serde_json::from_str(r#"{"id":"r","error":{"code":"cancelled","message":"m"}}"#)
                .unwrap();
        assert_eq!(decoded.error.unwrap().code, BridgeErrorCode::Cancelled);
    }

    /// Each arm of the `From<StoreError>` mapping, with its literal message.
    #[test]
    fn store_errors_land_on_the_contract_codes() {
        let busy = StoreError::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        ));
        assert_eq!(
            BridgeError::from(busy),
            BridgeError::failed("The database is busy. Try again in a moment.")
        );

        let id = uuid::Uuid::parse_str("516eade8-40e5-4434-8aaf-9214a21a604e").unwrap();
        assert_eq!(
            BridgeError::from(StoreError::MeetingNotFound(id)),
            BridgeError::not_found("No meeting with that id is listed.")
        );
        assert_eq!(
            BridgeError::from(StoreError::MeetingBusy(id, MeetingStateKind::Recording)),
            BridgeError::failed("This meeting is still recording.")
        );
        assert_eq!(
            BridgeError::from(StoreError::MeetingBusy(id, MeetingStateKind::Processing)),
            BridgeError::failed("This meeting is still being processed.")
        );
        assert_eq!(
            BridgeError::from(StoreError::PendingMigration("v99".into())),
            BridgeError::failed("the database lacks migration v99, which this version would apply")
        );
    }

    #[test]
    fn event_wraps_a_snapshot_payload() {
        let event = BridgeEvent::snapshot(BridgeTopic::App, &json!({"version": "1"})).unwrap();
        assert_eq!(
            json::to_compact_string(&event).unwrap(),
            r#"{"payload":{"version":"1"},"topic":"app"}"#
        );
    }

    #[test]
    fn each_platform_lists_its_permissions_in_onboarding_order() {
        for platform in Platform::ALL {
            let kinds = PermissionKind::for_platform(*platform);
            assert_eq!(
                kinds.first(),
                Some(&PermissionKind::Microphone),
                "{platform}"
            );
            assert!(kinds.is_sorted(), "{platform}: {kinds:?}");
        }
        assert_eq!(
            PermissionKind::for_platform(Platform::Macos),
            PermissionKind::ALL
        );
    }
}
