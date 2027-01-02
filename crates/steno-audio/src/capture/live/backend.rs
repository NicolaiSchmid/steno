//! The real backend on macOS: process tap + private aggregate device + one
//! IOProc, with device-change listeners, coalescing and the report that
//! makes the session rebuild. A call capture also runs a silent output
//! IOProc on the aggregate's clock master, since a tap aggregate runs only
//! while a process the tap includes plays.
//!
//! Teardown order: watcher thread, `AudioDeviceStop`,
//! `AudioDeviceDestroyIOProcID`, the callback context, listeners,
//! `AudioHardwareDestroyAggregateDevice`, `AudioHardwareDestroyProcessTap`,
//! and last the silent output IOProc. A `start` that fails part way drops
//! what it built in the same order.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use objc2_core_audio::{
    AudioObjectPropertyScope, AudioObjectPropertySelector, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyStreamConfiguration,
    kAudioDevicePropertyStreams, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDefaultSystemOutputDevice,
    kAudioHardwarePropertyDevices, kAudioHardwarePropertyServiceRestarted,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioStreamPropertyPhysicalFormat,
    kAudioStreamPropertyVirtualFormat, kAudioTapPropertyFormat,
};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, AudioTimeStampFlags,
};
use steno_core::AudioLane;

use super::hal::{
    self, AggregateDevice, Id, IoProc, OSStatus, ProcessTap, PropertyListener, SYSTEM,
};
use super::{AudioDeviceInfo, AudioDevices, chosen_or_default};
use crate::SAMPLE_RATE;
use crate::capture::start_log::start_log;
use crate::capture::{
    CaptureBackend, CaptureError, CaptureInput, CaptureStream, DeviceChangeReason, DeviceSnapshot,
    LaneSource, NominalSampleRate, StreamLayout,
};
use crate::realtime::io_proc::callback_frames;
use crate::realtime::{
    BufferView, CycleClock, FirstCallback, LaneFrameSink, MAX_BUFFERS, Missed, RateConverter,
    deliver, first_callback_line, silence_output,
};

/// Shared with the IOProc through a raw pointer; boxed so it never moves,
/// alive until the `IoProc` is dropped.
struct CallbackContext {
    sink: Arc<LaneFrameSink>,
    sources: Vec<LaneSource>,
    first_callback: FirstCallback,
    /// Where the delivered audio ends in the aggregate's input sample time,
    /// and how far the IO cycle's own sample time ran ahead of the input's
    /// in the last callback. `Cell`s: only the IO thread touches them, one
    /// callback at a time, through the shared reference `io_proc` makes;
    /// `stop()` reads them once the IOProc is destroyed.
    clock: Cell<CycleClock>,
    input_lag: Cell<f64>,
}

/// The sample time `time` carries: flagged valid, finite and at or above
/// 0, so it rounds to a frame.
fn sample_time(time: &AudioTimeStamp) -> Option<f64> {
    (time.mFlags.0 & AudioTimeStampFlags::SampleTimeValid.0 != 0
        && time.mSampleTime.is_finite()
        && time.mSampleTime >= 0.0)
        .then_some(time.mSampleTime)
}

/// The frames missed before a callback of `frames` whose input time stamp
/// is `time`: `clock` advanced to its sample time; a stamp without a valid
/// one resets the clock and reports nothing. Real-time safe.
#[inline(always)]
fn missed_before(clock: &Cell<CycleClock>, time: &AudioTimeStamp, frames: usize) -> Missed {
    let mut cycles = clock.get();
    let missed = if let Some(sample) = sample_time(time) {
        cycles.advance(sample.round() as u64, frames)
    } else {
        cycles.reset();
        Missed::default()
    };
    clock.set(cycles);
    missed
}

/// What the IO thread missed after its last callback, for a device whose
/// sample time read `now` at the stop.
fn missed_at_stop(clock: CycleClock, input_lag: f64, now: Option<f64>) -> Missed {
    now.map(|now| now - input_lag)
        .filter(|input| *input >= 0.0)
        .map_or_else(Missed::default, |input| {
            clock.missed_until(input.round() as u64)
        })
}

/// The IOProc. Builds a stack array of [`BufferView`]s from the HAL's
/// buffer list and hands it to [`deliver`], after marking the first
/// callback's host time and writing the frames the IO thread missed as
/// zeros: no allocation, no lock, no syscall; behind
/// [`hal::abort_on_panic`].
unsafe extern "C-unwind" fn io_proc(
    _device: Id,
    now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> OSStatus {
    hal::abort_on_panic(|| {
        // SAFETY: `client` is the boxed `CallbackContext` registered in
        // `start`, alive until the IOProc is destroyed (which happens before
        // the box is dropped), and the HAL calls the IOProc one cycle at a
        // time, so the context's `Cell`s are never touched from two threads
        // at once; `input`, `now` and `input_time` are the HAL's, valid for the
        // call.
        unsafe {
            let ctx = &*client.cast::<CallbackContext>();
            ctx.first_callback.mark(now.as_ref().mHostTime);
            let list = input.as_ref();
            let count = (list.mNumberBuffers as usize).min(MAX_BUFFERS);
            let mut views = [BufferView {
                channels: 0,
                data: None,
                byte_size: 0,
            }; MAX_BUFFERS];
            let buffers = list.mBuffers.as_ptr();
            for (index, view) in views.iter_mut().enumerate().take(count) {
                let buffer = &*buffers.add(index);
                *view = BufferView {
                    channels: buffer.mNumberChannels as usize,
                    data: (!buffer.mData.is_null() && buffer.mDataByteSize > 0)
                        .then_some(buffer.mData.cast_const().cast::<f32>()),
                    byte_size: buffer.mDataByteSize as usize,
                };
            }
            let views = &views[..count];
            let frames = callback_frames(views, &ctx.sources);
            let input_time = input_time.as_ref();
            ctx.sink
                .write_missed(missed_before(&ctx.clock, input_time, frames));
            if let (Some(now), Some(input)) = (sample_time(now.as_ref()), sample_time(input_time)) {
                ctx.input_lag.set(now - input);
            }
            deliver(views, &ctx.sources, &ctx.sink);
        }
    });
    0
}

/// The call capture's silent output IOProc on the aggregate's clock
/// master: zeroes its output buffers and reads nothing, so the capture is
/// a client of the output that the tap includes. No allocation, no lock,
/// no syscall; behind [`hal::abort_on_panic`].
unsafe extern "C-unwind" fn silent_io_proc(
    _device: Id,
    _now: NonNull<AudioTimeStamp>,
    _input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    _client: *mut c_void,
) -> OSStatus {
    hal::abort_on_panic(|| {
        // SAFETY: `output` is the HAL's output list for this cycle, its
        // buffers writable for their `mDataByteSize` for the call.
        unsafe { silence_output(output) };
    });
    0
}

/// Use the same clock master for silent output and format notifications.
fn clock_master(aggregate: &AggregateDevice, requested: Id) -> Id {
    aggregate.main_sub_device().unwrap_or_else(|error| {
        start_log!(
            warn,
            "the aggregate's clock master did not read ({error}); using {requested}"
        );
        requested
    })
}

/// A failure to start is logged and the capture goes on without it.
fn start_silent_output(device: Id) -> Option<IoProc> {
    // SAFETY: `silent_io_proc` reads no client data, so a null client
    // stays valid for as long as the IOProc runs.
    match unsafe { IoProc::start_output_only(device, Some(silent_io_proc), std::ptr::null_mut()) } {
        Ok(io) => {
            start_log!(
                info,
                "the silent output runs on {} (audio device {device}), the aggregate's clock master",
                hal::name(device)
            );
            Some(io)
        }
        Err(error) => {
            start_log!(
                warn,
                "the silent output on audio device {device} did not start ({error}); \
                 the call capture runs only while another app plays"
            );
            None
        }
    }
}

/// The input a capture asked for `uid` records now: the chosen device
/// while it is connected and has input channels, else the default input,
/// with `true` beside it. `None` when no input resolves at all.
fn chosen_or_default_input(uid: Option<&str>) -> Option<(AudioDeviceInfo, bool)> {
    chosen_or_default(
        uid,
        |uid| AudioDevices::device(uid).ok().flatten(),
        || AudioDevices::default_input().ok(),
        AudioDeviceInfo::is_input,
    )
}

type ListenerAddress = (Id, AudioObjectPropertySelector, AudioObjectPropertyScope);

/// The default playback device can differ from the system sound device
/// clocking the aggregate. Either can change profile without changing UID.
#[derive(Debug, Clone, PartialEq)]
struct OutputFormat {
    device: Id,
    rate: f64,
    streams: Option<Vec<OutputStream>>,
}

#[derive(Debug, Clone, PartialEq)]
struct OutputStream {
    id: Id,
    virtual_format: Option<AudioStreamBasicDescription>,
    physical_format: Option<AudioStreamBasicDescription>,
}

impl OutputStream {
    fn changed_from(&self, started: &Self) -> bool {
        let changed = |(now, then)| now != then;
        self.id != started.id
            || self
                .virtual_format
                .zip(started.virtual_format)
                .is_some_and(changed)
            || self
                .physical_format
                .zip(started.physical_format)
                .is_some_and(changed)
    }
}

impl OutputFormat {
    fn read(device: Id) -> Self {
        let streams = hal::read_array::<Id>(
            device,
            kAudioDevicePropertyStreams,
            kAudioObjectPropertyScopeOutput,
        )
        .ok()
        .map(|ids| {
            ids.into_iter()
                .map(|id| OutputStream {
                    id,
                    virtual_format: hal::read_pod(
                        id,
                        kAudioStreamPropertyVirtualFormat,
                        kAudioObjectPropertyScopeGlobal,
                    )
                    .ok(),
                    physical_format: hal::read_pod(
                        id,
                        kAudioStreamPropertyPhysicalFormat,
                        kAudioObjectPropertyScopeGlobal,
                    )
                    .ok(),
                })
                .collect()
        });
        Self {
            device,
            rate: hal::nominal_sample_rate(device),
            streams,
        }
    }
}

/// The format and layout used to build the IOProc, plus the outputs
/// feeding the tap and clock. Read only on the start and watcher threads.
#[derive(Debug, Clone, PartialEq)]
struct TapFormats {
    tap: Id,
    format: AudioStreamBasicDescription,
    aggregate: Id,
    layout: Vec<usize>,
    outputs: Vec<OutputFormat>,
}

impl TapFormats {
    fn read(tap: Id, aggregate: Id, devices: impl Iterator<Item = Id>) -> Self {
        Self {
            tap,
            format: ProcessTap::format(tap),
            aggregate,
            layout: hal::channel_counts(aggregate, kAudioObjectPropertyScopeInput),
            outputs: devices.map(OutputFormat::read).collect(),
        }
    }

    fn listeners(&self) -> Vec<ListenerAddress> {
        let global = kAudioObjectPropertyScopeGlobal;
        let mut addresses = vec![
            (self.tap, kAudioTapPropertyFormat, global),
            (
                self.aggregate,
                kAudioDevicePropertyStreamConfiguration,
                kAudioObjectPropertyScopeInput,
            ),
        ];
        for output in &self.outputs {
            addresses.push((output.device, kAudioDevicePropertyNominalSampleRate, global));
            addresses.push((
                output.device,
                kAudioDevicePropertyStreams,
                kAudioObjectPropertyScopeOutput,
            ));
            for stream in output.streams.iter().flatten() {
                addresses.push((stream.id, kAudioStreamPropertyVirtualFormat, global));
                addresses.push((stream.id, kAudioStreamPropertyPhysicalFormat, global));
            }
        }
        addresses
    }

    /// A failed property read is not evidence that the hardware changed.
    fn difference(&self, started: &Self) -> Option<DeviceChangeReason> {
        let changed = Some(DeviceChangeReason::StreamFormatChanged);
        for (now, then) in self.outputs.iter().zip(&started.outputs) {
            if now.rate > 0.0 && then.rate > 0.0 && now.rate != then.rate {
                return Some(DeviceChangeReason::SampleRateChanged);
            }
            if let (Some(a), Some(b)) = (&now.streams, &then.streams)
                && (a.len() != b.len() || a.iter().zip(b).any(|(x, y)| x.changed_from(y)))
            {
                return changed;
            }
        }
        let tap_changed = self.format.mChannelsPerFrame > 0 && self.format != started.format;
        let layout_changed = !self.layout.is_empty() && self.layout != started.layout;
        (tap_changed || layout_changed).then_some(DeviceChangeReason::StreamFormatChanged)
    }

    fn change(&self) -> Option<DeviceChangeReason> {
        let current = Self::read(
            self.tap,
            self.aggregate,
            self.outputs.iter().map(|o| o.device),
        );
        let reason = current.difference(self)?;
        tracing::info!("system audio formats changed from {self:?} to {current:?}");
        Some(reason)
    }
}

/// The HAL reads behind one [`DeviceSnapshot`], fixed at `start` so every
/// look after a notification asks about the objects the capture began on.
#[derive(Debug, Clone)]
struct DeviceProbe {
    output_id: Id,
    mic_id: Option<Id>,
    input_device_uid: Option<String>,
    aggregate_id: Id,
    formats: Option<TapFormats>,
}

impl DeviceProbe {
    /// The devices as they are now: the defaults resolved again, the
    /// started devices' `DeviceIsAlive`, the aggregate's rate (0 once it is
    /// gone).
    fn resolve(&self) -> DeviceSnapshot {
        let output = AudioDevices::default_system_output().ok();
        let input = self
            .mic_id
            .and_then(|_| chosen_or_default_input(self.input_device_uid.as_deref()))
            .map(|(device, _)| device);
        DeviceSnapshot {
            output_uid: output.map(|d| d.uid),
            default_output_uid: AudioDevices::default_output_uid(),
            input_uid: input.map(|d| d.uid),
            output_alive: hal::is_alive(self.output_id),
            input_alive: self.mic_id.is_some_and(hal::is_alive),
            sample_rate: hal::read_f64(self.aggregate_id, kAudioDevicePropertyNominalSampleRate)
                .unwrap_or(0.0),
        }
    }
}

#[derive(Default)]
struct WatchState {
    /// The last notification's selector (a service restart's kept over
    /// later ones) and arrival, `None` once judged.
    pending: Option<(AudioObjectPropertySelector, Instant)>,
    stop: bool,
}

/// What the watcher judges: a settled burst of notifications, or the
/// re-check while the capture records the fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Judged {
    Notification(AudioObjectPropertySelector),
    Recheck,
}

struct Watcher {
    state: Mutex<WatchState>,
    condvar: Condvar,
}

impl Watcher {
    fn lock(&self) -> std::sync::MutexGuard<'_, WatchState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// One notification for the watch loop, judged once the burst settles.
    /// A service restart outranks the notifications that follow it.
    fn notify(&self, selector: AudioObjectPropertySelector) {
        let mut state = self.lock();
        let kept = match state.pending {
            Some((pending, _)) if pending == kAudioHardwarePropertyServiceRestarted => pending,
            _ => selector,
        };
        state.pending = Some((kept, Instant::now()));
        self.condvar.notify_all();
    }
}

/// What one started capture holds, in teardown order: the fields drop in
/// the order `stop()` drops them explicitly.
struct Active {
    _io_proc: IoProc,
    _context: Box<CallbackContext>,
    _listeners: Vec<PropertyListener>,
    _aggregate: AggregateDevice,
    _tap: Option<ProcessTap>,
    /// Started before the aggregate's IOProc, stopped after the tap is
    /// destroyed; `None` in-person, and when it did not start.
    _silent_output: Option<IoProc>,
    watcher: Arc<Watcher>,
    watcher_thread: Option<JoinHandle<()>>,
    /// The host time just before the device started, and the same moment
    /// on the monotonic clock.
    started: (u64, Instant),
    sample_rate: f64,
    first_start: bool,
}

pub struct LiveCaptureBackend {
    active: Mutex<Option<Active>>,
}

impl Default for LiveCaptureBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for LiveCaptureBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveCaptureBackend").finish_non_exhaustive()
    }
}

impl LiveCaptureBackend {
    /// How long a burst of notifications settles before the devices are
    /// resolved once. A Bluetooth profile switch fires several within it.
    pub const COALESCE_DELAY: Duration = Duration::from_millis(500);

    /// How often a capture that records the fallback resolves the devices
    /// without a notification: a chosen device can come back with no
    /// notification of its own.
    pub const FALLBACK_RECHECK: Duration = Duration::from_secs(5);

    #[must_use]
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Active>> {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The watcher thread: waits for a notification, lets the burst settle
    /// for `COALESCE_DELAY` after the last one, then hands it to `judge`,
    /// outside the lock; with `recheck`, also each time that long passes
    /// without a notification. `stop()` joins it before the backend can
    /// start again, so a report never reaches a later capture.
    fn watch(watcher: &Watcher, recheck: Option<Duration>, mut judge: impl FnMut(Judged)) {
        let mut state = watcher.lock();
        loop {
            if state.stop {
                return;
            }
            let Some((selector, last)) = state.pending else {
                let Some(recheck) = recheck else {
                    state = watcher
                        .condvar
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    continue;
                };
                let (next, waited) = watcher
                    .condvar
                    .wait_timeout(state, recheck)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state = next;
                if waited.timed_out() && state.pending.is_none() && !state.stop {
                    drop(state);
                    judge(Judged::Recheck);
                    state = watcher.lock();
                }
                continue;
            };
            let due = last + Self::COALESCE_DELAY;
            let now = Instant::now();
            if now < due {
                state = watcher
                    .condvar
                    .wait_timeout(state, due - now)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
                continue;
            }
            state.pending = None;
            drop(state);
            judge(Judged::Notification(selector));
            state = watcher.lock();
        }
    }

    /// The notification the aggregate's rate, read again once the
    /// listeners are in place, stands for: a device that relocked before
    /// the rate listener was registered fires none of its own.
    fn late_rate_notification(started: f64, now: f64) -> Option<AudioObjectPropertySelector> {
        (now != started).then_some(kAudioDevicePropertyNominalSampleRate)
    }

    /// The same for the system output: a switch while the aggregate was
    /// built would otherwise leave the capture on the old clock master.
    fn late_output_notification(
        started: &str,
        now: Option<&str>,
    ) -> Option<AudioObjectPropertySelector> {
        (now != Some(started)).then_some(kAudioHardwarePropertyDefaultSystemOutputDevice)
    }

    /// The microphone's latency of `frames` in the stream's frames,
    /// rescaled from its own `mic_rate` when it is not the clock master.
    fn mic_latency_frames(
        frames: usize,
        on_clock_master: bool,
        mic_rate: f64,
        stream_rate: f64,
    ) -> usize {
        if on_clock_master {
            frames
        } else {
            CaptureStream::rescaled(frames, mic_rate, stream_rate)
        }
    }

    /// The watcher's re-check interval: [`Self::FALLBACK_RECHECK`] for a
    /// capture on the fallback, none otherwise.
    fn recheck_for(is_fallback: bool) -> Option<Duration> {
        is_fallback.then_some(Self::FALLBACK_RECHECK)
    }

    /// What a judgement reports of the devices `resolved` now: after a
    /// notification their first difference from `baseline`, on a re-check
    /// only another microphone. A restart of the audio service is a change
    /// whatever they read.
    fn judgement(
        judged: Judged,
        resolved: &DeviceSnapshot,
        baseline: &DeviceSnapshot,
    ) -> Option<DeviceChangeReason> {
        match judged {
            Judged::Notification(selector)
                if selector == kAudioHardwarePropertyServiceRestarted =>
            {
                Some(DeviceChangeReason::AudioServiceRestarted)
            }
            Judged::Notification(_) => resolved.difference(baseline),
            Judged::Recheck => resolved.input_difference(baseline),
        }
    }

    fn judge(judged: Judged, probe: &DeviceProbe, baseline: &DeviceSnapshot, sink: &LaneFrameSink) {
        let what = match judged {
            Judged::Notification(selector) => {
                format!("device notification {}", hal::selector_name(selector))
            }
            Judged::Recheck => "fallback re-check".to_owned(),
        };
        // The last selector need not be the format change that started
        // the burst. Compare all started formats after it settles.
        let reason = Self::judgement(judged, &probe.resolve(), baseline).or_else(|| match judged {
            Judged::Notification(_) => probe.formats.as_ref().and_then(TapFormats::change),
            Judged::Recheck => None,
        });
        match reason {
            None if judged == Judged::Recheck => {}
            None => tracing::info!("ignored {what}"),
            Some(reason) => {
                tracing::info!("{what} reported {reason:?}");
                sink.report_device_change(reason);
            }
        }
    }
}

impl CaptureBackend for LiveCaptureBackend {
    /// Returns the stream it opened: the confirmed rate, both device
    /// latencies for the far-end delay, and the resolved [`StreamLayout`].
    /// Every early return tears down what was created by drop.
    #[allow(clippy::too_many_lines)]
    fn start(
        &self,
        lanes: &[AudioLane],
        input_device_uid: Option<&str>,
        sink: Arc<LaneFrameSink>,
    ) -> Result<CaptureStream, CaptureError> {
        let mut active = self.lock();
        if active.is_some() {
            return Err(CaptureError::InvalidState("backend already started".into()));
        }

        let needs_mic = lanes.contains(&AudioLane::Mic) || lanes.contains(&AudioLane::Mixed);
        let needs_tap = lanes.contains(&AudioLane::System);

        let output = AudioDevices::default_system_output()
            .map_err(|_| CaptureError::OutputDeviceUnavailable)?;
        let (mic, is_fallback) = if needs_mic {
            let (device, is_fallback) = chosen_or_default_input(input_device_uid)
                .ok_or(CaptureError::InputDeviceUnavailable)?;
            if is_fallback {
                start_log!(
                    warn,
                    "the input device {} is not connected; recording from the default input {}",
                    input_device_uid.unwrap_or_default(),
                    device.uid
                );
            }
            (Some(device), is_fallback)
        } else {
            (None, false)
        };

        // Declared before the tap and the aggregate, so a `start` that fails
        // once it runs drops it after them, in the teardown order.
        let silent_output: Option<IoProc>;
        let playback = AudioDevices::default_device(kAudioHardwarePropertyDefaultOutputDevice).ok();
        let default_output_uid = playback.and_then(|id| hal::uid(id).ok());
        let tap = if needs_tap {
            Some(ProcessTap::new("Steno system lane")?)
        } else {
            None
        };

        let mut sub_device_uids = vec![output.uid.clone()];
        let mut sub_device_counts = vec![hal::channel_counts(
            output.id,
            kAudioObjectPropertyScopeInput,
        )];
        let mut mic_sub_device = None;
        if let Some(mic) = &mic {
            if mic.uid == output.uid {
                mic_sub_device = Some(0);
            } else {
                sub_device_uids.push(mic.uid.clone());
                sub_device_counts.push(hal::channel_counts(mic.id, kAudioObjectPropertyScopeInput));
                mic_sub_device = Some(1);
            }
        }
        let tap_uids: Vec<String> = tap.iter().map(|t| t.uid.clone()).collect();
        let aggregate =
            AggregateDevice::new("Steno capture", &output.uid, &sub_device_uids, &tap_uids)?;

        // Ask for 48 kHz, then read it back: the HAL applies it
        // asynchronously, and a device that cannot (a hands-free headset)
        // keeps its own rate, which the processing thread converts.
        if aggregate.nominal_sample_rate() != SAMPLE_RATE {
            let _ = aggregate.set_nominal_sample_rate(SAMPLE_RATE);
        }
        let sample_rate = NominalSampleRate::settle(
            SAMPLE_RATE,
            NominalSampleRate::ATTEMPTS,
            || aggregate.nominal_sample_rate(),
            || std::thread::sleep(NominalSampleRate::INTERVAL),
        );
        if !RateConverter::supports(sample_rate) {
            return Err(CaptureError::UnsupportedSampleRate {
                actual: sample_rate as u32,
            });
        }

        let input_channels = aggregate.input_channel_counts();
        let tap_format = tap.as_ref().map(|tap| ProcessTap::format(tap.id));
        let layout = StreamLayout::resolve(
            lanes,
            &input_channels,
            &sub_device_counts,
            &tap_format
                .as_ref()
                .map(ProcessTap::buffer_channel_counts)
                .unwrap_or_default(),
            mic_sub_device,
        )?;

        let clock = tap.as_ref().map(|_| clock_master(&aggregate, output.id));
        silent_output = clock.and_then(start_silent_output);

        let context = Box::new(CallbackContext {
            sink: Arc::clone(&sink),
            sources: layout.sources.clone(),
            first_callback: FirstCallback::new(),
            clock: Cell::new(CycleClock::new(sample_rate)),
            input_lag: Cell::new(0.0),
        });
        let context_ptr: *const CallbackContext = &raw const *context;
        let started = (hal::host_time_now(), Instant::now());
        // SAFETY: `context` is boxed and stored in `Active` beside the
        // `IoProc`, whose drop (stop + destroy) runs before the box is
        // freed: `Active` declares the IoProc first and `stop()` drops it
        // first.
        let io = unsafe {
            IoProc::start(
                aggregate.id,
                Some(io_proc),
                context_ptr.cast_mut().cast::<c_void>(),
            )?
        };

        // Opening the microphone can itself switch a headset into call
        // mode. Baseline the outputs while running, or each restart could
        // cause the next one. Keep the actual layout the IOProc uses.
        let formats = tap.as_ref().zip(clock).map(|(tap, clock)| {
            let devices = std::iter::once(clock).chain(playback.filter(|&id| id != clock));
            let mut formats = TapFormats::read(tap.id, aggregate.id, devices);
            formats.layout = input_channels;
            if let Some(before) = tap_format
                && (formats.format.mChannelsPerFrame == 0
                    || ProcessTap::buffer_channel_counts(&before)
                        != ProcessTap::buffer_channel_counts(&formats.format))
            {
                formats.format = before;
            }
            formats
        });

        // Device changes are judged by resolving the devices again after
        // the burst settles. Both default and system output are watched:
        // either moves the far-end alignment.
        let mut selectors: Vec<(Id, AudioObjectPropertySelector)> = vec![
            (SYSTEM, kAudioHardwarePropertyServiceRestarted),
            (SYSTEM, kAudioHardwarePropertyDefaultSystemOutputDevice),
            (SYSTEM, kAudioHardwarePropertyDefaultOutputDevice),
            (output.id, kAudioDevicePropertyDeviceIsAlive),
            (aggregate.id, kAudioDevicePropertyNominalSampleRate),
        ];
        if let Some(mic) = &mic {
            selectors.push((mic.id, kAudioDevicePropertyDeviceIsAlive));
            if input_device_uid.is_none() || is_fallback {
                selectors.push((SYSTEM, kAudioHardwarePropertyDefaultInputDevice));
            }
            if input_device_uid.is_some() {
                selectors.push((SYSTEM, kAudioHardwarePropertyDevices));
            }
        }
        let watcher = Arc::new(Watcher {
            state: Mutex::new(WatchState::default()),
            condvar: Condvar::new(),
        });
        let listeners: Vec<PropertyListener> = selectors
            .into_iter()
            .map(|(object, selector)| (object, selector, kAudioObjectPropertyScopeGlobal))
            .chain(formats.iter().flat_map(TapFormats::listeners))
            .filter_map(|(object, selector, scope)| {
                let watcher = Arc::clone(&watcher);
                PropertyListener::add(
                    object,
                    selector,
                    scope,
                    Box::new(move |selector| watcher.notify(selector)),
                )
                // Without the listener that change goes unnoticed until the
                // session's stall watchdog sees the capture stop.
                .inspect_err(|_| {
                    tracing::warn!(
                        "could not listen for {}; that change goes unnoticed",
                        hal::selector_name(selector)
                    );
                })
                .ok()
            })
            .collect();
        // A change before its listener was in place is judged as if it
        // had notified.
        let late = [
            (default_output_uid != AudioDevices::default_output_uid())
                .then_some(kAudioHardwarePropertyDefaultOutputDevice),
            formats
                .as_ref()
                .and_then(TapFormats::change)
                .map(|_| kAudioTapPropertyFormat),
            Self::late_rate_notification(sample_rate, aggregate.nominal_sample_rate()),
            Self::late_output_notification(
                &output.uid,
                AudioDevices::default_system_output_uid().as_deref(),
            ),
        ];
        for selector in late.into_iter().flatten() {
            watcher.notify(selector);
        }

        // The far-end delay: microphone input path plus loudspeaker output
        // path, read on the devices themselves, the microphone rescaled to
        // the stream's rate.
        let input_latency = mic.as_ref().map_or(0, |m| {
            Self::mic_latency_frames(
                hal::latency_frames(m.id, kAudioObjectPropertyScopeInput),
                mic_sub_device == Some(0),
                hal::nominal_sample_rate(m.id),
                sample_rate,
            )
        });
        let output_latency = hal::latency_frames(output.id, kAudioObjectPropertyScopeOutput);

        let baseline = DeviceSnapshot {
            output_uid: Some(output.uid.clone()),
            default_output_uid,
            input_uid: mic.as_ref().map(|m| m.uid.clone()),
            output_alive: true,
            input_alive: mic.is_some(),
            sample_rate,
        };
        let probe = DeviceProbe {
            output_id: output.id,
            mic_id: mic.as_ref().map(|m| m.id),
            input_device_uid: input_device_uid.map(str::to_owned),
            aggregate_id: aggregate.id,
            formats,
        };
        let watcher_thread = {
            let watcher = Arc::clone(&watcher);
            let sink = Arc::clone(&sink);
            std::thread::Builder::new()
                .name("steno-devices".into())
                .spawn(move || {
                    let recheck = LiveCaptureBackend::recheck_for(is_fallback);
                    LiveCaptureBackend::watch(&watcher, recheck, |judged| {
                        LiveCaptureBackend::judge(judged, &probe, &baseline, &sink);
                    });
                })
                .map_err(|e| CaptureError::BackendFailed(format!("device watcher: {e}")))?
        };

        *active = Some(Active {
            _silent_output: silent_output,
            _tap: tap,
            _aggregate: aggregate,
            _io_proc: io,
            _context: context,
            _listeners: listeners,
            watcher,
            watcher_thread: Some(watcher_thread),
            started,
            sample_rate,
            first_start: sink.first_start(),
        });
        Ok(CaptureStream {
            sample_rate,
            input_latency_frames: input_latency,
            output_latency_frames: output_latency,
            layout: Some(layout),
            input: mic.map(|mic| CaptureInput {
                uid: mic.uid,
                name: Some(mic.name).filter(|name| !name.is_empty()),
                is_fallback,
            }),
        })
    }

    fn stop(&self) {
        let Some(mut active) = self.lock().take() else {
            return;
        };
        {
            let mut state = active.watcher.lock();
            state.stop = true;
            active.watcher.condvar.notify_all();
        }
        if let Some(thread) = active.watcher_thread.take() {
            let _ = thread.join();
        }
        // The teardown order: IOProc (stop, destroy) before the context it
        // reads, then listeners, aggregate, tap, silent output.
        let Active {
            _io_proc: io_proc,
            _context: context,
            _listeners: listeners,
            _aggregate: aggregate,
            _tap: tap,
            _silent_output: silent_output,
            started: (host_started, started_at),
            sample_rate,
            first_start,
            ..
        } = active;
        let now = io_proc.current_time();
        drop(io_proc);
        // The IOProc is destroyed: what the IO thread missed after its last
        // callback goes into the sink, unless the stop is for a rebuild.
        if !context.sink.device_change_reported() {
            context.sink.write_missed(missed_at_stop(
                context.clock.get(),
                context.input_lag.get(),
                now.as_ref().and_then(sample_time),
            ));
        }
        // What came before the first callback, after the recording's first
        // start only.
        if first_start {
            context.sink.count_before_first(
                context
                    .first_callback
                    .missed(host_started, hal::host_time_to_nanos, sample_rate),
                None,
            );
        }
        start_log!(
            info,
            "{}",
            first_callback_line(
                context
                    .first_callback
                    .offset(host_started, hal::host_time_to_nanos),
                started_at.elapsed(),
                tap.is_some(),
            )
        );
        drop(context);
        drop(listeners);
        drop(aggregate);
        drop(tap);
        drop(silent_output);
    }

    /// The IOProc runs on the aggregate's clock, silence included. A call
    /// capture whose silent output did not start runs only while another
    /// app plays, and is restarted as one that stalled.
    fn delivers_continuously(&self, _lanes: &[AudioLane]) -> bool {
        true
    }

    /// Only without the system lane: a call capture runs on the output's
    /// clock, so its stall says nothing of the microphone, and the session
    /// keeps a chosen microphone through the restarts.
    fn stall_may_be_the_microphone(&self, lanes: &[AudioLane]) -> bool {
        !lanes.contains(&AudioLane::System)
    }
}

impl Drop for LiveCaptureBackend {
    /// A backend dropped without `stop()` still tears the HAL objects down
    /// in order instead of leaving it to field destruction order.
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    fn tap_formats() -> TapFormats {
        let format = AudioStreamBasicDescription {
            mSampleRate: 48_000.0,
            mFormatID: objc2_core_audio_types::kAudioFormatLinearPCM,
            mFormatFlags: objc2_core_audio_types::kAudioFormatFlagIsFloat,
            mBytesPerPacket: 8,
            mFramesPerPacket: 1,
            mBytesPerFrame: 8,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        let output = |device, id| OutputFormat {
            device,
            rate: 48_000.0,
            streams: Some(vec![OutputStream {
                id,
                virtual_format: Some(format),
                physical_format: Some(format),
            }]),
        };
        TapFormats {
            tap: 2,
            format,
            aggregate: 3,
            layout: vec![1, 2],
            outputs: vec![output(4, 5), output(6, 7)],
        }
    }

    #[test]
    fn both_the_clock_and_playback_streams_are_watched() {
        let addresses = tap_formats().listeners();
        let global = kAudioObjectPropertyScopeGlobal;
        assert!(addresses.contains(&(2, kAudioTapPropertyFormat, global)));
        assert!(addresses.contains(&(
            3,
            kAudioDevicePropertyStreamConfiguration,
            kAudioObjectPropertyScopeInput
        )));
        for (device, stream) in [(4, 5), (6, 7)] {
            assert!(addresses.contains(&(device, kAudioDevicePropertyNominalSampleRate, global)));
            assert!(addresses.contains(&(
                device,
                kAudioDevicePropertyStreams,
                kAudioObjectPropertyScopeOutput
            )));
            assert!(addresses.contains(&(stream, kAudioStreamPropertyVirtualFormat, global)));
            assert!(addresses.contains(&(stream, kAudioStreamPropertyPhysicalFormat, global)));
        }
    }

    #[test]
    fn unreadable_formats_do_not_request_a_restart() {
        let started = tap_formats();
        let mut current = started.clone();
        current.format.mChannelsPerFrame = 0;
        current.layout.clear();
        current.outputs[0].rate = 0.0;
        current.outputs[0].streams = None;
        current.outputs[1].streams.as_mut().unwrap()[0].physical_format = None;
        assert_eq!(current.difference(&started), None);
    }

    #[test]
    fn formats_can_change_with_the_same_defaults_and_aggregate_rate() {
        let started = tap_formats();
        assert_eq!(started.difference(&started), None);
        let changed = Some(DeviceChangeReason::StreamFormatChanged);
        let mut current = started.clone();
        current.format.mSampleRate = 24_000.0;
        assert_eq!(current.difference(&started), changed);
        current = started.clone();
        current.format.mFormatFlags |= objc2_core_audio_types::kAudioFormatFlagIsNonInterleaved;
        assert_eq!(current.difference(&started), changed);
        current = started.clone();
        current.layout = vec![1, 1, 1];
        assert_eq!(current.difference(&started), changed);
        for index in 0..2 {
            current = started.clone();
            current.outputs[index].rate = 24_000.0;
            assert_eq!(
                current.difference(&started),
                Some(DeviceChangeReason::SampleRateChanged)
            );
            current = started.clone();
            current.outputs[index].streams.as_mut().unwrap()[0]
                .physical_format
                .as_mut()
                .unwrap()
                .mChannelsPerFrame = 1;
            assert_eq!(current.difference(&started), changed);
            current = started.clone();
            current.outputs[index].streams.as_mut().unwrap()[0]
                .virtual_format
                .as_mut()
                .unwrap()
                .mSampleRate = 44_100.0;
            assert_eq!(current.difference(&started), changed);
            current = started.clone();
            current.outputs[index].streams.as_mut().unwrap()[0].id = 8;
            assert_eq!(current.difference(&started), changed);
        }
    }

    /// At the stop, the missed frames are read against where the delivered
    /// audio ends, the callback in flight aside.
    #[test]
    fn the_stop_reads_the_device_time_at_the_input_time() {
        let mut clock = CycleClock::new(48_000.0);
        clock.advance(10_000, 512);
        clock.advance(10_512, 512);
        let lag = 1_100.0;
        assert!(missed_at_stop(clock, lag, None).is_none(), "no reading");
        assert!(
            missed_at_stop(clock, lag, Some(10_512.0 + lag + 512.0)).is_none(),
            "on time"
        );
        assert_eq!(
            missed_at_stop(clock, lag, Some(10_512.0 + lag + 28_800.0)).fill,
            28_800 - 1_024,
            "0.6 s on, less the callback delivered and the one in flight"
        );
        assert!(
            missed_at_stop(clock, 1e9, Some(5.0)).is_none(),
            "a reading before the first input time"
        );
    }

    /// Runs the watch loop on its own thread; every judgement goes to the
    /// returned receiver.
    fn watching(
        recheck: Option<Duration>,
    ) -> (
        Arc<Watcher>,
        JoinHandle<()>,
        std::sync::mpsc::Receiver<Judged>,
    ) {
        let watcher = Arc::new(Watcher {
            state: Mutex::new(WatchState::default()),
            condvar: Condvar::new(),
        });
        let (judged, judgements) = channel();
        let thread = {
            let watcher = Arc::clone(&watcher);
            std::thread::spawn(move || {
                LiveCaptureBackend::watch(&watcher, recheck, |judgement| {
                    let _ = judged.send(judgement);
                });
            })
        };
        (watcher, thread, judgements)
    }

    fn stop(watcher: &Watcher, thread: JoinHandle<()>) {
        watcher.lock().stop = true;
        watcher.condvar.notify_all();
        thread.join().unwrap();
    }

    /// A capture on the fallback judges the devices again with no
    /// notification; one on the device it asked for waits for one.
    #[test]
    fn only_a_capture_on_the_fallback_rechecks_without_a_notification() {
        let (watcher, thread, judgements) = watching(Some(Duration::from_millis(50)));
        assert_eq!(judgements.recv_timeout(WAIT), Ok(Judged::Recheck));
        assert_eq!(judgements.recv_timeout(WAIT), Ok(Judged::Recheck));
        stop(&watcher, thread);

        let (watcher, thread, judgements) = watching(None);
        assert!(judgements.recv_timeout(Duration::from_millis(300)).is_err());
        watcher.lock().pending = Some((kAudioHardwarePropertyDevices, Instant::now()));
        watcher.condvar.notify_all();
        assert_eq!(
            judgements.recv_timeout(WAIT),
            Ok(Judged::Notification(kAudioHardwarePropertyDevices))
        );
        stop(&watcher, thread);
    }

    /// A rate that settled before the rate listener was registered is
    /// reported; an unchanged rate raises nothing.
    #[test]
    fn a_rate_that_settled_before_its_listener_is_judged_as_a_change() {
        assert_eq!(
            LiveCaptureBackend::late_rate_notification(44_100.0, 44_100.0),
            None
        );
        let selector = LiveCaptureBackend::late_rate_notification(44_100.0, 48_000.0);
        assert_eq!(selector, Some(kAudioDevicePropertyNominalSampleRate));

        let (watcher, thread, judgements) = watching(None);
        watcher.notify(selector.unwrap());
        let judged = judgements.recv_timeout(WAIT).unwrap();
        assert_eq!(
            judged,
            Judged::Notification(kAudioDevicePropertyNominalSampleRate)
        );
        stop(&watcher, thread);

        let baseline = DeviceSnapshot {
            output_uid: Some("speakers".into()),
            default_output_uid: Some("speakers".into()),
            input_uid: Some("built-in".into()),
            output_alive: true,
            input_alive: true,
            sample_rate: 44_100.0,
        };
        let relocked = DeviceSnapshot {
            sample_rate: 48_000.0,
            ..baseline.clone()
        };
        assert_eq!(
            LiveCaptureBackend::judgement(judged, &relocked, &baseline),
            Some(DeviceChangeReason::SampleRateChanged)
        );
    }

    /// A system output that switched before its listener was registered is
    /// reported; the same device raises nothing.
    #[test]
    fn a_system_output_that_switched_before_its_listener_is_judged_as_a_change() {
        assert_eq!(
            LiveCaptureBackend::late_output_notification("speakers", Some("speakers")),
            None
        );
        let selector = LiveCaptureBackend::late_output_notification("speakers", Some("headset"));
        assert_eq!(
            selector,
            Some(kAudioHardwarePropertyDefaultSystemOutputDevice)
        );
        assert_eq!(
            LiveCaptureBackend::late_output_notification("speakers", None),
            selector,
            "none resolving is judged too"
        );

        let (watcher, thread, judgements) = watching(None);
        watcher.notify(selector.unwrap());
        let judged = judgements.recv_timeout(WAIT).unwrap();
        assert_eq!(
            judged,
            Judged::Notification(kAudioHardwarePropertyDefaultSystemOutputDevice)
        );
        stop(&watcher, thread);

        let baseline = DeviceSnapshot {
            output_uid: Some("speakers".into()),
            default_output_uid: Some("speakers".into()),
            input_uid: Some("built-in".into()),
            output_alive: true,
            input_alive: true,
            sample_rate: 48_000.0,
        };
        let switched = DeviceSnapshot {
            output_uid: Some("headset".into()),
            ..baseline.clone()
        };
        assert_eq!(
            LiveCaptureBackend::judgement(judged, &switched, &baseline),
            Some(DeviceChangeReason::DefaultOutputChanged)
        );
        assert_eq!(
            LiveCaptureBackend::judgement(judged, &baseline, &baseline),
            None
        );
    }

    /// A microphone beside a headset at half its rate has its latency
    /// halved into the stream's frames.
    #[test]
    fn a_microphone_on_its_own_clock_has_its_latency_rescaled() {
        assert_eq!(
            LiveCaptureBackend::mic_latency_frames(481, false, 48_000.0, 24_000.0),
            240
        );
        assert_eq!(
            LiveCaptureBackend::mic_latency_frames(481, true, 48_000.0, 24_000.0),
            481
        );
        assert_eq!(
            LiveCaptureBackend::mic_latency_frames(481, false, 0.0, 24_000.0),
            481
        );
    }

    /// The silent output IOProc zeroes the output list it is handed and
    /// returns 0.
    #[test]
    fn the_silent_output_writes_only_zeros() {
        use objc2_core_audio_types::AudioBuffer;

        let mut samples = vec![0.75f32; 1_024];
        let list = |data: *mut f32, floats: u32| AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: 2,
                mDataByteSize: floats * 4,
                mData: data.cast(),
            }],
        };
        let mut output = list(samples.as_mut_ptr(), 1_024);
        let mut input = list(std::ptr::null_mut(), 0);
        // SAFETY: an all-zero `AudioTimeStamp` is a valid, unset stamp.
        let mut time: AudioTimeStamp = unsafe { std::mem::zeroed() };
        let time = NonNull::from(&mut time);
        // SAFETY: the output's one buffer points at a vector of
        // `mDataByteSize` bytes that outlives the call; the input has none.
        let status = unsafe {
            silent_io_proc(
                0,
                time,
                NonNull::from(&mut input),
                time,
                NonNull::from(&mut output),
                time,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(status, 0);
        assert!(samples.iter().all(|s| s.to_bits() == 0), "zeroed in full");
    }

    /// A notification reports the first difference; a re-check only
    /// another microphone. A restart of the audio service is a change.
    #[test]
    fn a_recheck_reports_another_microphone_alone() {
        let baseline = DeviceSnapshot {
            output_uid: Some("speakers".into()),
            default_output_uid: Some("speakers".into()),
            input_uid: Some("built-in".into()),
            output_alive: true,
            input_alive: true,
            sample_rate: 48_000.0,
        };
        let back = DeviceSnapshot {
            input_uid: Some("usb-microphone".into()),
            ..baseline.clone()
        };
        let misread = DeviceSnapshot {
            default_output_uid: None,
            sample_rate: 0.0,
            ..baseline.clone()
        };
        let unresolved = DeviceSnapshot {
            input_uid: None,
            ..baseline.clone()
        };
        let notified = Judged::Notification(kAudioHardwarePropertyDevices);
        let table = [
            (notified, &baseline, None),
            (
                notified,
                &back,
                Some(DeviceChangeReason::DefaultInputChanged),
            ),
            (
                notified,
                &misread,
                Some(DeviceChangeReason::DefaultOutputChanged),
            ),
            (Judged::Recheck, &baseline, None),
            (
                Judged::Recheck,
                &back,
                Some(DeviceChangeReason::DefaultInputChanged),
            ),
            (Judged::Recheck, &misread, None),
            (Judged::Recheck, &unresolved, None),
            (
                Judged::Notification(kAudioHardwarePropertyServiceRestarted),
                &baseline,
                Some(DeviceChangeReason::AudioServiceRestarted),
            ),
        ];
        for (judged, resolved, reported) in table {
            assert_eq!(
                LiveCaptureBackend::judgement(judged, resolved, &baseline),
                reported,
                "{judged:?} of {resolved:?}"
            );
        }
    }
}
