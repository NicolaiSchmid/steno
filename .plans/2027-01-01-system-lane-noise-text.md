# Keep system-lane static out of transcripts

The capture health check can restart a broken tap, but previously recorded
static can still produce words. Follow up on the span measurements in
[the lane health plan](2026-12-30-system-lane-health.md).

Carry the lane on the decoded buffer from `crates/steno-pipeline` through
both speech engines and the sidecar. In `crates/steno-speech/src/pipeline.rs`,
skip a system span before decoding or recovery when at least 70% of its
30 ms frames above −55 dBFS have flatness over 0.05 at 16 kHz. Keep the
span in the partition so neighboring words retain their times. Mic, mixed
and unlabelled audio bypass the check. Language detection stays unchanged.

Test bursty noise, quiet gaps, short speech and lane selection with synthetic
audio. Compare local replays with the base revision, including short replies,
speech at noise boundaries and byte-for-byte mic output. A span dominated
by static can still hide a short reply. Check any lost speech before shipping.
