//! The controller's decisions as a table over a fake recorder and panel,
//! then the real `MeetingDetector` over a fake process list and a
//! `ManualClock`, and the prompt's Record into the capture recorder.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use steno_audio::testing::{FakeProcessAudioActivity, ManualClock};
use steno_audio::{MeetingDetector, MeetingEvent, ProcessAudioActivity};
use steno_bridge::{CaptureMode, RecordingState};
use steno_core::{MeetingSource, Store};

use super::*;
use crate::auto_stop::MicrophoneActivity;
use crate::testing::{
    HANG_GUARD, PATIENCE, SyntheticRecorder, eventually_within, on_own_thread, synthetic_recorder,
    temp_store,
};

#[derive(Default)]
struct FakeRecorder {
    busy: AtomicBool,
    starts: Mutex<Vec<Option<String>>>,
    activity: Mutex<Vec<MicrophoneActivity>>,
}

impl CallRecorder for FakeRecorder {
    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    fn start_call(&self, call_app: Option<&str>) {
        self.starts
            .lock()
            .unwrap()
            .push(call_app.map(str::to_owned));
    }

    fn microphone_activity(&self, activity: MicrophoneActivity) {
        self.activity.lock().unwrap().push(activity);
    }
}

impl FakeRecorder {
    fn starts(&self) -> Vec<Option<String>> {
        self.starts.lock().unwrap().clone()
    }

    fn activity(&self) -> Vec<MicrophoneActivity> {
        self.activity.lock().unwrap().clone()
    }
}

/// Every call the panel got, in order.
#[derive(Default)]
struct FakePanel {
    shown: Mutex<Vec<Option<DetectionPrompt>>>,
}

impl PromptPanel for FakePanel {
    fn show(&self, prompt: Option<&DetectionPrompt>) {
        self.shown.lock().unwrap().push(prompt.cloned());
    }
}

impl FakePanel {
    fn shown(&self) -> Vec<Option<DetectionPrompt>> {
        self.shown.lock().unwrap().clone()
    }

    /// What the panel shows now.
    fn current(&self) -> Option<DetectionPrompt> {
        self.shown.lock().unwrap().last().cloned().flatten()
    }

    /// Waits up to [`PATIENCE`] for `done` to hold over what it was shown.
    fn wait_until(&self, what: &str, done: impl Fn(&[Option<DetectionPrompt>]) -> bool) {
        let deadline = std::time::Instant::now() + PATIENCE;
        while !done(&self.shown()) {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    store: Arc<Store>,
    activity: FakeProcessAudioActivity,
    clock: Arc<ManualClock>,
    recorder: Arc<FakeRecorder>,
    panel: Arc<FakePanel>,
    controller: Arc<DetectionController>,
}

/// The app names the tests read: the bundle id itself, `?` without one.
fn test_names() -> AppNames {
    Arc::new(|bundle_id| bundle_id.unwrap_or("?").to_owned())
}

/// A controller over `recorder` and the setting in `store`, its detector
/// reading `activity`, with a fake panel and its own `ManualClock`.
fn controller_over(
    recorder: Arc<dyn CallRecorder>,
    store: Arc<Store>,
    activity: Arc<dyn steno_audio::ProcessAudioActivitySource>,
) -> (Arc<DetectionController>, Arc<FakePanel>, Arc<ManualClock>) {
    let clock = Arc::new(ManualClock::new());
    let panel = Arc::new(FakePanel::default());
    let controller = DetectionController::new(DetectionParts {
        detector: MeetingDetector::new(
            activity,
            clock.clone(),
            Some(std::collections::BTreeSet::new()),
            MeetingDetector::DEFAULT_DEBOUNCE,
            MeetingDetector::DEFAULT_POLL_INTERVAL,
        ),
        recorder,
        panel: panel.clone(),
        store,
        clock: clock.clone(),
        app_names: test_names(),
    });
    (controller, panel, clock)
}

fn harness_over(recorder: Arc<dyn CallRecorder>, fake: Arc<FakeRecorder>) -> Harness {
    let (dir, store) = temp_store();
    let activity = FakeProcessAudioActivity::new(Vec::new());
    let (controller, panel, clock) =
        controller_over(recorder, store.clone(), Arc::new(activity.clone()));
    Harness {
        _dir: dir,
        store,
        activity,
        clock,
        recorder: fake,
        panel,
        controller,
    }
}

fn harness() -> Harness {
    let recorder = Arc::new(FakeRecorder::default());
    harness_over(recorder.clone(), recorder)
}

/// A harness over `capture`'s recorder, whose changes reach the controller
/// as `App::launch` routes them. Declared after `capture`, so it stops
/// first.
fn harness_over_capture(capture: &SyntheticRecorder) -> Harness {
    let harness = harness_over(capture.recorder.clone(), Arc::new(FakeRecorder::default()));
    let hooked = Arc::downgrade(&harness.controller);
    capture.recorder.on_change(Arc::new(move || {
        if let Some(controller) = hooked.upgrade() {
            controller.recorder_changed();
        }
    }));
    harness
}

fn opened(bundle_id: Option<&str>) -> MeetingEvent {
    MeetingEvent::MicrophoneOpened {
        bundle_id: bundle_id.map(str::to_owned),
        pid: 42,
    }
}

/// The prompt for `app_name`, the controller's `number`th.
fn prompt(app_name: &str, number: u64) -> DetectionPrompt {
    DetectionPrompt {
        app_name: app_name.to_owned(),
        seconds: PROMPT_SECONDS,
        number,
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.controller.stop();
    }
}

/// An opened microphone prompts only when detection is on, nothing records
/// and no prompt is up; while recording it goes to the recorder instead.
#[test]
fn an_opened_microphone_prompts_only_when_on_idle_and_no_prompt_is_up() {
    // What, detection on, recording, a prompt up; prompts, forwards.
    let rows = [
        ("on, idle: the prompt", true, false, false, true, false),
        ("off: no prompt", false, false, false, false, false),
        (
            "recording: the recorder hears of it, no prompt",
            true,
            true,
            false,
            false,
            true,
        ),
        (
            "recording with detection off: the recorder still hears of it",
            false,
            true,
            false,
            false,
            true,
        ),
        (
            "a prompt up: one prompt at a time",
            true,
            false,
            true,
            false,
            false,
        ),
    ];
    for (what, enabled, busy, prompt_up, prompts, forwards) in rows {
        let harness = harness();
        harness.controller.set_enabled(enabled || prompt_up);
        if prompt_up {
            harness.controller.handle(opened(Some("us.zoom.xos")));
        }
        harness.controller.set_enabled(enabled);
        harness.recorder.busy.store(busy, Ordering::SeqCst);
        let before = harness.panel.shown().len();
        harness.controller.handle(opened(Some("com.example.meet")));
        let raised = harness.panel.shown()[before..]
            .iter()
            .flatten()
            .any(|prompt| prompt.app_name == "com.example.meet");
        assert_eq!(raised, prompts, "{what}: prompted");
        assert_eq!(
            !harness.recorder.activity().is_empty(),
            forwards,
            "{what}: forwarded"
        );
        if prompt_up {
            assert_eq!(
                harness.panel.current(),
                Some(prompt("us.zoom.xos", 1)),
                "{what}: the first prompt stays"
            );
        }
    }
}

/// Every way a prompt goes takes it down once, and the next opened
/// microphone prompts again.
#[test]
fn every_way_a_prompt_goes_takes_it_down_and_frees_the_slot() {
    #[derive(Debug, Clone, Copy)]
    enum Close {
        Released,
        RecordingStarted,
        TurnedOff,
        Dismissed,
        Record,
    }
    for close in [
        Close::Released,
        Close::RecordingStarted,
        Close::TurnedOff,
        Close::Dismissed,
        Close::Record,
    ] {
        let harness = harness();
        harness.controller.set_enabled(true);
        harness.controller.handle(opened(Some("us.zoom.xos")));
        assert!(harness.controller.has_prompt(), "{close:?}: raised");
        assert!(
            harness.clock.wait_for_sleepers(2),
            "{close:?}: the poll and the prompt's countdown sleep"
        );
        match close {
            Close::Released => harness.controller.handle(MeetingEvent::MicrophoneReleased),
            Close::RecordingStarted => {
                harness.recorder.busy.store(true, Ordering::SeqCst);
                harness.controller.recorder_changed();
            }
            Close::TurnedOff => harness.controller.set_enabled(false),
            Close::Dismissed => harness.controller.dismissed(Some(1)),
            Close::Record => harness.controller.record(Some(1)),
        }
        assert!(!harness.controller.has_prompt(), "{close:?}: closed");
        // The panel took itself down for its own X and Record.
        let by_panel = matches!(close, Close::Dismissed | Close::Record);
        let expected = if by_panel {
            vec![Some(prompt("us.zoom.xos", 1))]
        } else {
            vec![Some(prompt("us.zoom.xos", 1)), None]
        };
        assert_eq!(harness.panel.shown(), expected, "{close:?}: the panel");
        let sleepers = usize::from(!matches!(close, Close::TurnedOff));
        assert!(
            harness.clock.wait_for_sleepers(sleepers),
            "{close:?}: the countdown is withdrawn"
        );
        harness.clock.advance(Duration::from_secs(PROMPT_SECONDS));
        assert_eq!(
            harness.panel.shown().len(),
            expected.len(),
            "{close:?}: no timeout after it closed"
        );
        let starts = harness.recorder.starts();
        assert_eq!(
            starts,
            if matches!(close, Close::Record) {
                vec![Some("us.zoom.xos".to_owned())]
            } else {
                vec![]
            },
            "{close:?}: only Record starts a recording"
        );
        harness.recorder.busy.store(false, Ordering::SeqCst);
        harness.controller.set_enabled(true);
        harness.controller.handle(opened(Some("us.zoom.xos")));
        assert!(
            harness.controller.has_prompt(),
            "{close:?}: the slot is free"
        );
    }
}

/// An X or a Record aimed at a prompt that closed answers nothing, and the
/// prompt up stays.
#[test]
fn a_stale_x_or_record_answers_nothing() {
    let harness = harness();
    harness.controller.set_enabled(true);
    harness.controller.handle(opened(Some("us.zoom.xos")));
    harness.controller.handle(MeetingEvent::MicrophoneReleased);
    harness.controller.handle(opened(Some("com.example.meet")));
    assert_eq!(harness.panel.current(), Some(prompt("com.example.meet", 2)));
    harness.controller.dismissed(Some(1));
    harness.controller.record(Some(1));
    assert!(harness.controller.has_prompt(), "the second prompt stays");
    assert_eq!(harness.recorder.starts(), Vec::<Option<String>>::new());
    assert_eq!(
        harness.panel.current(),
        Some(prompt("com.example.meet", 2)),
        "and so does its panel"
    );
    harness.controller.record(Some(2));
    assert_eq!(
        harness.recorder.starts(),
        [Some("com.example.meet".to_owned())],
        "its own Record records its app"
    );
}

#[test]
fn the_prompt_times_out_after_its_sixty_seconds() {
    let harness = harness();
    harness.controller.set_enabled(true);
    harness.controller.handle(opened(Some("us.zoom.xos")));
    // The detector's poll and the prompt's countdown.
    assert!(harness.clock.wait_for_sleepers(2));
    harness.clock.advance(Duration::from_millis(59_500));
    assert!(harness.controller.has_prompt(), "up for the full minute");
    assert!(harness.clock.wait_for_sleepers(2));
    harness.clock.advance(Duration::from_millis(500));
    harness
        .panel
        .wait_until("the prompt timed out", |shown| shown.last() == Some(&None));
    assert!(!harness.controller.has_prompt());
    harness.controller.record(Some(1));
    assert_eq!(
        harness.recorder.starts(),
        Vec::<Option<String>>::new(),
        "a Record after the timeout starts nothing"
    );
}

/// Both events reach the recorder while it records, nothing while idle,
/// and the prompt's Record names its app.
#[test]
fn events_while_recording_reach_the_recorder_with_the_name_resolved() {
    let harness = harness();
    harness.controller.set_enabled(true);
    harness.controller.handle(opened(Some("us.zoom.xos")));
    assert!(harness.controller.has_prompt());
    assert_eq!(harness.recorder.activity(), []);
    harness.controller.record(Some(1));
    assert_eq!(harness.recorder.starts(), [Some("us.zoom.xos".to_owned())]);

    harness.recorder.busy.store(true, Ordering::SeqCst);
    harness.controller.handle(opened(Some("us.zoom.xos")));
    assert!(
        !harness.controller.has_prompt(),
        "no prompt while recording"
    );
    harness.controller.handle(MeetingEvent::MicrophoneReleased);
    harness.controller.handle(opened(None));
    assert_eq!(
        harness.recorder.activity(),
        [
            MicrophoneActivity::Opened {
                app_name: Some("us.zoom.xos".to_owned())
            },
            MicrophoneActivity::Released,
            MicrophoneActivity::Opened { app_name: None },
        ]
    );

    harness.recorder.busy.store(false, Ordering::SeqCst);
    harness.controller.handle(MeetingEvent::MicrophoneReleased);
    assert_eq!(harness.recorder.activity().len(), 3, "nothing while idle");
    harness.controller.handle(opened(None));
    assert_eq!(harness.panel.current(), Some(prompt("?", 2)));
    harness.controller.record(Some(2));
    assert_eq!(
        harness.recorder.starts()[1],
        None,
        "a prompt that could not name the app attributes nothing"
    );
}

/// Settings changes reach the detector, and a detector that cannot start
/// yet is started by the next read of the setting.
#[test]
fn the_setting_starts_and_stops_the_detector_and_a_failed_start_is_retried() {
    let harness = harness();
    harness.controller.follow_settings();
    assert!(harness.controller.is_enabled(), "the default setting is on");
    assert!(harness.controller.is_detecting());
    harness.controller.handle(opened(Some("us.zoom.xos")));
    assert!(harness.controller.has_prompt());

    let mut settings = harness.store.settings().unwrap();
    settings.meeting_detection_enabled = false;
    harness.store.save_settings(&settings).unwrap();
    harness.controller.follow_settings();
    assert!(!harness.controller.is_enabled());
    assert!(!harness.controller.is_detecting(), "the detector stops");
    assert!(
        !harness.controller.has_prompt(),
        "turning it off takes the prompt down"
    );
    harness.controller.handle(opened(Some("us.zoom.xos")));
    assert!(!harness.controller.has_prompt());

    harness.activity.set_failure(Some("PipeWire is not up"));
    settings.meeting_detection_enabled = true;
    harness.store.save_settings(&settings).unwrap();
    harness.controller.follow_settings();
    assert!(harness.controller.is_enabled());
    assert!(!harness.controller.is_detecting(), "the start failed");
    harness.activity.set_failure(None);
    harness.controller.follow_settings();
    assert!(harness.controller.is_detecting(), "and is tried again");

    harness.controller.stop();
    assert!(!harness.controller.is_detecting(), "stop ends the detector");
    // A read of the setting that was under way when the app quit.
    harness.controller.follow_settings();
    assert!(
        !harness.controller.is_detecting(),
        "and nothing starts it again"
    );
    assert!(!harness.controller.is_enabled());
}

const ZOOM: i32 = 4242;

fn zoom() -> ProcessAudioActivity {
    ProcessAudioActivity::new(ZOOM, Some("us.zoom.xos"), true)
}

/// Moves the clock by `seconds` once `sleepers` sleep on it.
#[track_caller]
fn advance(harness: &Harness, sleepers: usize, seconds: f64) {
    assert!(
        harness.clock.wait_for_sleepers(sleepers),
        "{sleepers} sleepers, found {}",
        harness.clock.pending_sleepers()
    );
    harness.clock.advance(Duration::from_secs_f64(seconds));
}

/// The prompt's Record on a thread of its own, as the panel calls it.
fn record(harness: &Harness, number: Option<u64>) {
    let controller = harness.controller.clone();
    on_own_thread(HANG_GUARD, "Record returned", move || {
        controller.record(number);
    });
}

/// Through the real detector: the prompt comes as soon as the microphone
/// opens and goes with the release's 2 s debounce; a flap back inside it
/// keeps the prompt up.
#[test]
fn the_detector_s_events_reach_the_controller_as_the_microphone_opens() {
    let harness = harness();
    harness.controller.set_enabled(true);
    advance(&harness, 1, 0.5);
    // t = 0.5: Zoom opens the microphone and the prompt comes at once.
    harness.activity.set(vec![zoom()]);
    harness
        .panel
        .wait_until("the prompt as the microphone opens", |shown| {
            shown == [Some(prompt("us.zoom.xos", 1))]
        });

    // The poll and the countdown; Zoom lets go, flaps back and lets go
    // again: the release's debounce ends 2 s after the last.
    assert!(harness.clock.wait_for_sleepers(2));
    harness.activity.set(Vec::new());
    assert!(harness.clock.wait_for_sleepers(3), "the release debounce");
    harness.activity.set(vec![zoom()]);
    assert!(harness.clock.wait_for_sleepers(2), "a flap back cancels it");
    harness.activity.set(Vec::new());
    advance(&harness, 3, 1.5);
    assert!(
        harness.controller.has_prompt(),
        "up until the release's debounce"
    );
    advance(&harness, 3, 0.5);
    harness
        .panel
        .wait_until("the release took the prompt down", |shown| {
            shown == [Some(prompt("us.zoom.xos", 1)), None]
        });
}

/// A microphone already held when the detector starts (after a relaunch
/// during a call) prompts after the debounce.
#[test]
fn a_call_already_under_way_at_launch_prompts() {
    let harness = harness();
    harness.activity.set(vec![zoom()]);
    harness.controller.follow_settings();
    advance(&harness, 2, 2.0);
    harness
        .panel
        .wait_until("the call under way prompts", |shown| {
            shown == [Some(prompt("us.zoom.xos", 1))]
        });
}

/// The prompt's Record starts a call recording for Zoom; a Stop while Zoom
/// still holds the microphone prompts not at once but a minute later (the
/// next call in an app that never let go of it), a dismissal of that sticks,
/// and a microphone released and opened again prompts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_the_call_app_holds_the_microphone_prompts_again_a_minute_later() {
    let capture = synthetic_recorder();
    let harness = harness_over_capture(&capture);
    harness.controller.set_enabled(true);
    advance(&harness, 1, 0.5);
    harness.activity.set(vec![zoom()]);
    advance(&harness, 2, 2.0);
    harness
        .panel
        .wait_until("Zoom prompts", |shown| !shown.is_empty());

    record(&harness, Some(1));
    let status = capture.recorder.status();
    assert_eq!(status.state, RecordingState::Recording);
    assert_eq!(status.mode, Some(CaptureMode::Call));
    assert_eq!(status.call_app.as_deref(), Some("us.zoom.xos"));
    let meeting = capture.store.meetings(10, 0).unwrap().remove(0);
    assert_eq!(meeting.source, MeetingSource::MacCall, "a call's source");

    // A second Record, a stale click, starts nothing more.
    record(&harness, Some(1));
    assert!(
        harness.clock.wait_for_sleepers(1),
        "the prompt's countdown ended"
    );
    capture.stop();
    assert_eq!(
        capture.store.meetings(10, 0).unwrap().len(),
        1,
        "one recording"
    );

    // Five polls and more than a debounce with Zoom still on the line: the
    // poll and the countdown to the prompt again.
    for _ in 0..5 {
        advance(&harness, 2, 1.0);
    }
    assert_eq!(
        harness.panel.shown().len(),
        1,
        "no second prompt right after the stop"
    );
    advance(&harness, 2, 54.5);
    assert!(
        harness.controller.state().reprompt.is_some(),
        "not before the minute"
    );
    advance(&harness, 2, 0.5);
    harness
        .panel
        .wait_until("the next call in Zoom prompts", |shown| {
            shown.last() == Some(&Some(prompt("us.zoom.xos", 2)))
        });
    harness.controller.dismissed(Some(2));
    for _ in 0..5 {
        advance(&harness, 1, 30.0);
    }
    assert_eq!(
        harness.panel.shown().len(),
        2,
        "a dismissed prompt stays down while Zoom holds the microphone"
    );

    harness.activity.set(Vec::new());
    advance(&harness, 2, 2.0);
    // The release reported, else the next open falls inside its debounce.
    let deadline = std::time::Instant::now() + PATIENCE;
    while harness.controller.detector.holder().is_some() {
        assert!(std::time::Instant::now() < deadline, "the release");
        std::thread::sleep(Duration::from_millis(1));
    }
    harness.activity.set(vec![zoom()]);
    advance(&harness, 2, 2.0);
    harness
        .panel
        .wait_until("a microphone opened anew prompts again", |shown| {
            shown.len() == 3
        });
}

/// A call app that lets go of the microphone within the minute after the
/// stop prompts nothing more until it opens it again, and then once; a
/// recording that ends with the microphone free arms nothing.
#[test]
fn a_release_after_the_stop_cancels_the_prompt_again() {
    let harness = harness();
    harness.controller.set_enabled(true);
    advance(&harness, 1, 0.5);
    // A recording from the main window, Zoom joining it.
    harness.recorder.busy.store(true, Ordering::SeqCst);
    harness.controller.recorder_changed();
    harness.activity.set(vec![zoom()]);
    let deadline = std::time::Instant::now() + PATIENCE;
    while harness.recorder.activity().is_empty() {
        assert!(std::time::Instant::now() < deadline, "Zoom's opening");
        std::thread::sleep(Duration::from_millis(1));
    }
    harness.recorder.busy.store(false, Ordering::SeqCst);
    harness.controller.recorder_changed();
    // The poll and the countdown to the prompt again; Zoom lets go.
    advance(&harness, 2, 10.0);
    harness.activity.set(Vec::new());
    advance(&harness, 3, 2.0);
    let deadline = std::time::Instant::now() + PATIENCE;
    while harness.controller.state().reprompt.is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "the release ended the countdown"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(harness.panel.shown(), []);

    harness.activity.set(vec![zoom()]);
    harness
        .panel
        .wait_until("Zoom opening again prompts", |shown| {
            shown == [Some(prompt("us.zoom.xos", 1))]
        });
    harness.controller.dismissed(Some(1));
    assert!(harness.clock.wait_for_sleepers(1), "the dismissal");

    // A recording that ends once Zoom let go arms nothing.
    harness.recorder.busy.store(true, Ordering::SeqCst);
    harness.controller.recorder_changed();
    harness.activity.set(Vec::new());
    advance(&harness, 2, 2.0);
    let deadline = std::time::Instant::now() + PATIENCE;
    while harness.recorder.activity().last() != Some(&MicrophoneActivity::Released) {
        assert!(std::time::Instant::now() < deadline, "the release");
        std::thread::sleep(Duration::from_millis(1));
    }
    harness.recorder.busy.store(false, Ordering::SeqCst);
    harness.controller.recorder_changed();
    assert!(
        harness.controller.state().reprompt.is_none(),
        "nothing armed"
    );
}

/// A recording started from the main window takes the prompt down, and a
/// late Record or call start does not start a second recording.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_never_starts_a_second_recording() {
    let capture = synthetic_recorder();
    let harness = harness_over_capture(&capture);
    harness.controller.set_enabled(true);
    harness.controller.handle(opened(Some("us.zoom.xos")));
    assert!(harness.controller.has_prompt());
    capture.start(CaptureMode::InPerson, None);
    assert!(
        !harness.controller.has_prompt(),
        "the recording took it down"
    );
    // Each call returns at once, unless it starts a recording after all.
    record(&harness, None);
    let recorder = capture.recorder.clone();
    on_own_thread(HANG_GUARD, "the call's start returned", move || {
        CallRecorder::start_call(&*recorder, Some("us.zoom.xos"));
    });
    let meetings = capture.store.meetings(10, 0).unwrap();
    assert_eq!(meetings.len(), 1);
    assert_eq!(meetings[0].source, MeetingSource::MacInPerson);
    let status = capture.recorder.status();
    assert_eq!(status.mode, Some(CaptureMode::InPerson));
    assert_eq!(
        status.call_app, None,
        "the refused start attributed nothing"
    );
}

/// A holder without a bundle id is "Another app"; a Windows holder is named
/// by its executable without `.exe`, in any case; a name that is only the
/// extension, or holds it elsewhere, stays.
#[test]
fn a_windows_executable_is_named_without_its_extension() {
    assert_eq!(fallback_app_name(None), "Another app");
    for (id, name) in [
        ("firefox", "firefox"),
        ("Teams.exe", "Teams"),
        ("ms-teams.EXE", "ms-teams"),
        ("Zoom.Exe", "Zoom"),
        (".exe", ".exe"),
        ("exe", "exe"),
        ("app.exe.config", "app.exe.config"),
        ("Zoöm.exe", "Zoöm"),
        ("ö.exe", "ö"),
    ] {
        assert_eq!(fallback_app_name(Some(id)), name, "{id}");
    }
}

/// A process list whose snapshots wait while its gate is closed.
struct GatedActivity {
    /// Whether the gate is closed, and how many snapshots wait at it.
    gate: Mutex<(bool, usize)>,
    changed: std::sync::Condvar,
    listeners: Mutex<Vec<std::sync::mpsc::Sender<()>>>,
}

impl GatedActivity {
    fn closed() -> Arc<Self> {
        Arc::new(Self {
            gate: Mutex::new((true, 0)),
            changed: std::sync::Condvar::new(),
            listeners: Mutex::default(),
        })
    }

    /// Turns `controller` on on a thread of its own and returns once its
    /// detector's start waits at the gate.
    fn hold_a_start(&self, controller: &Arc<DetectionController>) -> std::thread::JoinHandle<()> {
        let starting = {
            let controller = controller.clone();
            std::thread::spawn(move || controller.set_enabled(true))
        };
        let (gate, timeout) = self
            .changed
            .wait_timeout_while(self.gate.lock().unwrap(), PATIENCE, |(_, held)| *held == 0)
            .unwrap();
        drop(gate);
        assert!(!timeout.timed_out(), "a snapshot waits at the gate");
        starting
    }

    fn open(&self) {
        self.gate.lock().unwrap().0 = false;
        self.changed.notify_all();
    }
}

impl steno_audio::ProcessAudioActivitySource for GatedActivity {
    fn snapshot(&self) -> Result<Vec<ProcessAudioActivity>, steno_audio::detection::ActivityError> {
        let mut gate = self.gate.lock().unwrap();
        gate.1 += 1;
        self.changed.notify_all();
        let mut gate = self
            .changed
            .wait_while(gate, |(closed, _)| *closed)
            .unwrap();
        gate.1 -= 1;
        Ok(Vec::new())
    }

    fn changes(&self) -> std::sync::mpsc::Receiver<()> {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.listeners.lock().unwrap().push(sender);
        receiver
    }
}

/// The stop turns detection off and takes the prompt down at once, though
/// a detector start still waits; only the detector's own stop waits.
#[test]
fn a_stop_takes_the_prompt_down_while_a_detector_start_still_waits() {
    let (_dir, store) = temp_store();
    let activity = GatedActivity::closed();
    let (controller, panel, _clock) =
        controller_over(Arc::new(FakeRecorder::default()), store, activity.clone());
    let starting = activity.hold_a_start(&controller);
    controller.handle(opened(Some("us.zoom.xos")));
    assert!(controller.has_prompt(), "on while the start waits");
    let stopping = {
        let controller = controller.clone();
        std::thread::spawn(move || controller.stop())
    };
    panel.wait_until("the stop took the prompt down", |shown| {
        shown.last() == Some(&None)
    });
    assert!(!controller.is_enabled(), "off before the start returned");
    controller.handle(opened(Some("com.example.meet")));
    assert!(!controller.has_prompt(), "and no event raises another");
    activity.open();
    starting.join().unwrap();
    stopping.join().unwrap();
    assert!(!controller.is_detecting(), "the detector stopped after all");
}

/// A detector start held in its snapshot does not hold up the quit save of
/// a call recording: `App::shutdown` stops detection last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_quit_save_does_not_wait_for_a_held_detector_start() {
    use steno_core::RecordingEndReason;
    let (dir, store) = temp_store();
    let mut app =
        crate::testing::app_over_fakes(dir.path(), &store, crate::testing::synthetic_capture());
    let activity = GatedActivity::closed();
    let (controller, _panel, _clock) =
        controller_over(app.recorder.clone(), store.clone(), activity.clone());
    app.detection = Some(controller.clone());
    let app = Arc::new(app);
    let recorder = app.recorder.clone();
    on_own_thread(HANG_GUARD, "the start returned", move || {
        recorder.start(CaptureMode::Call, None);
    });
    let meeting_id = app.recorder.status().meeting_id.expect("recording");
    let starting = activity.hold_a_start(&controller);
    let quitting = {
        let app = app.clone();
        std::thread::spawn(move || app.shutdown())
    };
    eventually_within(
        HANG_GUARD,
        "the quit saved the call while the start is held",
        || {
            store
                .meeting(meeting_id)
                .unwrap()
                .is_some_and(|meeting| meeting.end_reason == Some(RecordingEndReason::Quit))
        },
    )
    .await;
    // The meeting is written before the stop goes idle.
    eventually_within(HANG_GUARD, "the recorder settled", || {
        app.recorder.status().state == RecordingState::Idle
    })
    .await;
    activity.open();
    tokio::task::block_in_place(|| {
        starting.join().unwrap();
        quitting.join().unwrap();
    });
    assert!(!controller.is_detecting(), "the shutdown stopped detection");
    app.pipeline.current().wait_until_idle().await;
}
