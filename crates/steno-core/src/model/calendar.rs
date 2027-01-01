//! The calendar events a recording can be named after, and the rule that
//! picks one.

use chrono::{DateTime, TimeDelta, Utc};

/// Someone invited to a [`CalendarEvent`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CalendarAttendee {
    /// The calendar's name for the person, or the email when it has none.
    pub name: String,
    pub email: Option<String>,
    /// The calendar's owner: the recording's "me", never a participant row.
    pub is_current_user: bool,
}

/// One timed event of a calendar day; all-day events are never listed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CalendarEvent {
    /// The calendar's identifier for the event, shared by a repeating event's
    /// occurrences.
    pub id: String,
    pub title: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub attendees: Vec<CalendarAttendee>,
    /// The event's link, location or notes hold a video call's link.
    pub has_video_link: bool,
}

impl CalendarEvent {
    /// Whether the event can be a call: someone besides the calendar's owner
    /// is invited, or it has a video link; and it lasts at most
    /// [`LONGEST_CALL`]. A day-long block in a personal calendar is neither.
    #[must_use]
    pub fn can_be_a_call(&self) -> bool {
        let invited = self.attendees.iter().any(|one| !one.is_current_user);
        (invited || self.has_video_link) && self.end - self.start <= LONGEST_CALL
    }
}

/// How far ahead [`pick_event`] looks for an event about to start, end
/// included.
pub const CALENDAR_LOOKAHEAD: TimeDelta = TimeDelta::minutes(15);

/// The longest event [`pick_event`] still takes for a call.
pub const LONGEST_CALL: TimeDelta = TimeDelta::hours(3);

/// How close to the recording's start one event has to end and the next
/// begin for [`pick_event`] to take the next one.
pub const HANDOVER: TimeDelta = TimeDelta::minutes(5);

/// An event under way with this little left no longer names a recording on
/// its own: a call starting in a meeting's last minute is the next one, even
/// when that one is in no calendar.
pub const LAST_MINUTE: TimeDelta = TimeDelta::minutes(1);

/// The event a recording starting at `now` most likely belongs to, among the
/// events that [can be a call](CalendarEvent::can_be_a_call):
///
/// 1. When an event under way ends within [`HANDOVER`], the earliest to
///    start of the events starting within [`HANDOVER`] of `now`, before or
///    after, that do not end within it themselves: the next meeting begins.
/// 2. Otherwise the most recently started event under way with more than
///    [`LAST_MINUTE`] left.
/// 3. Otherwise the soonest one starting within `lookahead`.
///
/// In each step an event with a video link comes first. Ties go to the
/// smaller `id`, so the order of `events` never matters.
#[must_use]
pub fn pick_event(
    events: &[CalendarEvent],
    now: DateTime<Utc>,
    lookahead: TimeDelta,
) -> Option<&CalendarEvent> {
    let calls = || events.iter().filter(|event| event.can_be_a_call());
    let ends_soon = |event: &CalendarEvent| event.end - now <= HANDOVER;
    let under_way = |event: &&CalendarEvent| event.start <= now && now < event.end;
    let video_first =
        |a: &&CalendarEvent, b: &&CalendarEvent| b.has_video_link.cmp(&a.has_video_link);
    let earliest = |a: &&CalendarEvent, b: &&CalendarEvent| {
        video_first(a, b)
            .then_with(|| a.start.cmp(&b.start))
            .then_with(|| a.id.cmp(&b.id))
    };
    let latest = |a: &&CalendarEvent, b: &&CalendarEvent| {
        video_first(a, b)
            .then_with(|| b.start.cmp(&a.start))
            .then_with(|| a.id.cmp(&b.id))
    };
    let handover = if calls().filter(under_way).any(ends_soon) {
        calls()
            .filter(|event| (event.start - now).abs() <= HANDOVER && !ends_soon(event))
            .min_by(earliest)
    } else {
        None
    };
    handover
        .or_else(|| {
            calls()
                .filter(under_way)
                .filter(|event| event.end - now > LAST_MINUTE)
                .min_by(latest)
        })
        .or_else(|| {
            calls()
                .filter(|event| event.start > now && event.start - now <= lookahead)
                .min_by(earliest)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_790_413_200, 0).unwrap()
    }

    fn ada() -> CalendarAttendee {
        CalendarAttendee {
            name: "Ada".to_owned(),
            email: Some("ada@example.com".to_owned()),
            is_current_user: false,
        }
    }

    fn me() -> CalendarAttendee {
        CalendarAttendee {
            name: "Me".to_owned(),
            email: None,
            is_current_user: true,
        }
    }

    /// An event with someone invited and no video link.
    fn event(id: &str, start: i64, end: i64) -> CalendarEvent {
        CalendarEvent {
            id: id.to_owned(),
            title: format!("Title of {id}"),
            start: now() + TimeDelta::seconds(start),
            end: now() + TimeDelta::seconds(end),
            attendees: vec![me(), ada()],
            has_video_link: false,
        }
    }

    /// An event with nobody else invited and no video link.
    fn alone(id: &str, start: i64, end: i64) -> CalendarEvent {
        CalendarEvent {
            attendees: vec![me()],
            ..event(id, start, end)
        }
    }

    /// An event with a video link and nobody else invited.
    fn video(id: &str, start: i64, end: i64) -> CalendarEvent {
        CalendarEvent {
            attendees: Vec::new(),
            has_video_link: true,
            ..event(id, start, end)
        }
    }

    const MINUTE: i64 = 60;
    const HOUR: i64 = 3600;

    fn picked(events: &[CalendarEvent], lookahead: TimeDelta) -> Option<&str> {
        pick_event(events, now(), lookahead).map(|event| event.id.as_str())
    }

    /// One row per expectation, each also with the events reversed.
    #[test]
    fn under_way_comes_first_then_the_look_ahead() {
        let default = CALENDAR_LOOKAHEAD;
        let rows: Vec<Row> = vec![
            (
                "an event under way wins over a later one",
                vec![event("later", 600, 1200), event("current", -600, 600)],
                default,
                Some("current"),
            ),
            (
                "of two under way, the one that started last",
                vec![event("long", -3600, 3600), event("short", -300, 300)],
                default,
                Some("short"),
            ),
            (
                "else the next within fifteen minutes",
                vec![
                    event("far", 2000, 2600),
                    event("soon", 500, 1100),
                    event("past", -1200, -600),
                ],
                default,
                Some("soon"),
            ),
            (
                "nothing starts within a shorter look ahead",
                vec![event("far", 2000, 2600), event("soon", 500, 1100)],
                TimeDelta::seconds(400),
                None,
            ),
            (
                "a longer look ahead still takes the soonest",
                vec![event("far", 2000, 2600), event("soon", 500, 1100)],
                TimeDelta::seconds(2000),
                Some("soon"),
            ),
            (
                "an event that ended at now does not match",
                vec![event("past", -1200, 0)],
                default,
                None,
            ),
            ("no events, no match", vec![], default, None),
            (
                "an event that starts at now is under way",
                vec![event("starts", 0, 600), event("soon", 60, 600)],
                default,
                Some("starts"),
            ),
            (
                "an event 14:59 out counts",
                vec![event("soon", 899, 1200)],
                default,
                Some("soon"),
            ),
            (
                "an event exactly fifteen minutes out still counts",
                vec![event("edge", 900, 1200)],
                default,
                Some("edge"),
            ),
            (
                "one 15:01 out does not",
                vec![event("late", 901, 1200)],
                default,
                None,
            ),
            (
                "a tie under way goes to the smaller id",
                vec![event("b", 0, 600), event("a", 0, 600)],
                default,
                Some("a"),
            ),
            (
                "a tie ahead goes to the smaller id",
                vec![event("d", 300, 600), event("c", 300, 600)],
                default,
                Some("c"),
            ),
        ];
        check(rows);
    }

    /// Events that cannot be a call are never picked.
    #[test]
    fn only_an_event_that_can_be_a_call_names_a_recording() {
        let default = CALENDAR_LOOKAHEAD;
        let rows: Vec<Row> = vec![
            (
                "a single meeting under way",
                vec![event("meeting", -10 * MINUTE, 20 * MINUTE)],
                default,
                Some("meeting"),
            ),
            (
                "a single meeting in its last minutes, nothing after",
                vec![event("meeting", -28 * MINUTE, 2 * MINUTE)],
                default,
                Some("meeting"),
            ),
            (
                // A recording at 13:30 inside an 08:00-16:00 personal block.
                "a long block alone in the calendar is no call",
                vec![alone("block", -330 * MINUTE, 150 * MINUTE)],
                default,
                None,
            ),
            (
                "a long block gives way to a call inside it",
                vec![
                    alone("block", -330 * MINUTE, 150 * MINUTE),
                    event("call", 0, 30 * MINUTE),
                ],
                default,
                Some("call"),
            ),
            (
                "a block started later than a call does not win it",
                vec![
                    event("call", -20 * MINUTE, 10 * MINUTE),
                    alone("block", -5 * MINUTE, 55 * MINUTE),
                ],
                default,
                Some("call"),
            ),
            (
                "a long event is no call even with someone invited",
                vec![event("offsite", -4 * HOUR, HOUR)],
                default,
                None,
            ),
            (
                "three hours exactly can still be a call",
                vec![event("workshop", -HOUR, 2 * HOUR)],
                default,
                Some("workshop"),
            ),
            (
                "an all-day event is no call",
                vec![event("holiday", -13 * HOUR, 11 * HOUR)],
                default,
                None,
            ),
            (
                "a video link alone makes a call",
                vec![video("link", -MINUTE, 30 * MINUTE)],
                default,
                Some("link"),
            ),
        ];
        check(rows);
    }

    /// A meeting ending gives way to the next starting.
    #[test]
    fn a_meeting_ending_hands_over_to_the_next() {
        let default = CALENDAR_LOOKAHEAD;
        let rows: Vec<Row> = vec![
            (
                // 32 s before the hour: the 13:00-13:30 meeting still runs,
                // the 13:30 call is the one starting.
                "a meeting ending as the next begins hands over",
                vec![
                    event("previous", -(29 * MINUTE + 28), 32),
                    event("next", 32, 30 * MINUTE + 32),
                ],
                default,
                Some("next"),
            ),
            (
                // The same, with the 13:30 call in no calendar: no title beats
                // the previous meeting's.
                "a meeting in its last minute names no recording",
                vec![event("previous", -(29 * MINUTE + 28), 32)],
                default,
                None,
            ),
            (
                "a meeting with a bit more than a minute left still does",
                vec![event("previous", -(28 * MINUTE + 59), 61)],
                default,
                Some("previous"),
            ),
        ];
        check(rows);
    }

    /// Back to back meetings, at several distances from the change.
    #[test]
    fn back_to_back_meetings() {
        let default = CALENDAR_LOOKAHEAD;
        let rows: Vec<Row> = vec![
            (
                "back to back, a minute into the second",
                vec![
                    event("first", -31 * MINUTE, -MINUTE),
                    event("second", -MINUTE, 29 * MINUTE),
                ],
                default,
                Some("second"),
            ),
            (
                "back to back, ten minutes before the change",
                vec![
                    event("first", -20 * MINUTE, 10 * MINUTE),
                    event("second", 10 * MINUTE, 40 * MINUTE),
                ],
                default,
                Some("first"),
            ),
            (
                "the next one six minutes out leaves the current one",
                vec![
                    event("first", -26 * MINUTE, 4 * MINUTE),
                    event("second", 6 * MINUTE, 36 * MINUTE),
                ],
                default,
                Some("first"),
            ),
            (
                "the next one five minutes out takes over",
                vec![
                    event("first", -26 * MINUTE, 4 * MINUTE),
                    event("second", 5 * MINUTE, 35 * MINUTE),
                ],
                default,
                Some("second"),
            ),
            (
                "a meeting ending five minutes out hands over",
                vec![
                    event("first", -25 * MINUTE, 5 * MINUTE),
                    event("second", 5 * MINUTE, 35 * MINUTE),
                ],
                default,
                Some("second"),
            ),
            (
                "the next one wins over a longer meeting still under way",
                vec![
                    event("long", -30 * MINUTE, 90 * MINUTE),
                    event("previous", -(29 * MINUTE + 28), 32),
                    event("next", 32, 30 * MINUTE + 32),
                ],
                default,
                Some("next"),
            ),
            (
                "without a meeting ending, one under way beats the next",
                vec![
                    event("long", -30 * MINUTE, 90 * MINUTE),
                    event("next", 2 * MINUTE, 32 * MINUTE),
                ],
                default,
                Some("long"),
            ),
            (
                "a short meeting ending does not hand over to itself",
                vec![
                    event("short", -4 * MINUTE, MINUTE),
                    event("next", MINUTE, 31 * MINUTE),
                ],
                default,
                Some("next"),
            ),
            (
                "of two starting around the change, the earlier",
                vec![
                    event("previous", -28 * MINUTE, 2 * MINUTE),
                    event("early", -2 * MINUTE, 28 * MINUTE),
                    event("late", 3 * MINUTE, 33 * MINUTE),
                ],
                default,
                Some("early"),
            ),
            (
                "a block with nobody invited does not take over",
                vec![
                    event("meeting", -28 * MINUTE, 2 * MINUTE),
                    alone("focus", 2 * MINUTE, 62 * MINUTE),
                ],
                default,
                Some("meeting"),
            ),
        ];
        check(rows);
    }

    /// In each group an event with a video link comes first.
    #[test]
    fn a_video_link_comes_first() {
        let default = CALENDAR_LOOKAHEAD;
        let rows: Vec<Row> = vec![
            (
                "under way, a video link wins over a later start",
                vec![
                    video("call", -20 * MINUTE, 40 * MINUTE),
                    event("in person", -5 * MINUTE, 25 * MINUTE),
                ],
                default,
                Some("call"),
            ),
            (
                "ahead, a video link wins over a sooner start",
                vec![
                    event("in person", 2 * MINUTE, 30 * MINUTE),
                    video("call", 10 * MINUTE, 40 * MINUTE),
                ],
                default,
                Some("call"),
            ),
            (
                "a meeting under way wins over a video call ahead",
                vec![
                    event("in person", -10 * MINUTE, 20 * MINUTE),
                    video("call", 10 * MINUTE, 40 * MINUTE),
                ],
                default,
                Some("in person"),
            ),
        ];
        check(rows);
    }

    type Row = (
        &'static str,
        Vec<CalendarEvent>,
        TimeDelta,
        Option<&'static str>,
    );

    /// Each row's pick, also with the events reversed.
    fn check(rows: Vec<Row>) {
        for (what, events, lookahead, expected) in rows {
            assert_eq!(picked(&events, lookahead), expected, "{what}");
            let reversed: Vec<CalendarEvent> = events.into_iter().rev().collect();
            assert_eq!(picked(&reversed, lookahead), expected, "{what}, reversed");
        }
    }

    /// The event itself comes back, with its title and attendees.
    #[test]
    fn the_picked_event_carries_its_title_and_attendees() {
        let current = event("current", -60, 600);
        let events = vec![event("later", 600, 1200), current.clone()];
        assert_eq!(
            pick_event(&events, now(), CALENDAR_LOOKAHEAD),
            Some(&current)
        );
    }
}
