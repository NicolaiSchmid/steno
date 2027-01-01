# Calendar: name a recording after the right event

## Problem

`pick_event` (`crates/steno-core/src/model/calendar.rs`) took the most
recently started event still under way, and looked 15 minutes ahead only when
nothing was. Two wrong titles from real use:

1. A call at 13:30 took the title of an 08:00–16:00 block in a personal
   calendar: no one else invited, no video link.
2. A call starting at 13:30 took the previous meeting's title (13:00–13:30):
   the recording started 32 seconds before the hour, while the earlier
   meeting was still under way.

## Decision

`pick_event` considers only events that can be a call
(`CalendarEvent::can_be_a_call`): someone besides the calendar's owner is
invited, or the event has a video link; and the event lasts at most three
hours (`LONGEST_CALL`). Then:

- Handover: when an event under way ends within five minutes (`HANDOVER`)
  and another call-like event, not itself ending within five minutes, starts
  within five minutes of the recording's start (before or after), the
  recording is the starting one, even over a longer event still under way.
- Otherwise events under way win over events ahead; the 15-minute
  look-ahead stays. An event in its last minute (`LAST_MINUTE`) no longer
  counts as under way: replaying the real calendars showed the 13:30 call
  of case 2 was in no calendar, so the handover alone left the previous
  meeting's title on it. A recording started in a meeting's last minute
  gets no title rather than the wrong one.
- Within each group (handover, under way, ahead) an event with a video link
  comes first, then the earliest start (handover, ahead) or the latest
  (under way), then the smaller id.

An event without attendees or a link is dropped even when short: recordings
start on a detected call, and a personal block is the wrong title more often
than an in-person meeting nobody was invited to is the right one.

## Changes

- `steno-core`: `CalendarEvent.has_video_link`, `can_be_a_call`,
  `LONGEST_CALL`, `HANDOVER`, the new `pick_event`.
- `steno-macos`: `Event` also reads `URL`, `location` and `notes`.
- `steno-services`: `mentions_video_link` matches the common video services'
  hosts (Zoom, Meet, Teams, Webex, Whereby, Jitsi, FaceTime, GoTo), not
  followed by a letter or digit so links wrapped by mail scanners count, in
  those three fields; only the boolean leaves the calendar module. The text
  is never logged or stored.
- Swift: `Sources/StenoCore/Model/Calendar.swift` has the old rule, but no
  release builds the Swift app any more (`desktop-release.yml` ships the Tauri
  shell), so it stays unchanged.

## Tests

`cargo test -p steno-core calendar`: the two cases above with synthetic
events, a single meeting, back to back meetings at several distances from the
change, a day-long event, the three-hour edge, the video-link preference; each
row also with the events reversed. `steno-services` tests the link matcher.
