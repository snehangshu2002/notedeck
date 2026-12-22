//! The changes of events that are still to be sent (`cal_queue` in `sync.db`), and how they
//! are shown on top of the stored events. A change is kept until Google has it or the user
//! lets it go: reading events again (also after an expired token) never touches this table.
//!
//! A row is changed in place only while it was never sent (`tried`). Once a request for it may
//! have reached Google, a later change of the same event is a row of its own, so nothing is
//! lost whichever way the request went. `rev` counts the changes of a row: whoever sends it or
//! asks about it only writes back over the row it read.

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::cal_store::{when, EventRow};
use super::calendar_api::{GAttendee, GEvent};
use super::store::{err, Store};

pub(super) const SCHEMA: &str = "
CREATE TABLE cal_queue (
    n INTEGER PRIMARY KEY AUTOINCREMENT, sub TEXT NOT NULL, calendar TEXT NOT NULL,
    event TEXT NOT NULL, series TEXT NOT NULL, kind TEXT NOT NULL, data TEXT NOT NULL,
    rev INTEGER NOT NULL DEFAULT 0, tried INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT 'pending', ask TEXT NOT NULL DEFAULT '', problem TEXT NOT NULL DEFAULT '');
";

pub const CREATE: &str = "create";
pub const EDIT: &str = "edit";
pub const DELETE: &str = "delete";

pub const PENDING: &str = "pending";
/// The user has to decide (`ask`).
pub const ASK: &str = "ask";
/// Refused (`problem`): not sent again until the user changes it or says so.
pub const FAILED: &str = "failed";

/// When an event is. All-day: the dates, the end not included. Timed: the instants and zones.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Time {
    pub all_day: bool,
    pub start_ts: i64,
    pub end_ts: i64,
    pub start_date: String,
    pub end_date: String,
    pub start_zone: String,
    pub end_zone: String,
}

impl Time {
    /// The same time. A zone that is not said matches any.
    pub fn same(&self, other: &Time) -> bool {
        let zone = |a: &str, b: &str| a.is_empty() || b.is_empty() || a == b;
        self.all_day == other.all_day
            && if self.all_day {
                self.start_date == other.start_date && self.end_date == other.end_date
            } else {
                self.start_ts == other.start_ts
                    && self.end_ts == other.end_ts
                    && zone(&self.start_zone, &other.start_zone)
                    && zone(&self.end_zone, &other.end_zone)
            }
    }

    pub fn of(e: &GEvent) -> Time {
        let Some((all_day, start_ts, end_ts, start_date, end_date)) = when(e) else { return Time::default() };
        let zones = if all_day { (String::new(), String::new()) } else { (e.start.time_zone.clone(), e.end.time_zone.clone()) };
        Time { all_day, start_ts, end_ts, start_date: start_date.into(), end_date: end_date.into(), start_zone: zones.0, end_zone: zones.1 }
    }
}

/// What NoteDeck can change of an event (the text as Google has it), and what it looks at
/// before it does.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Snapshot {
    pub title: String,
    pub place: String,
    pub description: String,
    pub time: Time,
    /// The other people invited (their addresses); "*" for more than Google lists.
    pub guests: Vec<String>,
    /// Of a repeating event itself.
    pub recurrence: Vec<String>,
}

/// The guests who could be emailed.
pub fn other_guests(attendees: &[GAttendee], omitted: bool) -> Vec<String> {
    let mut out: Vec<String> = attendees.iter().filter(|a| !a.is_self && !a.resource).map(|a| a.email.to_lowercase()).collect();
    if omitted {
        out.push("*".into());
    }
    out.sort();
    out.dedup();
    out
}

impl Snapshot {
    pub fn of(e: &GEvent) -> Snapshot {
        Snapshot {
            title: e.summary.clone(),
            place: e.location.clone(),
            description: e.description.clone(),
            time: Time::of(e),
            guests: other_guests(&e.attendees, e.attendees_omitted),
            recurrence: e.recurrence.clone(),
        }
    }

    pub fn stored(e: &EventRow) -> Snapshot {
        let time = Time {
            all_day: e.all_day,
            start_ts: e.start_ts,
            end_ts: e.end_ts,
            start_date: e.start_date.clone(),
            end_date: e.end_date.clone(),
            start_zone: if e.all_day { String::new() } else { e.zone.clone() },
            end_zone: if e.all_day { String::new() } else { e.end_zone.clone() },
        };
        let attendees: Vec<GAttendee> = serde_json::from_str(&e.attendees).unwrap_or_default();
        Snapshot {
            title: e.title.clone(),
            place: e.place.clone(),
            description: e.description.clone(),
            time,
            guests: other_guests(&attendees, e.attendees_omitted),
            recurrence: Vec::new(),
        }
    }
}

/// One changed field: what the user saw, and what they want.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Change<T> {
    pub base: T,
    pub to: T,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Fields {
    pub title: Option<Change<String>>,
    pub place: Option<Change<String>>,
    pub description: Option<Change<String>>,
    /// Start, end, their zones and all-day or timed are one field.
    pub time: Option<Change<Time>>,
}

impl Fields {
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.place.is_none() && self.description.is_none() && self.time.is_none()
    }

    /// `snapshot` with these changes made.
    pub fn apply(&self, snapshot: &mut Snapshot) {
        for (change, to) in [(&self.title, &mut snapshot.title), (&self.place, &mut snapshot.place), (&self.description, &mut snapshot.description)] {
            if let Some(c) = change {
                to.clone_from(&c.to);
            }
        }
        if let Some(c) = &self.time {
            snapshot.time = c.to.clone();
        }
    }

    /// Add newer changes: what was first seen stays the base, the newest wish wins.
    pub fn fold(&mut self, newer: &Fields) {
        fn one<T: Clone>(old: &mut Option<Change<T>>, new: &Option<Change<T>>, same: impl Fn(&T, &T) -> bool) {
            let Some(new) = new else { return };
            let base = old.as_ref().map_or_else(|| new.base.clone(), |o| o.base.clone());
            // Changed back: there is nothing to send.
            *old = (!same(&base, &new.to)).then(|| Change { base, to: new.to.clone() });
        }
        one(&mut self.title, &newer.title, String::eq);
        one(&mut self.place, &newer.place, String::eq);
        one(&mut self.description, &newer.description, String::eq);
        one(&mut self.time, &newer.time, |a, b| a == b);
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Data {
    /// The whole series: `event` is its ID.
    pub all: bool,
    /// `event` is one occurrence of a series.
    pub instance: bool,
    pub fields: Fields,
    /// The event as the user saw it, with the changes (for a new event: what is made).
    pub shown: Snapshot,
    /// Deleting: the event as Google had it when the user saw it.
    pub google: Snapshot,
    /// `google` is the series itself; otherwise the occurrence that was looked at.
    pub exact: bool,
    /// Whether to email the guests; `None`: there were none.
    pub notify: Option<bool>,
    /// The guests there were when that was asked.
    pub asked: Vec<String>,
}

/// Why a change waits for the user.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Ask {
    /// `conflict`, `deleted`, `guests` or `changed` (an event to be deleted).
    pub kind: String,
    /// The event as Google had it then.
    pub theirs: Snapshot,
    /// The fields of a conflict.
    pub fields: Vec<String>,
    /// A deleted occurrence whose series still runs, perhaps at other times: it is not
    /// offered to be made again.
    pub moved: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Op {
    pub n: i64,
    pub calendar: String,
    /// The event, occurrence or series the change is made to.
    pub event: String,
    /// The series it belongs to, or "".
    pub series: String,
    pub kind: String,
    pub data: Data,
    pub rev: i64,
    /// A request may have reached Google.
    pub tried: bool,
    pub state: String,
    pub ask: Ask,
    pub problem: String,
}

impl Op {
    /// Changes of one series, or of one event, are sent in the order they were made.
    pub fn group(&self) -> (String, String) {
        let of = if self.series.is_empty() { &self.event } else { &self.series };
        (self.calendar.clone(), of.clone())
    }

    /// It is about this occurrence or event.
    pub fn touches(&self, calendar: &str, id: &str, recurring_id: &str) -> bool {
        self.calendar == calendar && (self.event == id || self.data.all && !recurring_id.is_empty() && self.event == recurring_id)
    }
}

const OP: &str = "SELECT n, calendar, event, series, kind, data, rev, tried, state, ask, problem FROM cal_queue";

fn op(r: &rusqlite::Row) -> rusqlite::Result<Op> {
    Ok(Op {
        n: r.get(0)?,
        calendar: r.get(1)?,
        event: r.get(2)?,
        series: r.get(3)?,
        kind: r.get(4)?,
        data: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        rev: r.get(6)?,
        tried: r.get(7)?,
        state: r.get(8)?,
        ask: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
        problem: r.get(10)?,
    })
}

fn json<T: Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| format!("Google data: {e}"))
}

impl Store {
    /// In the order they were made.
    pub fn ops(&self, sub: &str) -> Result<Vec<Op>, String> {
        let mut stmt = self.conn.prepare(&format!("{OP} WHERE sub = ?1 ORDER BY n")).map_err(err)?;
        let rows = stmt.query_map([sub], op).map_err(err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(err)
    }

    pub fn op(&self, sub: &str, n: i64) -> Result<Option<Op>, String> {
        self.conn.query_row(&format!("{OP} WHERE sub = ?1 AND n = ?2"), params![sub, n], op).optional().map_err(err)
    }

    pub fn add_op(&self, sub: &str, o: &Op) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO cal_queue (sub, calendar, event, series, kind, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![sub, o.calendar, o.event, o.series, o.kind, json(&o.data)?],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// Write `o` over the row it was read from; `false` if that changed meanwhile.
    /// `untried`: only while nothing was sent.
    pub fn save_op(&self, sub: &str, o: &Op, untried: bool) -> Result<bool, String> {
        let ask = if o.state == ASK { json(&o.ask)? } else { String::new() };
        let changed = self
            .conn
            .execute(
                "UPDATE cal_queue SET data = ?4, state = ?5, ask = ?6, problem = ?7, rev = rev + 1
                 WHERE sub = ?1 AND n = ?2 AND rev = ?3 AND (?8 = 0 OR tried = 0)",
                params![sub, o.n, o.rev, json(&o.data)?, o.state, ask, o.problem, untried],
            )
            .map_err(err)?;
        Ok(changed == 1)
    }

    /// Note that a request is about to be sent (`tried`), or that it did nothing; `false` if
    /// the row changed since it was read. What is being sent is not asked about any more.
    pub fn set_tried(&self, sub: &str, n: i64, rev: i64, tried: bool) -> Result<bool, String> {
        let changed = self
            .conn
            .execute(
                "UPDATE cal_queue SET tried = ?4, state = 'pending', ask = '' WHERE sub = ?1 AND n = ?2 AND rev = ?3",
                params![sub, n, rev, tried],
            )
            .map_err(err)?;
        Ok(changed == 1)
    }

    pub fn remove_op(&self, sub: &str, n: i64) -> Result<(), String> {
        self.conn.execute("DELETE FROM cal_queue WHERE sub = ?1 AND n = ?2", params![sub, n]).map(|_| ()).map_err(err)
    }

    fn remove_untried(&self, sub: &str, n: i64, rev: i64) -> Result<bool, String> {
        let gone = self
            .conn
            .execute("DELETE FROM cal_queue WHERE sub = ?1 AND n = ?2 AND rev = ?3 AND tried = 0", params![sub, n, rev])
            .map_err(err)?;
        Ok(gone == 1)
    }

    /// `work` in one transaction: all of it happens, or nothing.
    pub fn atomically<T>(&self, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate).map_err(err)?;
        let done = work()?;
        tx.commit().map_err(err)?;
        Ok(done)
    }

    /// The last answer about emails counts for everything of the same event that still waits.
    /// Between a series and its occurrences only a no is carried over: an earlier yes never
    /// outlives a later no, and a yes for one never sends what was answered with no for the
    /// other. A row that changes has a new revision, so what was asked about it is stale.
    pub fn set_email_answer(&self, sub: &str, of: &Op, email: bool, asked: &[String]) -> Result<(), String> {
        for mut o in self.ops(sub)? {
            let of_series = of.data.all && o.series == of.event || o.data.all && !of.series.is_empty() && o.event == of.series;
            let related = o.calendar == of.calendar && (o.event == of.event || !email && of_series);
            if !related || o.n == of.n || o.data.notify.is_none_or(|was| was == email) {
                continue;
            }
            o.data.notify = Some(email);
            o.data.asked.extend(asked.iter().cloned());
            o.data.asked.sort();
            o.data.asked.dedup();
            self.save_op(sub, &o, false)?;
        }
        Ok(())
    }

    /// A change of an event (or of the series) made by the user.
    pub fn queue_edit(&self, sub: &str, new: Op) -> Result<(), String> {
        self.atomically(|| {
            let deleted = |o: &Op| o.kind == DELETE && o.touches(&new.calendar, &new.event, &new.series);
            if self.ops(sub)?.iter().any(deleted) {
                return Err("That event is being deleted".into());
            }
            if new.data.fields.is_empty() {
                return Ok(());
            }
            if let Some(email) = new.data.notify {
                self.set_email_answer(sub, &new, email, &new.data.asked)?;
            }
            // Only into the latest change of its series, so that nothing changes places.
            let last = self.ops(sub)?.into_iter().rfind(|o| o.group() == new.group());
            if let Some(mut old) = last.filter(|o| !o.tried && o.event == new.event) {
                if old.kind == CREATE {
                    new.data.fields.apply(&mut old.data.shown);
                } else {
                    old.data.fields.fold(&new.data.fields);
                    old.data.shown = new.data.shown.clone();
                    if new.data.notify.is_some() {
                        old.data.notify = new.data.notify;
                        old.data.asked = new.data.asked.clone();
                    }
                }
                // Anything that was asked was about the old values.
                (old.state, old.problem, old.ask) = (PENDING.into(), String::new(), Ask::default());
                let nothing = old.kind == EDIT && old.data.fields.is_empty();
                // Sent meanwhile (by another process): then it is a change of its own.
                let written = if nothing { self.remove_untried(sub, old.n, old.rev)? } else { self.save_op(sub, &old, true)? };
                if written {
                    return Ok(());
                }
            }
            self.add_op(sub, &new)
        })
    }

    /// A deletion replaces what waits for the event, an earlier deletion and what was asked
    /// about it too; an event that was never sent just goes.
    pub fn queue_delete(&self, sub: &str, new: Op) -> Result<(), String> {
        self.atomically(|| {
            if let Some(email) = new.data.notify {
                self.set_email_answer(sub, &new, email, &new.data.asked)?;
            }
            let ops = self.ops(sub)?;
            let of_series = |o: &Op| o.calendar == new.calendar && o.kind == DELETE && o.data.all && o.event == new.series;
            // The whole series is going already.
            if !new.data.all && ops.iter().any(|o| of_series(o) && o.state == PENDING) {
                return Ok(());
            }
            let mine = |o: &&Op| {
                o.calendar == new.calendar && (o.event == new.event || new.data.all && o.series == new.event) || of_series(o)
            };
            let ops: Vec<&Op> = ops.iter().filter(mine).collect();
            let create = ops.iter().find(|o| o.kind == CREATE);
            for o in &ops {
                // A new event that may have arrived is still looked for, to delete it.
                if o.kind != CREATE || !o.tried {
                    self.remove_op(sub, o.n)?;
                }
            }
            if create.is_some_and(|c| !c.tried) {
                return Ok(());
            }
            self.add_op(sub, &new)
        })
    }

    /// Remove a row only as it was read: what changed meanwhile stays.
    pub fn remove_op_if(&self, sub: &str, n: i64, rev: i64) -> Result<bool, String> {
        let gone = self
            .conn
            .execute("DELETE FROM cal_queue WHERE sub = ?1 AND n = ?2 AND rev = ?3", params![sub, n, rev])
            .map_err(err)?;
        Ok(gone == 1)
    }
}

/// An event with the changes that wait.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    pub row: EventRow,
    pub waiting: bool,
    pub problem: bool,
    /// Why it was refused.
    pub why: String,
}

/// The row a new event would have.
fn new_row(o: &Op) -> EventRow {
    EventRow {
        calendar: o.calendar.clone(),
        id: o.event.clone(),
        unsent: true,
        attendees: "[]".into(),
        guests_see: true,
        event_type: "default".into(),
        ..EventRow::default()
    }
}

fn set(row: &mut EventRow, s: &Snapshot) {
    row.title = s.title.clone();
    row.place = s.place.clone();
    row.description = s.description.clone();
    set_time(row, &s.time);
}

fn set_time(row: &mut EventRow, t: &Time) {
    row.all_day = t.all_day;
    (row.start_ts, row.end_ts) = (t.start_ts, t.end_ts);
    (row.start_date, row.end_date) = (t.start_date.clone(), t.end_date.clone());
    (row.zone, row.end_zone) = (t.start_zone.clone(), t.end_zone.clone());
}

/// The stored events with the waiting changes on top. A deletion that needs the user keeps the
/// event in sight.
pub fn overlay(rows: Vec<EventRow>, ops: &[Op]) -> Vec<Shown> {
    let mut out: Vec<Shown> = rows.into_iter().map(|row| Shown { row, ..Shown::default() }).collect();
    for o in ops {
        let stuck = o.state != PENDING;
        if o.kind == CREATE && !out.iter().any(|s| o.touches(&s.row.calendar, &s.row.id, &s.row.recurring_id)) {
            out.push(Shown { row: new_row(o), ..Shown::default() });
        }
        if o.kind == DELETE && !stuck {
            out.retain(|s| !o.touches(&s.row.calendar, &s.row.id, &s.row.recurring_id));
            continue;
        }
        for s in out.iter_mut().filter(|s| o.touches(&s.row.calendar, &s.row.id, &s.row.recurring_id)) {
            if o.kind == CREATE {
                set(&mut s.row, &o.data.shown);
            } else if o.kind == EDIT {
                let f = &o.data.fields;
                for (change, to) in [(&f.title, &mut s.row.title), (&f.place, &mut s.row.place), (&f.description, &mut s.row.description)] {
                    if let Some(c) = change {
                        to.clone_from(&c.to);
                    }
                }
                if let Some(c) = &f.time {
                    set_time(&mut s.row, &c.to);
                }
            }
            s.waiting = true;
            s.problem |= stuck;
            if o.state == FAILED {
                s.why = o.problem.clone();
            }
        }
    }
    out
}

impl Store {
    /// One event as it is shown, or `None` when there is none (any more).
    pub fn shown_event(&self, sub: &str, calendar: &str, id: &str) -> Result<Option<Shown>, String> {
        self.event_with_changes(sub, calendar, id, true)
    }

    /// `deletions`: without them, an event whose deletion waits is still there, so that it
    /// can be deleted again with another answer about emails.
    pub fn event_with_changes(&self, sub: &str, calendar: &str, id: &str, deletions: bool) -> Result<Option<Shown>, String> {
        let rows: Vec<EventRow> = self.event(sub, calendar, id)?.into_iter().collect();
        let recurring = rows.first().map(|r| r.recurring_id.clone()).unwrap_or_default();
        let wanted = |o: &Op| o.touches(calendar, id, &recurring) && (deletions || o.kind != DELETE);
        let ops: Vec<Op> = self.ops(sub)?.into_iter().filter(wanted).collect();
        Ok(overlay(rows, &ops).pop())
    }
}
