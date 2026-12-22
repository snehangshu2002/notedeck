//! The calendar rows of `sync.db`. Every row has its account's `sub`.
//!
//! Events are fetched by windows of days. `cal_claims` records which window's fetch returned
//! which event, so that replacing a window removes exactly what Google no longer returns for
//! it, and an event is deleted once no window claims it. No time arithmetic of ours decides
//! what Google's `timeMin` and `timeMax` cover.

use rusqlite::{params, Connection, OptionalExtension, Row};

use super::calendar_api::{GCalendar, GEvent};
use super::store::{err, Store};

pub(super) const SCHEMA: &str = "
CREATE TABLE cal_calendars (
    sub TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL, color TEXT NOT NULL, fg_color TEXT NOT NULL,
    access TEXT NOT NULL, is_primary INTEGER NOT NULL, selected INTEGER NOT NULL,
    choice INTEGER, -- shown or not, as chosen in NoteDeck; NULL: as in Google
    time_zone TEXT NOT NULL, reminders TEXT NOT NULL, position INTEGER NOT NULL,
    sync_token TEXT NOT NULL DEFAULT '', error TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (sub, id));
CREATE TABLE cal_extra (
    sub TEXT NOT NULL, from_day TEXT NOT NULL, to_day TEXT NOT NULL, used INTEGER NOT NULL,
    PRIMARY KEY (sub, from_day, to_day));
CREATE TABLE cal_windows (
    sub TEXT NOT NULL, calendar TEXT NOT NULL, from_day TEXT NOT NULL, to_day TEXT NOT NULL,
    fetched_at INTEGER NOT NULL, stale INTEGER NOT NULL,
    PRIMARY KEY (sub, calendar, from_day, to_day));
CREATE TABLE cal_claims (
    sub TEXT NOT NULL, calendar TEXT NOT NULL, event TEXT NOT NULL, from_day TEXT NOT NULL, to_day TEXT NOT NULL,
    PRIMARY KEY (sub, calendar, event, from_day, to_day));
CREATE TABLE cal_events (
    sub TEXT NOT NULL, calendar TEXT NOT NULL, id TEXT NOT NULL, etag TEXT NOT NULL,
    recurring_id TEXT NOT NULL, original_start TEXT NOT NULL, status TEXT NOT NULL,
    title TEXT NOT NULL, place TEXT NOT NULL, description TEXT NOT NULL,
    all_day INTEGER NOT NULL,
    start_ts INTEGER NOT NULL, end_ts INTEGER NOT NULL,     -- 0 for an all-day event
    start_date TEXT NOT NULL, end_date TEXT NOT NULL,       -- '' for a timed one; the end is exclusive
    start_zone TEXT NOT NULL, end_zone TEXT NOT NULL,
    organizer_self INTEGER NOT NULL, creator_self INTEGER NOT NULL,
    attendees TEXT NOT NULL, attendees_omitted INTEGER NOT NULL,
    event_type TEXT NOT NULL, html_link TEXT NOT NULL, color_id TEXT NOT NULL, visibility TEXT NOT NULL,
    reminders TEXT NOT NULL,
    guests_modify INTEGER, guests_invite INTEGER, guests_see INTEGER,
    conference TEXT NOT NULL, updated TEXT NOT NULL,
    PRIMARY KEY (sub, calendar, id));
";

#[derive(Clone, Debug, PartialEq)]
pub struct CalRow {
    pub id: String,
    pub name: String,
    pub color: String,
    pub access: String,
    pub primary: bool,
    pub shown: bool,
    pub sync_token: String,
    pub error: String,
    /// JSON of the default reminders, `Vec<GReminder>`.
    pub reminders: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub from: String,
    pub to: String,
    pub fetched_at: u64,
    pub stale: bool,
}

/// An event as read for the screens.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventRow {
    pub calendar: String,
    pub id: String,
    pub title: String,
    pub place: String,
    pub description: String,
    pub all_day: bool,
    pub start_ts: i64,
    pub end_ts: i64,
    pub start_date: String,
    pub end_date: String,
    pub zone: String,
    /// JSON of `Vec<GAttendee>`.
    pub attendees: String,
    pub attendees_omitted: bool,
    pub guests_see: bool,
    pub visibility: String,
    pub html_link: String,
    pub end_zone: String,
    /// The series of an occurrence of a repeating event, or "".
    pub recurring_id: String,
    /// The organizer's address (of a calendar, its ID).
    pub organizer: String,
    /// Made here and not at Google yet.
    pub unsent: bool,
    pub event_type: String,
    /// JSON of `GReminders`; "" for one that is not at Google yet.
    pub reminders: String,
}

const EVENT: &str = "SELECT calendar, id, title, place, description, all_day, start_ts, end_ts, start_date, end_date, start_zone, \
                     attendees, attendees_omitted, guests_see, visibility, html_link, end_zone, recurring_id, organizer_email, \
                     event_type, reminders FROM cal_events";

fn event(r: &Row) -> rusqlite::Result<EventRow> {
    Ok(EventRow {
        calendar: r.get(0)?,
        id: r.get(1)?,
        title: r.get(2)?,
        place: r.get(3)?,
        description: r.get(4)?,
        all_day: r.get(5)?,
        start_ts: r.get(6)?,
        end_ts: r.get(7)?,
        start_date: r.get(8)?,
        end_date: r.get(9)?,
        zone: r.get(10)?,
        attendees: r.get(11)?,
        attendees_omitted: r.get(12)?,
        guests_see: r.get::<_, Option<bool>>(13)?.unwrap_or(true),
        visibility: r.get(14)?,
        html_link: r.get(15)?,
        end_zone: r.get(16)?,
        recurring_id: r.get(17)?,
        organizer: r.get(18)?,
        unsent: false,
        event_type: r.get(19)?,
        reminders: r.get(20)?,
    })
}

/// When an event is: `(all_day, start_ts, end_ts, start_date, end_date)`; `None` for one that
/// can't be placed.
pub(super) fn when(e: &GEvent) -> Option<(bool, i64, i64, &str, &str)> {
    if !e.start.date.is_empty() {
        notedeck_types::day_number(&e.start.date)?;
        notedeck_types::day_number(&e.end.date)?;
        return Some((true, 0, 0, &e.start.date, &e.end.date));
    }
    let at = |s: &str| Some(chrono::DateTime::parse_from_rfc3339(s).ok()?.timestamp());
    let start = at(&e.start.date_time)?;
    Some((false, start, at(&e.end.date_time).unwrap_or(start).max(start), "", ""))
}

/// Store one event; `false` for one that is not kept (cancelled, or without a time).
fn insert_event(conn: &Connection, sub: &str, calendar: &str, e: &GEvent) -> Result<bool, String> {
    let Some((all_day, start_ts, end_ts, start_date, end_date)) = when(e).filter(|_| !e.id.is_empty() && e.status != "cancelled") else {
        return Ok(false);
    };
    let original = if e.original_start_time.date.is_empty() { &e.original_start_time.date_time } else { &e.original_start_time.date };
    let video = e.conference_data.entry_points.iter().find(|p| p.entry_point_type == "video").map(|p| p.uri.as_str());
    let mut put = conn
        .prepare_cached(
            "INSERT OR REPLACE INTO cal_events VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
             ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32)",
        )
        .map_err(err)?;
    put.execute(params![
        sub,
        calendar,
        e.id,
        e.etag,
        e.recurring_event_id,
        original,
        e.status,
        e.summary,
        e.location,
        e.description,
        all_day,
        start_ts,
        end_ts,
        start_date,
        end_date,
        e.start.time_zone,
        e.end.time_zone,
        e.organizer.is_self,
        e.creator.is_self,
        serde_json::to_string(&e.attendees).unwrap_or_default(),
        e.attendees_omitted,
        e.event_type,
        e.html_link,
        e.color_id,
        e.visibility,
        serde_json::to_string(&e.reminders).unwrap_or_default(),
        e.guests_can_modify,
        e.guests_can_invite_others,
        e.guests_can_see_other_guests,
        video.unwrap_or(&e.hangout_link),
        e.updated,
        e.organizer.email
    ])
    .map_err(err)?;
    Ok(true)
}

fn delete_orphans(conn: &Connection, sub: &str, calendar: &str) -> Result<(), String> {
    conn.execute(
        "DELETE FROM cal_events WHERE sub = ?1 AND calendar = ?2 AND id NOT IN
             (SELECT event FROM cal_claims WHERE sub = ?1 AND calendar = ?2)",
        params![sub, calendar],
    )
    .map(|_| ())
    .map_err(err)
}

/// Drop what was fetched of a calendar, and its token: the next time starts from nothing.
fn forget(conn: &Connection, sub: &str, calendar: &str) -> Result<(), String> {
    for sql in [
        "DELETE FROM cal_events WHERE sub = ?1 AND calendar = ?2",
        "DELETE FROM cal_claims WHERE sub = ?1 AND calendar = ?2",
        "DELETE FROM cal_windows WHERE sub = ?1 AND calendar = ?2",
        "UPDATE cal_calendars SET sync_token = '', error = '' WHERE sub = ?1 AND id = ?2",
    ] {
        conn.execute(sql, params![sub, calendar]).map_err(err)?;
    }
    Ok(())
}

impl Store {
    /// In the order of Google's list, the primary calendar first.
    pub fn calendars(&self, sub: &str) -> Result<Vec<CalRow>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, name, color, access, is_primary, COALESCE(choice, is_primary OR selected), sync_token, error, reminders
                 FROM cal_calendars WHERE sub = ?1 ORDER BY is_primary DESC, position",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([sub], |r| {
                Ok(CalRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    color: r.get(2)?,
                    access: r.get(3)?,
                    primary: r.get(4)?,
                    shown: r.get(5)?,
                    sync_token: r.get(6)?,
                    error: r.get(7)?,
                    reminders: r.get(8)?,
                })
            })
            .map_err(err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(err)
    }

    /// Take over Google's list. What was chosen here stays; a calendar that is gone takes its
    /// events with it.
    pub fn put_calendars(&mut self, sub: &str, list: &[GCalendar]) -> Result<(), String> {
        let old = self.calendars(sub)?;
        let tx = self.conn.transaction().map_err(err)?;
        let mut kept = Vec::new();
        for (position, c) in list.iter().filter(|c| !c.deleted && !c.id.is_empty()).enumerate() {
            let name = [&c.summary_override, &c.summary, &c.id].into_iter().find(|n| !n.is_empty()).cloned().unwrap_or_default();
            let reminders = serde_json::to_string(&c.default_reminders).unwrap_or_default();
            tx.execute(
                "INSERT INTO cal_calendars (sub, id, name, color, fg_color, access, is_primary, selected, time_zone, reminders, position)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT (sub, id) DO UPDATE SET name = ?3, color = ?4, fg_color = ?5, access = ?6, is_primary = ?7,
                     selected = ?8, time_zone = ?9, reminders = ?10, position = ?11",
                params![
                    sub,
                    c.id,
                    name,
                    c.background_color,
                    c.foreground_color,
                    c.access_role,
                    c.primary,
                    c.selected,
                    c.time_zone,
                    reminders,
                    position as i64
                ],
            )
            .map_err(err)?;
            kept.push(c.id.as_str());
        }
        for c in &old {
            if !kept.contains(&c.id.as_str()) {
                forget(&tx, sub, &c.id)?;
                tx.execute("DELETE FROM cal_calendars WHERE sub = ?1 AND id = ?2", params![sub, c.id]).map_err(err)?;
            }
        }
        tx.commit().map_err(err)?;
        self.forget_hidden(sub)
    }

    /// Events of calendars that are not shown are not kept.
    fn forget_hidden(&mut self, sub: &str) -> Result<(), String> {
        let hidden: Vec<String> = self.calendars(sub)?.into_iter().filter(|c| !c.shown).map(|c| c.id).collect();
        let tx = self.conn.transaction().map_err(err)?;
        for id in hidden {
            forget(&tx, sub, &id)?;
        }
        tx.commit().map_err(err)
    }

    /// The calendars to show from now on. Every known one then has a choice of its own.
    pub fn choose_calendars(&mut self, sub: &str, shown: &[String]) -> Result<(), String> {
        for c in self.calendars(sub)? {
            self.conn
                .execute("UPDATE cal_calendars SET choice = ?3 WHERE sub = ?1 AND id = ?2", params![sub, c.id, shown.contains(&c.id)])
                .map_err(err)?;
        }
        self.forget_hidden(sub)
    }

    /// Keep the token of a finished feed; `changed`: every window is to be read again, which
    /// is recorded in the same transaction, so that a failure after this loses nothing.
    pub fn put_feed(&mut self, sub: &str, calendar: &str, token: &str, changed: bool) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        let found = tx
            .execute(
                "UPDATE cal_calendars SET sync_token = ?3 WHERE sub = ?1 AND id = ?2 AND COALESCE(choice, is_primary OR selected)",
                params![sub, calendar, token],
            )
            .map_err(err)?;
        if found > 0 && changed {
            tx.execute("UPDATE cal_windows SET stale = 1 WHERE sub = ?1 AND calendar = ?2", params![sub, calendar]).map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    pub fn set_calendar_error(&self, sub: &str, calendar: &str, error: &str) -> Result<(), String> {
        self.conn
            .execute("UPDATE cal_calendars SET error = ?3 WHERE sub = ?1 AND id = ?2", params![sub, calendar, error])
            .map(|_| ())
            .map_err(err)
    }

    pub fn windows(&self, sub: &str, calendar: &str) -> Result<Vec<Window>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT from_day, to_day, fetched_at, stale FROM cal_windows WHERE sub = ?1 AND calendar = ?2 ORDER BY from_day")
            .map_err(err)?;
        let rows = stmt
            .query_map(params![sub, calendar], |r| {
                Ok(Window { from: r.get(0)?, to: r.get(1)?, fetched_at: r.get::<_, i64>(2)? as u64, stale: r.get(3)? })
            })
            .map_err(err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(err)
    }

    /// What Google returned for the window `from`..`to`, all pages of it, in one transaction.
    /// Nothing is written for a calendar that is not shown any more.
    pub fn replace_window(&mut self, sub: &str, calendar: &str, (from, to): (&str, &str), events: &[GEvent], now: u64) -> Result<(), String> {
        if !self.calendars(sub)?.iter().any(|c| c.id == calendar && c.shown) {
            return Ok(());
        }
        let tx = self.conn.transaction().map_err(err)?;
        tx.execute("DELETE FROM cal_claims WHERE sub = ?1 AND calendar = ?2 AND from_day = ?3 AND to_day = ?4", params![sub, calendar, from, to])
            .map_err(err)?;
        for e in events {
            if insert_event(&tx, sub, calendar, e)? {
                tx.execute("INSERT OR IGNORE INTO cal_claims VALUES (?1, ?2, ?3, ?4, ?5)", params![sub, calendar, e.id, from, to]).map_err(err)?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO cal_windows VALUES (?1, ?2, ?3, ?4, ?5, 0)",
            params![sub, calendar, from, to, now as i64],
        )
        .map_err(err)?;
        delete_orphans(&tx, sub, calendar)?;
        tx.commit().map_err(err)
    }

    /// Drop the windows that are not wanted any more, and what only they claimed.
    pub fn prune_windows(&mut self, sub: &str, calendar: &str, wanted: &[(String, String)]) -> Result<(), String> {
        let old: Vec<Window> =
            self.windows(sub, calendar)?.into_iter().filter(|w| !wanted.iter().any(|(f, t)| *f == w.from && *t == w.to)).collect();
        if old.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction().map_err(err)?;
        for w in old {
            for table in ["cal_claims", "cal_windows"] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE sub = ?1 AND calendar = ?2 AND from_day = ?3 AND to_day = ?4"),
                    params![sub, calendar, w.from, w.to],
                )
                .map_err(err)?;
            }
        }
        delete_orphans(&tx, sub, calendar)?;
        tx.commit().map_err(err)
    }

    /// The months opened outside the usual time.
    pub fn extra_windows(&self, sub: &str) -> Result<Vec<(String, String)>, String> {
        let mut stmt = self.conn.prepare("SELECT from_day, to_day FROM cal_extra WHERE sub = ?1 ORDER BY used DESC").map_err(err)?;
        let rows = stmt.query_map([sub], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(err)
    }

    /// Want this window too, keeping the `limit` most recently used ones.
    pub fn use_extra_window(&mut self, sub: &str, (from, to): (&str, &str), limit: usize) -> Result<(), String> {
        let next: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(used), 0) + 1 FROM cal_extra WHERE sub = ?1", [sub], |r| r.get(0))
            .map_err(err)?;
        let tx = self.conn.transaction().map_err(err)?;
        tx.execute("INSERT OR REPLACE INTO cal_extra VALUES (?1, ?2, ?3, ?4)", params![sub, from, to, next]).map_err(err)?;
        tx.execute(
            "DELETE FROM cal_extra WHERE sub = ?1 AND rowid NOT IN (SELECT rowid FROM cal_extra WHERE sub = ?1 ORDER BY used DESC LIMIT ?2)",
            params![sub, limit as i64],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    /// Stored events of the shown calendars around the instants `lo`..`hi` and the dates
    /// `from`..`to`. A little more than asked for may come: the caller places each by its
    /// local days.
    pub fn events_around(&self, sub: &str, (lo, hi): (i64, i64), (from, to): (&str, &str)) -> Result<Vec<EventRow>, String> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "{EVENT} WHERE sub = ?1 AND (all_day = 0 AND start_ts < ?3 AND end_ts >= ?2
                     OR all_day = 1 AND start_date <= ?5 AND end_date >= ?4)
                 AND calendar IN (SELECT id FROM cal_calendars WHERE sub = ?1 AND COALESCE(choice, is_primary OR selected))"
            ))
            .map_err(err)?;
        let rows = stmt.query_map(params![sub, lo, hi, from, to], event).map_err(err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(err)
    }

    /// Take over an event as Google answered it to a change, before the windows are read again.
    /// It is claimed by every window, and all of them are to be read again, which settles it.
    pub fn put_written(&mut self, sub: &str, calendar: &str, e: &GEvent) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        // Nothing is kept of a calendar that is not shown: it has no windows.
        let shown = tx
            .query_row("SELECT 1 FROM cal_windows WHERE sub = ?1 AND calendar = ?2", params![sub, calendar], |_| Ok(()))
            .optional()
            .map_err(err)?
            .is_some();
        if shown && insert_event(&tx, sub, calendar, e)? {
            tx.execute(
                "INSERT OR IGNORE INTO cal_claims SELECT sub, calendar, ?3, from_day, to_day FROM cal_windows WHERE sub = ?1 AND calendar = ?2",
                params![sub, calendar, e.id],
            )
            .map_err(err)?;
        }
        tx.execute("UPDATE cal_windows SET stale = 1 WHERE sub = ?1 AND calendar = ?2", params![sub, calendar]).map_err(err)?;
        tx.commit().map_err(err)
    }

    /// The same change that Google made to a whole series, on its stored occurrences.
    pub fn write_series(&self, sub: &str, calendar: &str, series: &str, column: &str, value: &str) -> Result<(), String> {
        let column = match column {
            "title" | "place" | "description" => column,
            _ => return Ok(()),
        };
        self.conn
            .execute(
                &format!("UPDATE cal_events SET {column} = ?4 WHERE sub = ?1 AND calendar = ?2 AND recurring_id = ?3"),
                params![sub, calendar, series, value],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// Google no longer has this event (or, `series`, any occurrence of it).
    pub fn drop_written(&mut self, sub: &str, calendar: &str, id: &str, series: bool) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        let which = if series { "(id = ?3 OR recurring_id = ?3)" } else { "id = ?3" };
        tx.execute(&format!("DELETE FROM cal_events WHERE sub = ?1 AND calendar = ?2 AND {which}"), params![sub, calendar, id]).map_err(err)?;
        tx.execute("UPDATE cal_windows SET stale = 1 WHERE sub = ?1 AND calendar = ?2", params![sub, calendar]).map_err(err)?;
        tx.commit().map_err(err)
    }

    pub fn event(&self, sub: &str, calendar: &str, id: &str) -> Result<Option<EventRow>, String> {
        self.conn
            .query_row(&format!("{EVENT} WHERE sub = ?1 AND calendar = ?2 AND id = ?3"), params![sub, calendar, id], event)
            .optional()
            .map_err(err)
    }
}
