//! Every fixture in `apps/macos/web/fixtures/bridge/` decodes into its Rust
//! type and re-encodes byte for byte, and `contract.ts` agrees with every
//! string enum the crate spells.

mod common;

use std::collections::BTreeSet;
use std::fs;

use common::{bridge_fixtures_dir as fixtures_dir, repository_root};
use serde::Serialize;
use serde::de::DeserializeOwned;
use similar::TextDiff;
use steno_bridge::*;

/// Raw values in declaration order, for the `contract.ts` comparisons.
fn raw<T: std::fmt::Display>(all: &[T]) -> Vec<String> {
    all.iter().map(ToString::to_string).collect()
}

type Reencode = fn(&[u8]) -> Result<Vec<u8>, String>;

/// Decodes the bytes as `T` and re-encodes them as the fixture file is
/// written, with a trailing newline.
fn reencode<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let value: T = serde_json::from_slice(bytes).map_err(|e| format!("decode: {e}"))?;
    let mut out = json::to_canonical_string(&value).map_err(|e| format!("encode: {e}"))?;
    out.push('\n');
    Ok(out.into_bytes())
}

/// File name to type.
const FIXTURES: &[(&str, Reencode)] = &[
    ("app", reencode::<AppSnapshot>),
    ("recording", reencode::<RecordingSnapshot>),
    ("recording.live", reencode::<RecordingSnapshot>),
    ("progress", reencode::<ProgressSnapshot>),
    ("meetings.list", reencode::<MeetingsListSnapshot>),
    ("meeting.detail", reencode::<MeetingDetailSnapshot>),
    (
        "meeting.detail.damagedAudio",
        reencode::<MeetingDetailSnapshot>,
    ),
    (
        "meeting.detail.keptIncomplete",
        reencode::<MeetingDetailSnapshot>,
    ),
    ("settings.general", reencode::<GeneralSettingsSnapshot>),
    ("settings.recording", reencode::<RecordingSettingsSnapshot>),
    (
        "settings.transcription",
        reencode::<TranscriptionSettingsSnapshot>,
    ),
    ("settings.summaries", reencode::<SummariesSettingsSnapshot>),
    (
        "settings.summaries.codex",
        reencode::<SummariesSettingsSnapshot>,
    ),
    (
        "settings.summaries.fileKey",
        reencode::<SummariesSettingsSnapshot>,
    ),
    ("settings.export", reencode::<ExportSettingsSnapshot>),
    ("settings.iphone", reencode::<PhoneSettingsSnapshot>),
    ("settings.iphone.pairing", reencode::<PhoneSettingsSnapshot>),
    ("onboarding", reencode::<OnboardingSnapshot>),
    ("onboarding.setup", reencode::<OnboardingSnapshot>),
    ("envelope.request", reencode::<BridgeRequest>),
    ("envelope.reply", reencode::<BridgeReply>),
    ("envelope.error", reencode::<BridgeReply>),
    ("envelope.event", reencode::<BridgeEvent>),
    ("speakers.options.reply", reencode::<SpeakerOptionsReply>),
    ("params.page.layout", reencode::<PageLayoutParams>),
    ("params.meetings.setFilter", reencode::<SetFilterParams>),
    (
        "params.meetings.setTagFilter",
        reencode::<SetTagFilterParams>,
    ),
    ("params.meetings.setQuery", reencode::<SetQueryParams>),
    ("params.meetingID", reencode::<MeetingIdParams>),
    ("params.meeting.setTab", reencode::<SetTabParams>),
    ("params.meeting.setTags", reencode::<SetTagsParams>),
    ("params.meeting.setTemplate", reencode::<SetTemplateParams>),
    ("params.bool", reencode::<SetBoolParams>),
    ("params.string", reencode::<SetStringParams>),
    ("params.meeting.saveNotes", reencode::<SaveNotesParams>),
    ("params.speakers.options", reencode::<SpeakerOptionsParams>),
    ("params.speakers.select", reencode::<SelectSpeakerParams>),
    ("params.speakers.reject", reencode::<RejectSpeakerParams>),
    ("params.speakerID", reencode::<SpeakerIdParams>),
    (
        "params.transcript.setTurnSpeaker",
        reencode::<SetTurnSpeakerParams>,
    ),
    ("params.transcript.playTurn", reencode::<PlayTurnParams>),
    ("params.recording.start", reencode::<StartRecordingParams>),
    (
        "params.settings.recording.setRetention",
        reencode::<SetRetentionParams>,
    ),
    ("params.permissionKind", reencode::<PermissionKindParams>),
    ("params.assetID", reencode::<AssetIdParams>),
    (
        "params.settings.general.setAutomaticUpdates",
        reencode::<SetAutomaticUpdatesParams>,
    ),
    (
        "params.settings.summaries.update",
        reencode::<SummariesUpdateParams>,
    ),
    (
        "params.settings.export.update",
        reencode::<ExportUpdateParams>,
    ),
    ("params.deviceID", reencode::<DeviceIdParams>),
    ("params.onboarding.setupStep", reencode::<SetupStepParams>),
    ("params.system.openURL", reencode::<OpenUrlParams>),
    ("params.window", reencode::<WindowParams>),
    (
        "params.ui.confirmDestructive",
        reencode::<ConfirmDestructiveParams>,
    ),
    ("reply.confirm", reencode::<ConfirmReply>),
    ("reply.chosenPath", reencode::<ChosenPathReply>),
    ("onboarding.import", reencode::<OnboardingSnapshot>),
    (
        "meeting.detail.keyWithheld",
        reencode::<MeetingDetailSnapshot>,
    ),
    ("settings.iphone.waiting", reencode::<PhoneSettingsSnapshot>),
    ("onboarding.handoff", reencode::<OnboardingSnapshot>),
    ("settings.june", reencode::<JuneSettingsSnapshot>),
    ("settings.june.signedIn", reencode::<JuneSettingsSnapshot>),
    (
        "settings.june.awaitingSync",
        reencode::<JuneSettingsSnapshot>,
    ),
    ("params.settings.june.signIn", reencode::<JuneSignInParams>),
    (
        "params.settings.june.setConsent",
        reencode::<JuneConsentParams>,
    ),
];

fn index() -> Vec<String> {
    let bytes = fs::read(fixtures_dir().join("index.json")).expect("index.json");
    serde_json::from_slice(&bytes).expect("index.json is a list of names")
}

fn files_on_disk() -> BTreeSet<String> {
    fs::read_dir(fixtures_dir())
        .expect("fixtures directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter_map(|name| name.strip_suffix(".json").map(str::to_owned))
        .filter(|name| name != "index")
        .collect()
}

#[test]
fn every_fixture_round_trips_byte_for_byte() {
    let mut failures = Vec::new();
    for (name, reencode) in FIXTURES {
        let path = fixtures_dir().join(format!("{name}.json"));
        let on_disk = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(
            !on_disk.windows(2).any(|w| w == b"\r\n"),
            "{name}.json has CRLF line endings; .gitattributes pins the fixtures to LF"
        );
        match reencode(&on_disk) {
            Ok(again) if again == on_disk => {}
            Ok(again) => {
                let diff = TextDiff::from_lines(
                    String::from_utf8_lossy(&on_disk).as_ref(),
                    String::from_utf8_lossy(&again).as_ref(),
                )
                .unified_diff()
                .header(&format!("{name}.json"), "re-encoded")
                .to_string();
                failures.push(format!("{name}.json does not round-trip:\n{diff}"));
            }
            Err(error) => failures.push(format!("{name}.json: {error}")),
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn every_fixture_file_has_a_rust_type_and_every_type_a_file() {
    let mapped: BTreeSet<String> = FIXTURES
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(
        mapped.len(),
        FIXTURES.len(),
        "duplicate fixture names in the mapping"
    );
    let on_disk = files_on_disk();
    let unmapped: Vec<_> = on_disk.difference(&mapped).collect();
    assert!(
        unmapped.is_empty(),
        "fixtures without a Rust type: {unmapped:?}"
    );
    let missing: Vec<_> = mapped.difference(&on_disk).collect();
    assert!(
        missing.is_empty(),
        "Rust types without a fixture file: {missing:?}"
    );
}

#[test]
fn the_mapping_follows_index_json() {
    let names: Vec<&str> = FIXTURES.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        index(),
        names,
        "index.json and the Rust mapping list different fixtures"
    );
}

#[test]
fn every_topic_has_a_snapshot_fixture() {
    let on_disk = files_on_disk();
    for topic in BridgeTopic::ALL {
        assert!(
            on_disk.contains(topic.as_str()),
            "no fixture for topic {topic}"
        );
    }
}

/// The string literals of one list in `contract.ts`, found by walking the
/// anchors in order: the last one ends in the list's `[`, the earlier ones
/// narrow the search to the right declaration.
fn contract_ts_strings(anchors: &[&str]) -> Vec<String> {
    let path = repository_root().join("apps/macos/web/src/bridge/contract.ts");
    let source = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut rest = source.as_str();
    for anchor in anchors {
        let at = rest
            .find(anchor)
            .unwrap_or_else(|| panic!("contract.ts has no `{anchor}` after {anchors:?}"));
        rest = &rest[at + anchor.len()..];
    }
    assert!(
        anchors.last().is_some_and(|last| last.ends_with('[')),
        "the last anchor opens the list: {anchors:?}"
    );
    let close = rest.find(']').expect("the list closes");
    rest[..close]
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// `export const <name> = [` or `export const <name> = z.enum([`.
fn top_level(name: &str) -> Vec<String> {
    let path = repository_root().join("apps/macos/web/src/bridge/contract.ts");
    let source = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let plain = format!("export const {name} = [");
    let zod = format!("export const {name} = z.enum([");
    if source.contains(&plain) {
        contract_ts_strings(&[&plain])
    } else {
        contract_ts_strings(&[&zod])
    }
}

#[test]
fn contract_ts_topics_methods_and_error_codes_match() {
    assert_eq!(top_level("bridgeTopics"), raw(BridgeTopic::ALL));
    assert_eq!(top_level("bridgeMethods"), raw(BridgeMethod::ALL));
    assert_eq!(
        contract_ts_strings(&["export const bridgeError = z", "code: z.enum(["]),
        raw(BridgeErrorCode::ALL)
    );
}

#[test]
fn contract_ts_shared_vocabulary_matches() {
    assert_eq!(top_level("permissionKind"), raw(PermissionKind::ALL));
    assert_eq!(top_level("permissionState"), raw(PermissionState::ALL));
    assert_eq!(top_level("settingsSection"), raw(SettingsSection::ALL));
    assert_eq!(top_level("bridgeWindow"), raw(BridgeWindow::ALL));
    assert_eq!(top_level("meetingSource"), raw(MeetingSource::ALL));
    assert_eq!(top_level("meetingState"), raw(MeetingState::ALL));
    assert_eq!(top_level("captureMode"), raw(CaptureMode::ALL));
    assert_eq!(top_level("listFilter"), raw(ListFilter::ALL));
    assert_eq!(top_level("detailTab"), raw(DetailTab::ALL));
    assert_eq!(top_level("retentionMode"), raw(RetentionMode::ALL));
    assert_eq!(top_level("platform"), raw(Platform::ALL));
    assert_eq!(top_level("voiceStrength"), raw(VoiceStrength::ALL));
    assert_eq!(
        top_level("speakerOptionReason"),
        raw(SpeakerOptionReason::ALL)
    );
}

/// `READS_CALENDAR` in `src/lib/platform.tsx` against whether
/// `PermissionKind::for_platform` lists the calendar.
#[test]
fn platform_tsx_reads_the_calendar_where_the_platform_lists_it() {
    let path = repository_root().join("apps/macos/web/src/lib/platform.tsx");
    let source = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let entries: Vec<String> = Platform::ALL
        .iter()
        .map(|platform| {
            let reads = PermissionKind::for_platform(*platform).contains(&PermissionKind::Calendar);
            format!("\t{platform}: {reads},")
        })
        .collect();
    let record = format!(
        "const READS_CALENDAR: Record<PlatformOS, boolean> = {{\n{}\n}};",
        entries.join("\n")
    );
    assert!(
        source.replace("\r\n", "\n").contains(&record),
        "platform.tsx has no\n{record}"
    );
}

/// The `z.enum` lists nested in a snapshot or params schema, against the
/// Rust enum the matching field uses; a new case on either side fails here.
#[test]
#[allow(clippy::too_many_lines)]
fn contract_ts_nested_enums_match() {
    let detail = "export const meetingDetailSnapshot = z";
    let general = "export const generalSettingsSnapshot = z";
    let summaries = "export const summariesSettingsSnapshot = z";
    let phone = "export const phoneSettingsSnapshot = z";
    let onboarding = "export const onboardingSnapshot = z";
    let cases: &[(&[&str], Vec<String>)] = &[
        (
            &["export const recordingSnapshot = z", "state: z.enum(["],
            raw(RecordingState::ALL),
        ),
        (
            &[detail, "retention: z", "kind: z.enum(["],
            raw(DetailRetentionKind::ALL),
        ),
        (
            &[detail, "speakers: z.array(", "assignment: z.enum(["],
            raw(SpeakerAssignmentKind::ALL),
        ),
        (
            &[detail, "summaryStatus: z", "kind: z.enum(["],
            raw(DetailSummaryStatusKind::ALL),
        ),
        (
            &[detail, "tasks: z.array(", "priority: z.enum(["],
            raw(TaskPriority::ALL),
        ),
        (
            &[detail, "export: z", "status: z.enum(["],
            raw(DetailExportStatus::ALL),
        ),
        (
            &["export const acknowledgement = z", "group: z.enum(["],
            raw(GeneralAcknowledgementGroup::ALL),
        ),
        (
            &[general, "loginItem: z.enum(["],
            raw(GeneralLoginItem::ALL),
        ),
        (
            &[general, "updates: z", "outcome: z.enum(["],
            raw(GeneralUpdatesOutcome::ALL),
        ),
        (
            &[
                "export const recordingSettingsSnapshot = z",
                "folderUsage: z.enum([",
            ],
            raw(RecordingFolderUsage::ALL),
        ),
        (
            &[
                "export const transcriptionSettingsSnapshot = z",
                "assets: z.array(",
                "state: z.enum([",
            ],
            raw(TranscriptionAssetState::ALL),
        ),
        (
            &[summaries, "codex: z", "signIn: z.enum(["],
            raw(SummariesCodexSignIn::ALL),
        ),
        (
            &[summaries, "keyStore: z.enum(["],
            raw(SummariesKeyStore::ALL),
        ),
        (
            &[phone, "listener: z", "state: z.enum(["],
            raw(PhoneListenerState::ALL),
        ),
        (
            &[phone, "waiting: z", "reason: z.enum(["],
            raw(PhoneWaitingReason::ALL),
        ),
        (&[onboarding, "page: z.enum(["], raw(OnboardingPage::ALL)),
        (
            &[onboarding, "setup: z.array(", "kind: z.enum(["],
            raw(OnboardingSetupStepKind::ALL),
        ),
        (
            &[onboarding, "setup: z.array(", "state: z.enum(["],
            raw(OnboardingSetupStepState::ALL),
        ),
        (
            &[onboarding, "swiftImport: z", "state: z.enum(["],
            raw(OnboardingImportState::ALL),
        ),
        (
            &[onboarding, "vaultAccess: z", "state: z.enum(["],
            raw(OnboardingVaultAccessState::ALL),
        ),
        (
            &[onboarding, "speechModels: z", "state: z.enum(["],
            raw(TranscriptionAssetState::ALL),
        ),
        (
            &["export const speakerOption = z", "kind: z.enum(["],
            raw(SpeakerOptionKind::ALL),
        ),
        (
            &["export const setupStepParams = z", "step: z.enum(["],
            raw(OnboardingSetupStepKind::ALL),
        ),
    ];
    for (anchors, cases) in cases {
        assert_eq!(&contract_ts_strings(anchors), cases, "{anchors:?}");
    }
}

#[test]
fn meeting_detail_accepts_null() {
    let detail: Option<MeetingDetailSnapshot> = serde_json::from_str("null").unwrap();
    assert!(detail.is_none());
    let event = BridgeEvent::snapshot(BridgeTopic::MeetingDetail, &detail).unwrap();
    assert_eq!(
        json::to_compact_string(&event).unwrap(),
        r#"{"payload":null,"topic":"meeting.detail"}"#
    );
}
