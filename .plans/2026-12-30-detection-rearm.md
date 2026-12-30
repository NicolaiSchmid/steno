# Prompt again after a stop while the call app holds the microphone

## Problem

Meeting detection is edge-triggered: the detector reports "another app
opened the microphone" once, and the controller raises one prompt for it.
A call app that keeps the microphone open between two calls never makes a
second edge. In one dogfood case a call was recorded and stopped by hand,
the next call started about a minute later in the same app and ran for well
over an hour, and Steno neither prompted nor recorded it. The gap is in the
Rust controller on `main` (0.11.0-rc.8): after a recording ends nothing
looks at the microphone again until it is released and reopened, and a test
asserted exactly that (`the_prompt_records_the_call_and_a_stop_during_it_does_not_prompt_again`).

## Decision

A recording that ends (any stop reason, the manual Stop included) while
another app still holds the microphone arms one prompt
`REPROMPT_AFTER_STOP` = 60 s later. When it fires, it raises the usual
prompt for the app that holds the microphone, if detection is on, nothing
records, no prompt is up and the app still holds it.

The countdown is cancelled by any detector event (a release, or a fresh
opening that prompts on its own), by a recording starting, and by
detection being turned off or stopped.

Why this rule: it is the simplest one that catches the case above (the
next call started about a minute after the stop) and needs no new signal.
It does not prompt for the call the user just stopped, and a call app that
lets go when the call ends (the usual case) prompts nothing extra. The
cost is one prompt a minute after a stop in an app that keeps the
microphone open with no new call, or after a deliberate stop mid-call; it
times out on its own like any prompt.

A dismissed prompt behaves as today: the X ends it until the microphone is
released and opened again. Only a recording's end arms a prompt again, never
a dismissal or a timeout.

Not chosen: a new process holding the microphone (the case above was the
same app), calendar events (not wired into detection), or audio levels on
the call app (no such signal in the detector).

## Changes

- `crates/steno-services/src/detection.rs`: the controller remembers
  whether the recorder was busy at the last `recorder_changed`; on the
  busy-to-idle edge with `MeetingDetector::holder()` set it arms the
  countdown on the controller's clock. No change to the detector in
  `steno-audio`, so nothing platform-specific (Core Audio, PipeWire, WASAPI)
  changes.
- The Swift app is not changed: the shipping app is the Rust core and Tauri
  shell.

## Tests

In `crates/steno-services/src/detection/tests.rs`, through the real
`MeetingDetector` over a fake process list and a `ManualClock`:

- the microphone held throughout, the prompt's Record, a manual Stop: no
  prompt in the first 59.5 s, the prompt at 60 s; dismissing it keeps it
  down while the app holds the microphone; a release and a new opening
  prompts again;
- a release within the minute cancels the countdown and the next opening
  prompts once; a recording that ends with the microphone free arms nothing.
