# The desktop app keeps a log file

## Problem

The desktop shell logs to stderr from `warn` up only
(`crates/steno-services/src/logs.rs`). Opened from the Finder or at login,
nobody reads its stderr, so it leaves no log at all. When a call went
unrecorded, or system audio went bad mid-call, nothing showed why: whether
the microphone was seen, whether a prompt was shown and answered, which
format the capture ran in, or how the recording ended.

## Decision

- The shell adds a second output: `steno.log` in the platform log folder
  (`StenoPaths::log_directory`): `~/Library/Logs/Steno` on macOS, where
  Console lists it, else `Logs` under the support directory. Stderr keeps
  its filter (`LOG_FILTER`, `RUST_LOG`); the file has its own,
  `LOG_FILE_FILTER`: `info` for every `steno*` target, `warn` for the rest,
  Convex off.
- Rotation by size, not by day: at 4 MB the file becomes `steno.1.log`, older
  files move up one, seven are kept, so the folder never passes about
  28 MB. A day's `info` lines are a few KB, so seven files hold weeks of
  history; daily files would keep only seven days and have no size bound.
- Written by its own writer thread on the same never-blocking queue as
  stderr (`spawn_writer`), so a slow disk never holds a logging thread up.
  No new dependency: `tracing-appender` rotates by time only and has its
  own writer thread; `tauri-plugin-log` starts only once Tauri builds,
  after the first lines.
- The CLI keeps `log_to_stderr` unchanged. The Swift app is not changed: the
  shipping Mac app is the Tauri shell.
- No "Reveal logs" menu item: it needs a new tray row and its wording;
  Console shows the folder on the Mac.

## Lines added, all at `info`

- Meeting detection (`crates/steno-services/src/detection.rs`): microphone
  opened (bundle id, pid) with what followed (prompt, passed to the
  recording, or why no prompt: detection off, a prompt already up),
  microphone released, prompt shown, dismissed, answered Record, timed out,
  taken down by a recording, detection turned on or off.
- Recording (`crates/steno-services/src/recorder.rs`): started (meeting id,
  mode), stops (meeting id, end reason kind, seconds), every capture notice
  (device change reason, restarts, resume), the calendar event picked by id
  only, at the start or after it, or none.
- Capture format (`crates/steno-audio/src/capture/session.rs`): at the start
  and after each rebuild, the sample rate, latencies, microphone name,
  whether it is the fallback, and each lane's channels.

## Privacy

Stated in the module doc of `logs.rs`: lines carry ids, durations, counts,
levels, formats, device and app names and error kinds; never transcript
text, a meeting or event title, an attendee's name or email, audio or a
secret. Existing warnings about local files name the file's path, which
holds the account's user name; that was already on stderr. The file stays
on the computer; no new network path.

## Tests

- `logs::tests::the_log_file_rotates_at_its_cap_and_keeps_a_bounded_number`:
  sizes and names after more than seven files' worth, and appending on a
  reopen.
- `tests/log_to_stderr.rs::the_log_file_keeps_stenos_info_lines`: a child
  process keeps a `steno*` `info` line in the file and not on stderr, drops a
  dependency's `info` and keeps its `warn`, no ANSI codes.
- `StenoPaths::log_directory` doc test.
