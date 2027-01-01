//! Meeting detection: the [`DetectionController`] turns the
//! [`MeetingDetector`]'s events into one prompt at a time through the
//! shell's [`PromptPanel`] while detection is on and nothing records;
//! while a recording is busy they feed the recorder's auto-stop instead.
//! The detector keeps running through Steno's own recordings.
//!
//! The detector reports only edges, so a call app that keeps the
//! microphone open past a recording's stop would never prompt again. A
//! recording that ends while another app still holds the microphone
//! therefore prompts once more after [`REPROMPT_AFTER_STOP`], unless the
//! microphone was released, opened or a recording started meanwhile.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use steno_audio::clock::{Cancel, Clock, SystemClock};
use steno_audio::{MeetingDetector, MeetingEvent, ProcessAudioActivitySource};
use steno_bridge::CaptureMode;
use steno_core::Store;
use steno_host::services::Recorder as _;

use crate::auto_stop::MicrophoneActivity;
use crate::recorder::CaptureRecorder;

/// How long a prompt stays up unanswered.
pub const PROMPT_SECONDS: u64 = 60;

/// How long after a stop the prompt comes again for an app that still holds
/// the microphone: past the call just stopped, before the next one.
pub const REPROMPT_AFTER_STOP: Duration = Duration::from_secs(60);

/// How often [`DetectionController::run`] reads the setting again and
/// retries a detector that did not start.
pub const SETTINGS_INTERVAL: Duration = Duration::from_secs(2);

/// What the prompt asks: which app opened the microphone, and for how
/// many seconds the prompt stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectionPrompt {
    /// The app's name; "Another app" when it could not be named.
    pub app_name: String,
    /// How long the prompt stays up unanswered: [`PROMPT_SECONDS`].
    pub seconds: u64,
    /// The controller's number for this prompt, one more for each raised. The
    /// panel hands it back with the X and Record, so a click aimed at an
    /// earlier prompt answers nothing.
    pub number: u64,
}

/// Where the prompt shows: the shell's floating panel.
pub trait PromptPanel: Send + Sync {
    /// Raises `prompt`, or takes it down for `None`. Called with the
    /// controller's lock held; it must return without calling the controller
    /// or waiting on a thread that may.
    fn show(&self, prompt: Option<&DetectionPrompt>);
}

/// What the controller needs of the recorder.
pub trait CallRecorder: Send + Sync {
    /// Whether a recording is starting, running or stopping.
    fn is_busy(&self) -> bool;
    /// The prompt's Record: a call recording attributed to `call_app`; nothing
    /// while a recording is in progress.
    fn start_call(&self, call_app: Option<&str>);
    /// Another app's microphone activity while a recording is busy.
    fn microphone_activity(&self, activity: MicrophoneActivity);
}

impl CallRecorder for CaptureRecorder {
    fn is_busy(&self) -> bool {
        CaptureRecorder::is_busy(self)
    }

    fn start_call(&self, call_app: Option<&str>) {
        self.start(CaptureMode::Call, call_app);
    }

    fn microphone_activity(&self, activity: MicrophoneActivity) {
        CaptureRecorder::microphone_activity(self, activity);
    }
}

/// Names the app with a bundle id (`None` when the detector knows none).
pub type AppNames = Arc<dyn Fn(Option<&str>) -> String + Send + Sync>;

/// "Another app" without a bundle id, else the id itself: on Linux the
/// holder's binary name, on Windows its executable's name without `.exe`.
#[must_use]
pub fn fallback_app_name(bundle_id: Option<&str>) -> String {
    let Some(id) = bundle_id else {
        return "Another app".to_owned();
    };
    let stem = id
        .get(..id.len().saturating_sub(4))
        .filter(|stem| !stem.is_empty() && id[stem.len()..].eq_ignore_ascii_case(".exe"));
    stem.unwrap_or(id).to_owned()
}

/// What meeting detection needs from the shell
/// ([`AppOptions::detection`](crate::AppOptions::detection)).
pub struct DetectionOptions {
    /// Where the prompt shows.
    pub panel: Arc<dyn PromptPanel>,
    pub app_names: AppNames,
    /// Which processes hold the microphone.
    pub activity: Arc<dyn ProcessAudioActivitySource>,
}

impl DetectionOptions {
    /// The live process list of this platform
    /// ([`LiveProcessAudioActivity`](steno_audio::detection::LiveProcessAudioActivity)).
    #[must_use]
    pub fn live(panel: Arc<dyn PromptPanel>, app_names: AppNames) -> Self {
        Self {
            panel,
            app_names,
            activity: Arc::new(steno_audio::detection::LiveProcessAudioActivity::new()),
        }
    }

    /// The controller over `recorder` and the setting in `store`, on the
    /// system clock with the detector's default debounce and poll.
    #[must_use]
    pub fn controller(
        self,
        recorder: Arc<CaptureRecorder>,
        store: Arc<Store>,
    ) -> Arc<DetectionController> {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        DetectionController::new(DetectionParts {
            detector: MeetingDetector::new(
                self.activity,
                clock.clone(),
                None,
                MeetingDetector::DEFAULT_DEBOUNCE,
                MeetingDetector::DEFAULT_POLL_INTERVAL,
            ),
            recorder,
            panel: self.panel,
            store,
            clock,
            app_names: self.app_names,
        })
    }
}

/// What the controller is built from.
pub struct DetectionParts {
    pub detector: MeetingDetector,
    pub recorder: Arc<dyn CallRecorder>,
    pub panel: Arc<dyn PromptPanel>,
    /// Where `meeting_detection_enabled` is read.
    pub store: Arc<Store>,
    /// The prompt's countdown runs on it.
    pub clock: Arc<dyn Clock>,
    pub app_names: AppNames,
}

/// One prompt up.
struct OpenPrompt {
    number: u64,
    /// The app a recording from it is attributed to, when the detector knew a
    /// bundle id.
    call_app: Option<String>,
    /// Raised when the prompt closes, which ends its countdown.
    countdown: Cancel,
}

#[derive(Default)]
struct State {
    enabled: bool,
    prompt: Option<OpenPrompt>,
    raised: u64,
    /// Raised to stop [`DetectionController::run`]'s thread.
    running: Option<Cancel>,
    /// [`DetectionController::stop`] ran: detection stays off.
    stopped: bool,
    /// The recorder was busy at the last [`DetectionController::recorder_changed`].
    busy: bool,
    /// The prompt armed by a stop ([`REPROMPT_AFTER_STOP`]): its number and
    /// its countdown.
    reprompt: Option<(u64, Cancel)>,
    reprompts: u64,
}

/// The meeting detection controller; see the module doc.
pub struct DetectionController {
    detector: MeetingDetector,
    recorder: Arc<dyn CallRecorder>,
    panel: Arc<dyn PromptPanel>,
    store: Arc<Store>,
    clock: Arc<dyn Clock>,
    app_names: AppNames,
    state: Mutex<State>,
    /// Serialises the detector's start and stop and owns its events' thread,
    /// apart from `state`: a start can wait seconds for `PipeWire`.
    detecting: Mutex<Option<JoinHandle<()>>>,
    /// The detector's last start failed, so the next failure is logged
    /// quietly.
    start_failed: AtomicBool,
    this: Weak<Self>,
}

impl DetectionController {
    /// Detection off until [`Self::follow_settings`] or
    /// [`Self::set_enabled`] turns it on.
    #[must_use]
    pub fn new(parts: DetectionParts) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            detector: parts.detector,
            recorder: parts.recorder,
            panel: parts.panel,
            store: parts.store,
            clock: parts.clock,
            app_names: parts.app_names,
            state: Mutex::default(),
            detecting: Mutex::default(),
            start_failed: AtomicBool::new(false),
            this: this.clone(),
        })
    }

    /// Follows the setting from now on, every [`SETTINGS_INTERVAL`] on a
    /// thread of its own, until [`Self::stop`].
    pub fn run(&self) {
        let running = Cancel::new();
        {
            let mut state = self.state();
            if state.running.is_some() || state.stopped {
                return;
            }
            state.running = Some(running.clone());
        }
        let this = self.this.clone();
        let spawned = std::thread::Builder::new()
            .name("steno-detection".into())
            .spawn(move || {
                loop {
                    let Some(controller) = this.upgrade() else {
                        return;
                    };
                    if running.is_cancelled() {
                        return;
                    }
                    controller.follow_settings();
                    drop(controller);
                    if !running.sleep(SETTINGS_INTERVAL) {
                        return;
                    }
                }
            });
        if let Err(error) = spawned {
            tracing::error!(%error, "meeting detection could not start");
        }
    }

    /// Detection off for good: the prompt goes at once, then the detector
    /// stops, which can wait seconds for a start under way. For the app's
    /// shutdown, after the recording's quit save.
    pub fn stop(&self) {
        {
            let mut state = self.state();
            state.stopped = true;
            state.enabled = false;
            self.close(&mut state);
            if let Some(running) = state.running.take() {
                running.cancel();
            }
        }
        self.set_enabled(false);
    }

    /// Reads the setting and applies it; an unreadable setting changes
    /// nothing. While detection is on, a detector that did not start is
    /// started again.
    pub fn follow_settings(&self) {
        match self.store.settings() {
            Ok(settings) => self.set_enabled(settings.meeting_detection_enabled),
            Err(error) => tracing::debug!(%error, "the detection setting could not be read"),
        }
    }

    /// Whether detection is on.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.state().enabled
    }

    /// Whether the detector runs.
    #[must_use]
    pub fn is_detecting(&self) -> bool {
        self.detector.is_running()
    }

    /// Whether a prompt is up.
    #[must_use]
    pub fn has_prompt(&self) -> bool {
        self.state().prompt.is_some()
    }

    /// Turns detection on or off (the detector stops and the prompt goes).
    /// Once [`Self::stop`] ran, it stays off.
    pub fn set_enabled(&self, enabled: bool) {
        let mut detecting = self
            .detecting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let enabled = {
            let mut state = self.state();
            let enabled = enabled && !state.stopped;
            if state.enabled != enabled {
                tracing::info!(enabled, "the meeting detection was turned on or off");
            }
            state.enabled = enabled;
            if !enabled {
                self.close(&mut state);
                Self::cancel_reprompt(&mut state);
            }
            enabled
        };
        if enabled {
            if !self.detector.is_running() {
                *detecting = self.start_detector(detecting.take());
            }
        } else if self.detector.is_running() || detecting.is_some() {
            // The events' channel closes with the detector, ending their thread.
            self.detector.stop();
            if let Some(thread) = detecting.take() {
                let _ = thread.join();
            }
        }
    }

    /// Starts the detector and the thread that hands its events to
    /// [`Self::handle`], joining `old` first. `None` when it did not start.
    fn start_detector(&self, old: Option<JoinHandle<()>>) -> Option<JoinHandle<()>> {
        if let Some(old) = old {
            let _ = old.join();
        }
        if let Err(error) = self.detector.start() {
            if self.start_failed.swap(true, Ordering::Relaxed) {
                tracing::debug!(%error, "the meeting detector did not start again");
            } else {
                tracing::warn!(%error, "the meeting detector did not start; it is tried again every two seconds");
            }
            return None;
        }
        if self.start_failed.swap(false, Ordering::Relaxed) {
            tracing::info!("the meeting detector started after all");
        }
        let events = self.detector.events();
        let this = self.this.clone();
        std::thread::Builder::new()
            .name("steno-detection-events".into())
            .spawn(move || {
                for event in events {
                    let Some(controller) = this.upgrade() else {
                        return;
                    };
                    controller.handle(event);
                }
            })
            .inspect_err(|error| {
                tracing::error!(%error, "the meeting detector's events cannot be read");
            })
            .ok()
    }

    /// One of the detector's events; see the module doc.
    pub fn handle(&self, event: MeetingEvent) {
        let forward = {
            let mut state = self.state();
            // Read under the lock: a recording that starts meanwhile closes what this
            // raised in `recorder_changed`.
            let busy = self.recorder.is_busy();
            // A fresh edge supersedes the prompt a stop armed.
            Self::cancel_reprompt(&mut state);
            match event {
                MeetingEvent::MicrophoneOpened { bundle_id, pid } => {
                    let (app_name, call_app) = self.names(bundle_id.as_deref());
                    tracing::info!(
                        app = ?bundle_id,
                        pid,
                        recording = busy,
                        detection = state.enabled,
                        prompt_up = state.prompt.is_some(),
                        "the microphone was opened"
                    );
                    if busy {
                        Some(MicrophoneActivity::Opened { app_name: call_app })
                    } else {
                        if state.enabled && state.prompt.is_none() {
                            self.raise(&mut state, app_name, call_app);
                        }
                        None
                    }
                }
                MeetingEvent::MicrophoneReleased => {
                    tracing::info!(recording = busy, "the microphone was released");
                    self.close(&mut state);
                    busy.then_some(MicrophoneActivity::Released)
                }
            }
        };
        // With the lock released: `recorder_changed` takes it.
        if let Some(activity) = forward {
            self.recorder.microphone_activity(activity);
        }
    }

    /// The recorder changed: a recording starting takes the prompt down, and
    /// one ending while another app holds the microphone arms the prompt
    /// [`REPROMPT_AFTER_STOP`] later (see the module doc).
    pub fn recorder_changed(&self) {
        let mut state = self.state();
        let busy = self.recorder.is_busy();
        let was_busy = std::mem::replace(&mut state.busy, busy);
        if busy {
            Self::cancel_reprompt(&mut state);
            if state.prompt.is_some() {
                tracing::info!("a recording started; the prompt is taken down");
            }
            self.close(&mut state);
        } else if was_busy && state.enabled && self.detector.holder().is_some() {
            self.arm_reprompt(&mut state);
        }
    }

    fn arm_reprompt(&self, state: &mut State) {
        Self::cancel_reprompt(state);
        tracing::info!(
            after_secs = REPROMPT_AFTER_STOP.as_secs(),
            "a recording ended while another app holds the microphone; prompting again later"
        );
        state.reprompts += 1;
        let number = state.reprompts;
        let countdown = Cancel::new();
        state.reprompt = Some((number, countdown.clone()));
        let spawned = self.after(
            REPROMPT_AFTER_STOP,
            countdown,
            "steno-reprompt",
            move |this| {
                this.reprompt(number);
            },
        );
        if let Err(error) = spawned {
            tracing::error!(%error, "the prompt after a stop cannot count down");
            state.reprompt = None;
        }
    }

    /// The countdown a stop armed ran out: the prompt for the app that still
    /// holds the microphone, as for an opening.
    fn reprompt(&self, number: u64) {
        let mut state = self.state();
        let armed = state.reprompt.take_if(|(armed, _)| *armed == number);
        if armed.is_none() || !state.enabled || state.prompt.is_some() || self.recorder.is_busy() {
            return;
        }
        if let Some(holder) = self.detector.holder() {
            tracing::info!(app = ?holder.bundle_id, "prompting again after the stop");
            let (app_name, call_app) = self.names(holder.bundle_id.as_deref());
            self.raise(&mut state, app_name, call_app);
        }
    }

    fn cancel_reprompt(state: &mut State) {
        if let Some((_, countdown)) = state.reprompt.take() {
            countdown.cancel();
        }
    }

    /// The prompt's name for `bundle_id`, and the app a recording from it is
    /// attributed to.
    fn names(&self, bundle_id: Option<&str>) -> (String, Option<String>) {
        let app_name = (self.app_names)(bundle_id);
        let call_app = bundle_id.is_some().then(|| app_name.clone());
        (app_name, call_app)
    }

    /// The X of prompt `number` (`None`: whichever is up). Nothing when that
    /// prompt is no longer up.
    pub fn dismissed(&self, number: Option<u64>) {
        if let Some(prompt) = self.answered(number) {
            tracing::info!(prompt = prompt.number, "the prompt was dismissed");
        }
    }

    /// The Record of prompt `number`, as for [`Self::dismissed`]: a call
    /// recording attributed to the app it named. Blocks for the start; the
    /// recorder refuses a second recording.
    pub fn record(&self, number: Option<u64>) {
        if let Some(prompt) = self.answered(number) {
            tracing::info!(prompt = prompt.number, "the prompt was answered: record");
            self.recorder.start_call(prompt.call_app.as_deref());
        }
    }

    /// Takes prompt `number` (`None`: whichever is up) off the controller,
    /// its countdown ended, when it is the one up.
    fn answered(&self, number: Option<u64>) -> Option<OpenPrompt> {
        let prompt = self
            .state()
            .prompt
            .take_if(|prompt| number.is_none_or(|number| number == prompt.number))?;
        prompt.countdown.cancel();
        Some(prompt)
    }

    fn raise(&self, state: &mut State, app_name: String, call_app: Option<String>) {
        state.raised += 1;
        let number = state.raised;
        tracing::info!(prompt = number, "the prompt is shown");
        let countdown = Cancel::new();
        self.panel.show(Some(&DetectionPrompt {
            app_name,
            seconds: PROMPT_SECONDS,
            number,
        }));
        state.prompt = Some(OpenPrompt {
            number,
            call_app,
            countdown: countdown.clone(),
        });
        let spawned = self.after(
            Duration::from_secs(PROMPT_SECONDS),
            countdown,
            "steno-prompt",
            move |this| this.timed_out(number),
        );
        if let Err(error) = spawned {
            tracing::error!(%error, "the prompt cannot count down; it is taken down");
            self.close(state);
        }
    }

    /// Runs `then` on a thread `name` once `delay` passed on the clock,
    /// unless `countdown` is raised first or the controller is gone.
    fn after(
        &self,
        delay: Duration,
        countdown: Cancel,
        name: &str,
        then: impl FnOnce(&Self) + Send + 'static,
    ) -> std::io::Result<()> {
        let (clock, this) = (self.clock.clone(), self.this.clone());
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                if clock.sleep(delay, &countdown)
                    && let Some(controller) = this.upgrade()
                {
                    then(&controller);
                }
            })
            .map(drop)
    }

    /// The countdown of prompt `number` ran out.
    fn timed_out(&self, number: u64) {
        let mut state = self.state();
        if state
            .prompt
            .as_ref()
            .is_some_and(|prompt| prompt.number == number)
        {
            tracing::info!(prompt = number, "the prompt timed out");
            self.close(&mut state);
        }
    }

    /// Takes the prompt down, if one is up.
    fn close(&self, state: &mut State) {
        if let Some(prompt) = state.prompt.take() {
            prompt.countdown.cancel();
            self.panel.show(None);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for DetectionController {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = state.running.take() {
            running.cancel();
        }
        if let Some(prompt) = state.prompt.take() {
            prompt.countdown.cancel();
        }
        Self::cancel_reprompt(state);
    }
}

#[cfg(test)]
mod tests;
