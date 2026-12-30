# System lane health, and noise that becomes text

## Problem

In one 36-minute call on macOS (0.11.0-rc.4) the system lane carried the
far end's speech for about 24 s, then only broadband noise: bursts of
hiss, 0.27 s long at the median, with quiet gaps, about a quarter of the
time above -55 dBFS, at a median of -39 dBFS when loud. That is 13 to 17 dB
under a healthy far end. Nobody noticed until afterwards. Transcribing a
copy of the file again with the rc.8 CLI gave the same result, and an
earlier call with the same person transcribed fine, so the engine is not
the cause. The capture fault itself is still unexplained.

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
   measures each 30 ms frame's RMS and its spectral flatness, estimated
   from an order-12 linear predictor (Levinson–Durbin, no FFT). A frame cut
   into the processing thread's 10 ms slices measures the same as the
   frame whole: the analysis keeps the last 12 samples across slices.
   `realtime::lane_health::LaneHealth` runs on the processing thread, with
   no allocation and no lock, over the last 19.8 s in 1 s blocks. A frame
   is *loud* at -55 dBFS or more, and *flat* when loud with a flatness
   above 0.01. The lane is noisy when at least 10 % of the window's frames
   are loud (2 s of 20, so a click in a silent lane is not judged) and at
   least 70 % of the loud frames are flat. Silence and a call app's comfort
   noise sit below the floor, so they never count. When the lane is noisy,
   the session's watch thread restarts the capture once
   (`DeviceChangeReason::SystemLaneNoise`). If the lane is still noisy one
   window after the restart, it sends `CaptureNotice::SystemLaneNoisy`
   once. The recorder shows that as a non-blocking warning in the status
   (`RecorderStatus.warning`, a string the bridge already carries, so no
   bridge or fixture change), until the user dismisses it or the
   recording stops. The check runs
   over watched backends: macOS, Linux, and Windows when the microphone
   drives the capture.

   The first version judged each frame "structured" (flatness under 0.05
   or pitch periodicity of 0.5 or more) and needed 97 % of the window loud
   above -50 dBFS and not structured. On the real incident it never
   fired: its best window reached 16 % (25 % with the floor at -90 dBFS),
   because the noise comes in bursts with gaps, and most of its loud frames
   passed for structured. The real noise's loud frames have a median
   flatness of 0.036 at 48 kHz, under 0.05, and a healthy far end's 0.002
   to 0.004. Periodicity is gone with that classifier.

3. **No voice gate in front of the decoder.** The first version skipped
   decoding a span with fewer than four structured frames. On the real
   incident it removed 1 of 153 noise words, and it changed nothing on the
   healthy calls, so it is removed. A flatness gate per span was measured
   in its place, and it does not separate cleanly on every lane, see below.
   The incident's text is not removed from the transcript; the restart and
   the warning are what this change does about it.

## Measurements

All on copies of real recordings on one Mac, CoreML parakeet v3, the
48 kHz system lane of `recording.caf` for the health check and the 16 kHz
lanes for the decoder. No meeting content is recorded here. The healthy
set is 13 system lanes and 10 mic lanes from November and December 2026:
German, English, and mixed German and English calls; far ends with a
quiet voice (median -30 dBFS when loud), with a steady background (its
quietest tenth at -62 dBFS, against -84 to -94 dBFS on the others), and
with long silences (a 6-minute pause; one lane all but silent, one fully
silent). The mic lanes include the incident call's.

**Health check, flat share of the loud frames per 19.8 s window** (the
real `LaneHealth`, fed 10 ms frames; windows with under 10 % loud frames
are not judged):

| Lane | Highest flat share | Fires |
|---|---|---|
| Incident, from 24 s (the noise) | lowest 0.931 | restart at 49.5 s, warning at 72.3 s |
| German control | 0.173 | no |
| English, 15 min | 0.378 | no |
| English, 49 min | 0.405 | no |
| Mixed German and English | 0.291 | no |
| Quiet far end | 0.160 | no |
| Quiet far end, second | 0.183 | no |
| Steady background | 0.164 | no |
| Long silences | 0.243 | no |
| German, three more | 0.139, 0.127, 0.195 | no |
| All but silent; fully silent | not judged | no |

The incident's worst noise window is 0.931 against a healthy worst of
0.405, with the threshold at 0.7. Over the same frames the margin holds
for a floor from -50 to -65 dBFS and a window of 20 or 30 s; -55 dBFS keeps
comfort noise at -60 dBFS below it. Restarting at 49.5 s is 25 s after the
noise began.

Known limit: the rule asks whether the loud part of the lane is mostly
broadband. A far end over steady hiss louder than -55 dBFS meets it: real
speech from these calls with synthetic white or pink noise mixed in at
-46 or -56 dBFS reaches a share of 0.74 to 1.0 and would be warned about.
No real call app lane came near it; their noise suppression keeps the
pauses quiet. Flatness at 48 kHz also counts the band above the call
codec's, so system audio other than a call, such as a full-band video,
was not measured.

**A flatness gate per span, measured and not taken.** Per decoded span of
the 16 kHz lane, the share of frames above -55 dBFS with a flatness above
0.05:

| Spans that produced words | Lowest share | Highest share |
|---|---|---|
| Incident noise, system lane (26) | 0.86 | |
| Healthy system lanes (1,211) | | 0.49 |
| Healthy mic lanes (1,174) | | 1.00 |

On system lanes alone a threshold of 0.7 would drop all 26 noise spans and
no speech. On mic lanes 74 spans that produced real words reach 0.7 or
more, on 9 of 10 lanes, so the gate cannot sit in the `Transcriber` both
engines share, which does not know the lane. A gate for the system lane
only would need the lane through `SpeechEngine::transcribe`. It is left
for a follow-up.

**Transcripts.** With the voice gate removed, all 20 lanes transcribe as
rc.8 does, segment for segment (the first version differed on the
incident lane by one word). Short answers ("ja", "okay", "genau",
"mm-hmm", "yeah") are the same count on every lane.

## Tests

- `steno-core` `signal`: white and pink noise are flat at 48 kHz, a
  synthetic vowel is not; a frame added in slices measures the same as
  the frame whole; silence and short frames read as flat and quiet.
- `steno-audio` `lane_health`: steady noise is judged noisy once the window
  is full, not before. Bursts of noise at the incident's shape, 0.3 s on
  and 0.9 s silent at -40 and -50 dBFS, are noisy. Silence and comfort noise
  at -60 dBFS, steady or in bursts, never are; nor is one second of noise in
  a silent lane, a steady or spoken voice, or a voice with a third of its
  loud time noise. The verdict follows the window. The restart-then-warn
  state machine is tested on its own, and `tests/session.rs` checks restart
  then warning over the synthetic backend (white noise on its system lane,
  `SyntheticLane::noise`). A 1 kHz tone causes no restart. The processing
  thread's no-allocation test covers the check.
- `steno-services`: the warning stays until dismissed or the recording stops.
- Not run: the live macOS tap (restart, re-negotiation, the UI warning),
  the ONNX engine, and the FLEURS WER gate.
