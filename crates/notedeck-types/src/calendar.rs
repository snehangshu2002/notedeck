//! Google Calendar as the screens see and change it, and the pure parts of showing it: which
//! days an event is on, and how the overlapping events of a day sit beside each other. Every
//! date and minute here is local; the backend converts from the instants Google gives.

use serde::{Deserialize, Serialize};

use crate::{add_days, day_number};

pub const DAY_MINUTES: u32 = 24 * 60;
/// A shorter event takes this much room in a day column, so that its title can be read.
pub const MIN_BLOCK: u32 = 30;

/// An event as a cell or a block shows it: no more.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct CalEvent {
    pub calendar: String,
    pub id: String,
    /// "" for an event without a title, or one whose details can't be seen.
    pub title: String,
    /// Private, or only free/busy is shared: it shows as "Busy".
    pub busy: bool,
    /// The calendar's colour, `#rrggbb`.
    pub color: String,
    pub declined: bool,
    pub all_day: bool,
    pub start_day: String,
    /// Minutes after local midnight (0 for an all-day event).
    pub start_min: u32,
    /// An all-day event: its last day. A timed one: the day it ends.
    pub end_day: String,
    pub end_min: u32,
    /// A change of it is still to be sent.
    pub waiting: bool,
    /// That change needs the user: a question, or Google refused it.
    pub problem: bool,
}

impl CalEvent {
    /// Shown above the hour grid: all-day events, and timed ones of a day or longer.
    pub fn in_all_day_row(&self) -> bool {
        if self.all_day {
            return true;
        }
        let (Some(a), Some(b)) = (day_number(&self.start_day), day_number(&self.end_day)) else { return false };
        (b - a) * i64::from(DAY_MINUTES) + i64::from(self.end_min) - i64::from(self.start_min) >= i64::from(DAY_MINUTES)
    }

    /// The first and last day it is on. An end at midnight does not reach into that day.
    pub fn days(&self) -> (String, String) {
        let mut last = self.end_day.clone();
        if !self.all_day && self.end_min == 0 && self.end_day > self.start_day {
            last = add_days(&last, -1);
        }
        if last < self.start_day {
            last = self.start_day.clone();
        }
        (self.start_day.clone(), last)
    }

    pub fn on(&self, day: &str) -> bool {
        let (first, last) = self.days();
        first.as_str() <= day && day <= last.as_str()
    }

    /// The part of a timed event in the column of `day`.
    pub fn segment(&self, day: &str) -> Option<Segment> {
        if !self.on(day) {
            return None;
        }
        let start = if day == self.start_day { self.start_min } else { 0 };
        let end = if day == self.end_day { self.end_min } else { DAY_MINUTES };
        // On the night the clock is set back, an event can end "before" it starts.
        Some(Segment { start: start.min(DAY_MINUTES), end: end.clamp(start, DAY_MINUTES), from_before: day != self.start_day, goes_on: day < self.days().1.as_str() })
    }

    /// The order in a day: all-day and multi-day first, then by start.
    pub fn order(&self) -> (bool, &str, u32, std::cmp::Reverse<(&str, u32)>, &str, &str) {
        (!self.in_all_day_row(), &self.start_day, self.start_min, std::cmp::Reverse((&self.end_day, self.end_min)), &self.title, &self.id)
    }
}

/// Minutes of one day column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub start: u32,
    pub end: u32,
    /// It began on an earlier day.
    pub from_before: bool,
    /// It goes on the next day.
    pub goes_on: bool,
}

/// Where a block sits in its day column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub top: u32,
    /// At least `MIN_BLOCK`.
    pub height: u32,
    /// From `lane`, over `span` of the `lanes` side-by-side parts of the column.
    pub lane: u32,
    pub span: u32,
    pub lanes: u32,
}

/// Put the `(start, end)` minutes of one day beside each other where they overlap. Events that
/// overlap, directly or through others, share a number of lanes; each takes the first free one
/// and then widens into free lanes to its right. The result is in the order of `items`.
pub fn day_layout(items: &[(u32, u32)]) -> Vec<Place> {
    let block = |&(start, end): &(u32, u32)| {
        let height = end.saturating_sub(start).max(MIN_BLOCK);
        // A block at the very end of the day is moved up to stay inside it.
        let top = start.min(DAY_MINUTES - MIN_BLOCK);
        (top, height.min(DAY_MINUTES - top))
    };
    let mut out: Vec<Place> = items
        .iter()
        .map(|i| {
            let (top, height) = block(i);
            Place { top, height, lane: 0, span: 1, lanes: 1 }
        })
        .collect();
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| (out[i].top, std::cmp::Reverse(out[i].height), i));
    let mut cluster: Vec<usize> = Vec::new();
    // Where each lane of the cluster is free again.
    let mut lanes: Vec<u32> = Vec::new();
    let close = |cluster: &mut Vec<usize>, lanes: &mut Vec<u32>, out: &mut Vec<Place>| {
        let count = lanes.len() as u32;
        for &i in cluster.iter() {
            let me = out[i];
            let mut span = 1;
            while me.lane + span < count
                && !cluster.iter().any(|&j| {
                    let other = out[j];
                    other.lane == me.lane + span && other.top < me.top + me.height && me.top < other.top + other.height
                })
            {
                span += 1;
            }
            out[i].span = span;
            out[i].lanes = count;
        }
        cluster.clear();
        lanes.clear();
    };
    for i in order {
        let me = out[i];
        if !lanes.is_empty() && lanes.iter().all(|&free| free <= me.top) {
            close(&mut cluster, &mut lanes, &mut out);
        }
        let lane = match lanes.iter().position(|&free| free <= me.top) {
            Some(l) => l,
            None => {
                lanes.push(0);
                lanes.len() - 1
            }
        };
        lanes[lane] = me.top + me.height;
        out[i].lane = lane as u32;
        cluster.push(i);
    }
    close(&mut cluster, &mut lanes, &mut out);
    out
}

/// What `google_events` returns.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct EventList {
    pub events: Vec<CalEvent>,
    /// Some of the asked time is being fetched now.
    pub loading: bool,
    /// Some of the asked time is not stored (yet).
    pub missing: bool,
    /// There are more events than are sent to the screen.
    pub truncated: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GuestResponse {
    #[default]
    NeedsAction,
    Accepted,
    Tentative,
    Declined,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Guest {
    pub name: String,
    pub response: GuestResponse,
    pub organizer: bool,
}

/// What `google_event` returns, for the dialog of one event.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct EventDetail {
    pub event: CalEvent,
    /// The instants of a timed event, to say its time in its own zone.
    pub start_ts: i64,
    pub end_ts: i64,
    /// The event's own IANA time zone, or "".
    pub zone: String,
    pub place: String,
    pub calendar_name: String,
    pub guests: Vec<Guest>,
    /// There are more guests than listed.
    pub more_guests: bool,
    /// Plain text.
    pub description: String,
    /// `google_open_event` can open it in Google Calendar.
    pub can_open: bool,
    pub editable: bool,
    /// Why it can't be changed in NoteDeck ("" when it can).
    pub read_only: String,
    /// One occurrence of a repeating event.
    pub repeats: bool,
    /// Why Google refused the waiting change, or "".
    pub problem: String,
    /// What `google_event_delete` takes back for this occurrence: the event as these fields
    /// show it. "" when it can't be changed.
    pub seen: String,
    /// Other people are invited: ask whether Google emails them.
    pub ask_guests: bool,
}

/// Which part of a repeating event a change is about.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EventScope {
    /// This occurrence, or an event that does not repeat.
    #[default]
    This,
    /// The whole series.
    All,
}

/// What the event form holds. Dates are `YYYY-MM-DD`, times `HH:MM`, all on this computer's
/// clock; the end of an all-day event is its last day.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct EventForm {
    pub calendar: String,
    pub title: String,
    pub all_day: bool,
    pub start_date: String,
    pub start_time: String,
    pub end_date: String,
    pub end_time: String,
    pub place: String,
    /// Plain text.
    pub description: String,
}

/// What `google_event_form` returns: an event to change or delete, or the choices for a new one.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct EventDraft {
    pub form: EventForm,
    /// What was shown, to be handed back with the change. Not for the screen.
    pub seen: String,
    /// The calendars a new event can go into.
    pub calendars: Vec<CalendarInfo>,
    /// The description has formatting in Google, which editing it removes.
    pub formatted: bool,
    /// The description is too long to be edited here.
    pub description_locked: bool,
    /// Other people are invited: ask whether Google emails them.
    pub ask_guests: bool,
}

/// What `google_event_save` takes.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct EventSave {
    /// `None` makes a new event in `form.calendar`.
    pub id: Option<String>,
    pub calendar: String,
    pub scope: EventScope,
    pub seen: String,
    pub form: EventForm,
    /// The IANA time zone of this computer, for a new event.
    pub zone: String,
    /// Whether Google emails the guests; `None` when the user was not asked.
    pub notify: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct CalendarInfo {
    pub id: String,
    pub name: String,
    /// `#rrggbb`.
    pub color: String,
    pub primary: bool,
    pub shown: bool,
    /// Why its events could not be read the last time.
    pub error: Option<String>,
}

/// What `google_calendars` returns.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CalendarInfoList {
    pub calendars: Vec<CalendarInfo>,
    /// The list is still to be read from Google.
    pub loading: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(all_day: bool, start: (&str, u32), end: (&str, u32)) -> CalEvent {
        CalEvent { all_day, start_day: start.0.into(), start_min: start.1, end_day: end.0.into(), end_min: end.1, ..CalEvent::default() }
    }

    #[test]
    fn an_event_is_on_its_days_and_split_at_midnight() {
        let night = event(false, ("2026-12-31", 23 * 60), ("2027-01-01", 60));
        assert_eq!(night.days(), ("2026-12-31".to_string(), "2027-01-01".to_string()));
        assert!(!night.in_all_day_row());
        assert_eq!(night.segment("2026-12-31"), Some(Segment { start: 1380, end: 1440, from_before: false, goes_on: true }));
        assert_eq!(night.segment("2027-01-01"), Some(Segment { start: 0, end: 60, from_before: true, goes_on: false }));
        assert_eq!(night.segment("2027-01-02"), None);
        // Ending at midnight does not reach into the next day.
        let late = event(false, ("2026-12-31", 1380), ("2027-01-01", 0));
        assert_eq!(late.days().1, "2026-12-31");
        assert_eq!(late.segment("2027-01-01"), None);
        assert_eq!(late.segment("2026-12-31").unwrap().end, 1440);
        // All day: the last day is inclusive here.
        let trip = event(true, ("2026-12-21", 0), ("2026-12-23", 0));
        assert!(trip.in_all_day_row() && trip.on("2026-12-23") && !trip.on("2026-12-24") && !trip.on("2026-12-20"));
        // A day or longer is shown with the all-day events.
        assert!(event(false, ("2026-12-21", 600), ("2026-12-22", 600)).in_all_day_row());
        assert!(!event(false, ("2026-12-21", 600), ("2026-12-22", 599)).in_all_day_row());
        // The clock was set back while it ran.
        let fold = event(false, ("2026-11-01", 90), ("2026-11-01", 75));
        assert_eq!(fold.segment("2026-11-01"), Some(Segment { start: 90, end: 90, from_before: false, goes_on: false }));
        let zero = event(false, ("2026-12-22", 600), ("2026-12-22", 600));
        assert!(zero.on("2026-12-22") && zero.segment("2026-12-22").is_some());
    }

    /// No two blocks may cover each other, and none may leave the column.
    fn check(items: &[(u32, u32)]) -> Vec<Place> {
        let places = day_layout(items);
        assert_eq!(places.len(), items.len());
        for (i, a) in places.iter().enumerate() {
            assert!(a.lane + a.span <= a.lanes && a.height >= MIN_BLOCK && a.top + a.height <= DAY_MINUTES, "{a:?}");
            for b in &places[i + 1..] {
                let in_time = a.top < b.top + b.height && b.top < a.top + a.height;
                let across = |p: &Place| (f64::from(p.lane) / f64::from(p.lanes), f64::from(p.lane + p.span) / f64::from(p.lanes));
                let (x, y) = (across(a), across(b));
                assert!(!in_time || x.1 <= y.0 + 1e-9 || y.1 <= x.0 + 1e-9, "{a:?} covers {b:?}");
            }
        }
        places
    }

    #[test]
    fn overlapping_events_get_lanes_and_fill_free_room() {
        let alone = check(&[(600, 660)]);
        assert_eq!(alone[0], Place { top: 600, height: 60, lane: 0, span: 1, lanes: 1 });
        // Touching is not overlapping.
        assert!(check(&[(600, 660), (660, 720)]).iter().all(|p| p.lanes == 1));
        let two = check(&[(600, 700), (630, 720)]);
        assert_eq!((two[0].lane, two[1].lane, two[0].lanes), (0, 1, 2));
        // A long one beside a chain of short ones: two lanes, not four.
        let chain = check(&[(540, 1020), (540, 600), (600, 660), (660, 720)]);
        assert!(chain.iter().all(|p| p.lanes == 2));
        // The last one has both free lanes to its right.
        let wide = check(&[(0, 300), (0, 60), (0, 60), (120, 180)]);
        assert_eq!((wide[3].lane, wide[3].span, wide[3].lanes), (1, 2, 3));
        // Very short and zero-length events keep a readable height and don't cover each other.
        let tiny = check(&[(600, 600), (605, 610), (610, 615)]);
        assert!(tiny.iter().all(|p| p.lanes == 3 && p.height == MIN_BLOCK));
        let last = check(&[(1439, 1439), (1430, 1440)]);
        assert!(last.iter().all(|p| p.top == 1410 && p.lanes == 2));
        let many = check(&vec![(480, 540); 12]);
        assert!(many.iter().all(|p| p.lanes == 12 && p.span == 1));
        assert!(day_layout(&[]).is_empty());
    }
}
