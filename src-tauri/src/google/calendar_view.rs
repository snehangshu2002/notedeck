//! What the screens get of the stored events: local days and minutes, and no more of an event
//! than is shown.

use chrono::{Offset, TimeZone};
use notedeck_types::calendar::{CalEvent, CalendarInfo, EventDetail, EventList, Guest, GuestResponse};
use notedeck_types::{add_days, day_number};

use super::cal_queue::{Shown, EDIT};
use super::cal_store::{CalRow, EventRow};
use super::cal_write;
use super::calendar_api::{GAttendee, GReminder, GReminders};
use super::html_text;
use super::store::Store;
use crate::reminders::{self, Upcoming};

const FALLBACK_COLOR: &str = "#4f6bed";
const MAX_GUESTS: usize = 100;
/// Events sent to the screen at once.
const MAX_EVENTS: usize = 2000;

/// Seconds east of UTC at an instant: the zone of the computer, or a test's.
pub type Offsets<'a> = &'a dyn Fn(i64) -> i64;

pub fn local_offset(ts: i64) -> i64 {
    chrono::Local.timestamp_opt(ts, 0).single().map_or(0, |t| i64::from(t.offset().fix().local_minus_utc()))
}

/// The local date and the minutes after its midnight.
pub fn wall(ts: i64, offset: Offsets) -> (String, u32) {
    let local = ts + offset(ts);
    (add_days("1970-01-01", local.div_euclid(86_400)), (local.rem_euclid(86_400) / 60) as u32)
}

/// A colour from Google that can go into a style attribute.
fn color(c: &str) -> String {
    let hex = c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if hex { c.to_string() } else { FALLBACK_COLOR.to_string() }
}

/// An address that may be opened: HTTPS on a google.com host, without a user or a port.
pub fn web_link(link: &str) -> Option<String> {
    let url = reqwest::Url::parse(link).ok()?;
    let host = url.host_str()?;
    let google = host == "google.com" || host.ends_with(".google.com");
    let plain = url.username().is_empty() && url.password().is_none() && url.port().is_none();
    (url.scheme() == "https" && google && plain).then(|| url.into())
}

/// Its details can't be seen (only free/busy is shared, or it is somebody's private event).
fn busy(e: &EventRow, c: &CalRow) -> bool {
    let private = matches!(e.visibility.as_str(), "private" | "confidential");
    c.access == "freeBusyReader" || private && matches!(c.access.as_str(), "reader" | "writerWithoutPrivateAccess")
}

fn attendees(e: &EventRow) -> Vec<GAttendee> {
    serde_json::from_str(&e.attendees).unwrap_or_default()
}

pub fn item(e: &EventRow, c: &CalRow, offset: Offsets) -> CalEvent {
    let (start_day, start_min, end_day, end_min) = if e.all_day {
        // Google's end date is the first day after the event.
        let last = add_days(&e.end_date, -1).max(e.start_date.clone());
        (e.start_date.clone(), 0, last, 0)
    } else {
        let (start, end) = (wall(e.start_ts, offset), wall(e.end_ts, offset));
        (start.0, start.1, end.0, end.1)
    };
    let busy = busy(e, c);
    CalEvent {
        calendar: e.calendar.clone(),
        id: e.id.clone(),
        title: if busy { String::new() } else { e.title.split_whitespace().collect::<Vec<_>>().join(" ") },
        busy,
        color: color(&c.color),
        declined: attendees(e).iter().any(|a| a.is_self && a.response_status == "declined"),
        all_day: e.all_day,
        start_day,
        start_min,
        end_day,
        end_min,
        ..CalEvent::default()
    }
}

fn marked(shown: &Shown, c: &CalRow, offset: Offsets) -> CalEvent {
    CalEvent { waiting: shown.waiting, problem: shown.problem, ..item(&shown.row, c, offset) }
}

/// The events of the shown calendars, with the waiting changes, on the local days `from..=to`, in the order they are shown.
pub fn between(s: &Store, sub: &str, from: &str, to: &str, offset: Offsets) -> Result<Vec<CalEvent>, String> {
    let (Some(a), Some(b)) = (day_number(from), day_number(to)) else { return Err("Not a date".into()) };
    if b < a || b - a > 62 {
        return Err("Too long a time".into());
    }
    let calendars = s.calendars(sub)?;
    // Two days around, whatever the zone is.
    let instants = ((a - day_number("1970-01-01").unwrap_or(0) - 2) * 86_400, (b - day_number("1970-01-01").unwrap_or(0) + 3) * 86_400);
    let mut rows = s.events_around(sub, instants, (from, &add_days(to, 1)))?;
    let ops = s.ops(sub)?;
    // A change can move an event into these days from outside them.
    for o in ops.iter().filter(|o| o.kind == EDIT) {
        if !rows.iter().any(|r| r.calendar == o.calendar && r.id == o.event) {
            rows.extend(s.event(sub, &o.calendar, &o.event)?);
        }
    }
    let mut out: Vec<CalEvent> = super::cal_queue::overlay(rows, &ops)
        .iter()
        .filter_map(|e| Some(marked(e, calendars.iter().find(|c| c.shown && c.id == e.row.calendar)?, offset)))
        .filter(|e| {
            let (first, last) = e.days();
            first.as_str() <= to && last.as_str() >= from
        })
        .collect();
    out.sort_by(|x, y| x.order().cmp(&y.order()));
    Ok(out)
}

/// `between`, as much of it as goes to the screen.
pub fn list(s: &Store, sub: &str, from: &str, to: &str, offset: Offsets) -> Result<EventList, String> {
    let mut events = between(s, sub, from, to, offset)?;
    let truncated = events.len() > MAX_EVENTS;
    events.truncate(MAX_EVENTS);
    Ok(EventList { events, truncated, ..EventList::default() })
}

/// The signed-in account's address.
fn me(s: &Store) -> Result<String, String> {
    Ok(s.account()?.map(|a| a.email).unwrap_or_default())
}

/// The popup reminders of an event: its own, or the calendar's.
fn popups(e: &EventRow, c: &CalRow) -> Vec<i64> {
    // One made here and not sent yet gets the calendar's at Google.
    let own: GReminders = serde_json::from_str(&e.reminders).unwrap_or(GReminders { use_default: true, overrides: Vec::new() });
    let list: Vec<GReminder> = if own.use_default { serde_json::from_str(&c.reminders).unwrap_or_default() } else { own.overrides };
    list.into_iter().filter(|r| r.method == "popup").map(|r| r.minutes).collect()
}

/// The events that can be due for a reminder at `now`: of the shown calendars, with the waiting
/// changes, that have not ended and start within four weeks. Not declined or "Busy" ones.
pub fn upcoming(s: &Store, sub: &str, now: i64, offset: Offsets) -> Result<Vec<Upcoming>, String> {
    let calendars = s.calendars(sub)?;
    let today = wall(now, offset).0;
    let (from, to) = (add_days(&today, -1), add_days(&today, reminders::MAX_BEFORE / 1440 + 2));
    let mut rows = s.events_around(sub, (now - 86_400, now + reminders::MAX_BEFORE * 60 + 86_400), (&from, &to))?;
    let ops = s.ops(sub)?;
    for o in ops.iter().filter(|o| o.kind == EDIT) {
        if !rows.iter().any(|r| r.calendar == o.calendar && r.id == o.event) {
            rows.extend(s.event(sub, &o.calendar, &o.event)?);
        }
    }
    let me = me(s)?;
    let mut out = Vec::new();
    for shown in super::cal_queue::overlay(rows, &ops) {
        let e = shown.row;
        let Some(c) = calendars.iter().find(|c| c.shown && c.id == e.calendar) else { continue };
        let answer = attendees(&e).into_iter().find(|a| a.is_self).map(|a| a.response_status).unwrap_or_default();
        // An invitation not answered yet does not remind, unless the user organises it.
        let mine = e.unsent || e.organizer.eq_ignore_ascii_case(&me) || cal_write::organizes(&e.organizer, c, &me);
        let open = answer == "needsAction" && !mine;
        if answer == "declined" || open || busy(&e, c) || e.event_type == "workingLocation" {
            continue;
        }
        let (day, start, end) = if e.all_day {
            (e.start_date.clone(), reminders::midnight(&e.start_date, offset), reminders::midnight(&e.end_date, offset))
        } else {
            (wall(e.start_ts, offset).0, e.start_ts, e.end_ts)
        };
        let minutes = popups(&e, c);
        if minutes.is_empty() || end.max(start + 60) <= now {
            continue;
        }
        out.push(Upcoming { id: (sub.to_string(), e.calendar, e.id), title: e.title, place: e.place, all_day: e.all_day, day, start, end, minutes });
    }
    Ok(out)
}

fn response(status: &str) -> GuestResponse {
    match status {
        "accepted" => GuestResponse::Accepted,
        "tentative" => GuestResponse::Tentative,
        "declined" => GuestResponse::Declined,
        _ => GuestResponse::NeedsAction,
    }
}

pub fn detail(s: &Store, sub: &str, calendar: &str, id: &str, offset: Offsets) -> Result<Option<EventDetail>, String> {
    let Some(c) = s.calendars(sub)?.into_iter().find(|c| c.id == calendar && c.shown) else { return Ok(None) };
    let Some(shown) = s.shown_event(sub, calendar, id)? else { return Ok(None) };
    let event = marked(&shown, &c, offset);
    let e = shown.row;
    let read_only = cal_write::read_only(&e, &c, &me(s)?);
    let mut out = EventDetail {
        start_ts: e.start_ts,
        end_ts: e.end_ts,
        zone: e.zone.clone(),
        calendar_name: c.name.clone(),
        can_open: web_link(&e.html_link).is_some(),
        editable: read_only.is_none() && !event.busy,
        read_only: read_only.unwrap_or_default().to_string(),
        repeats: !e.recurring_id.is_empty(),
        problem: shown.why,
        event,
        ..EventDetail::default()
    };
    if out.event.busy {
        return Ok(Some(out));
    }
    if out.editable {
        out.seen = cal_write::seen_of(calendar, &e, s.event(sub, calendar, id)?.as_ref(), offset);
        out.ask_guests = !super::cal_queue::Snapshot::stored(&e).guests.is_empty();
    }
    let people: Vec<Guest> = attendees(&e)
        .into_iter()
        .filter(|a| !a.resource)
        .map(|a| Guest {
            name: if a.display_name.is_empty() { a.email } else { a.display_name },
            response: response(&a.response_status),
            organizer: a.organizer,
        })
        .filter(|g| !g.name.is_empty())
        .collect();
    out.more_guests = e.attendees_omitted || !e.guests_see || people.len() > MAX_GUESTS;
    out.guests = people.into_iter().take(MAX_GUESTS).collect();
    out.place = e.place;
    out.description = html_text::to_text(&e.description);
    Ok(Some(out))
}

pub fn calendar_list(s: &Store, sub: &str) -> Result<Vec<CalendarInfo>, String> {
    Ok(s.calendars(sub)?
        .into_iter()
        .map(|c| CalendarInfo {
            id: c.id,
            name: c.name,
            color: color(&c.color),
            primary: c.primary,
            shown: c.shown,
            error: Some(c.error).filter(|e| !e.is_empty()),
        })
        .collect())
}
