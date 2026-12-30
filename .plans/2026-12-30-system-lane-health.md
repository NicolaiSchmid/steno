# System lane health, and noise that becomes text

## Problem

In one 36-minute call on macOS (0.11.0-rc.4) the system lane carried the
far end's speech for about 24 s, then only broadband noise: spectral
flatness about 0.39 against about 0.08 on healthy calls, and 10 to 12 dB
quieter. Nobody noticed until afterwards. Transcribing a copy of the file
again with the rc.8 CLI gave the same result, and an earlier call with the
same person transcribed fine, so the engine is not the cause. The capture
fault itself is still unexplained.

The transcript then carried short English fillers and stray words for
the noise. Parakeet v3 runs without a language pin, which
is how German and English stay mixed, and the Mac engine's energy VAD
passes loud noise as speech.

## Decision

1. **No format bug found in the Mac system tap.** In
   `crates/steno-audio/src/capture/live/backend.rs`, the tap's format and
   the aggregate's buffer layout are read once, at `start`. Afterwards the
   capture watches the default devices, whether they are alive, the
   aggregate's nominal rate and service restarts, but not the tap's own
   format (`kAudioTapPropertyFormat`) or the clock master's rate. If the
   buffer list changes shape after start, `deliver` (`realtime/io_proc.rs`)
   writes silence, never a wrong read. No path was found that would turn a
   mismatch into broadband noise, so nothing changes in the backend. The
   restart below reads every format again, so it also covers a fault in
   re-negotiation, if that turns out to be the cause.

2. **A health check on the system lane.** `steno_core::signal::Analysis`
   measures each 30 ms frame in two ways. It estimates spectral flatness
   from an order-12 linear predictor (Levinson–Durbin, no FFT). It also
   measures pitch periodicity: the highest normalised autocorrelation at a
   period of 2.5 to 15 ms, at 8 kHz, after a high-pass at about 100 Hz. A
   frame counts as *structured* if it is clearly not flat (< 0.05) or
   clearly periodic (≥ 0.5). Flatness alone is not enough: with white noise
   10 dB under real speech, a third of 5 s speech windows had fewer than
   four frames that pass on flatness.
   `realtime::lane_health::LaneHealth` runs on the processing thread, with
   no allocation and no lock. It calls the lane noisy when, over the last
   19.8 s, at least 97 % of the frames were loud (above -50 dBFS) and not
   structured. Silence and a call app's comfort noise sit below the
   floor, so they never count. When the lane is noisy, the session's watch
   thread restarts the capture once (`DeviceChangeReason::SystemLaneNoise`).
   If the lane is still noisy one window after the restart, it sends
   `CaptureNotice::SystemLaneNoisy` once. The recorder shows that as a
   non-blocking warning in the status (`RecorderStatus.warning`, a string
   the bridge already carries, so no bridge or fixture change), until the
   user dismisses it. The check runs over watched backends: macOS, Linux,
   and Windows when the microphone drives the capture.

3. **A voice gate in front of the decoder.** `Transcriber`, which the
   ONNX and CoreML engines share, skips decoding any span with fewer than
   four structured frames (`pipeline::has_voice`), and counts each skipped
   span in `DecodeStats::voiceless`. The language stays unpinned.
   `PipelineConfig::decode_voiceless` turns the gate off. The merge's
   differential test turns it off, because its fake words are single
   frames of a constant. Dropping decoded tokens by confidence was the
   fallback. It is not needed, since the gate stops the noise before the
   decoder runs.

## Tests

- `steno-core` `signal`: white and pink noise are flat at 16 and 48 kHz;
  a synthetic vowel is structured, clean and under white or pink noise
  10 dB down; silence and short frames are not structured.
- `steno-audio` `lane_health`: steady noise is judged noisy once the window
  is full, not before. Silence, comfort noise at -60 dBFS, and a voice
  under noise 10 dB down never do. Speech now and then breaks the window
  up. The restart-then-warn state machine is tested on its own, and
  `tests/session.rs` checks restart then warning over the synthetic
  backend (white noise on its system lane, new `SyntheticLane::noise`). A
  1 kHz tone causes no restart. The processing thread's no-allocation
  test covers the check.
- `steno-speech` `pipeline`: noise and silence hold no voice. A 0.2 s "ja"
  at -50 dBFS holds one, in silence and over noise. A noise window never
  reaches the decoder. A short answer in noise does.
  `steno-services`: the warning stays until dismissed.
- Real speech: 71 minutes of FLEURS German were run through
  `has_voice` off-tree. Clean, not one 1 s window with speech was
  skipped. The 65 skipped 1 s windows were pauses, the loudest frame in
  any of them -43 dBFS. With white or pink noise mixed in 10 dB under the
  file's level, 0 of 698 speech windows of 5 s were skipped. Under the
  same noise, no 20 s window of speech reached the 97 % noisy share. The
  ONNX FLEURS WER gate (`tests/fleurs.rs`) was not run: it needs an
  installed model store, and it would only move where `has_voice` skips a
  span.
