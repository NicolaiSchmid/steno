# Rebuild Mac call capture when its streams change

Follow-up to decision 1 in `.plans/2026-12-30-system-lane-health.md`.

In a failed call, another recorder captured the far end cleanly. The mic
continued while the system lane changed on a 512-frame boundary. For
almost the entire remaining call, only the same 142 positions per block
ever carried nonzero samples. Chopping speech this way produces broadband
energy. A correctly sized float buffer carrying those gaps passes through
`crates/steno-audio/src/realtime/io_proc.rs` intact. A wrong stride alone
would silence the channel. The saved files cannot identify a device switch
or prove which part of the tap path introduced the gaps.

The output and the aggregate clock can be different devices. Their streams
and the tap can renegotiate while the defaults and aggregate rate stay put.
In `crates/steno-audio/src/capture/live/backend.rs`, watch both outputs,
the tap format and the aggregate input layout during call capture. Compare
with the layout and formats at start after listener registration and after
each settled notification burst. Reuse the session rebuild for a real
difference, leaving the audio callback and noise policy alone.

Test with synthetic formats, buffer lists and session changes. For hardware
verification, keep the recording input fixed, switch a headset into and
out of call mode during continuous playback, and check the reported changes,
resumption and system lane on both sides.
