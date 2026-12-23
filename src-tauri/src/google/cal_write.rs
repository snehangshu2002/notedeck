//! Changing events: what the user asks for goes into the queue (`cal_queue`), and `push` sends
//! it. Nothing here waits for Google but `push` and the form of a whole series.
//!
//! Before anything is changed the event is read again, and each field is compared: what the
//! user saw, what Google has now and what the user wants. A field that changed on both sides is
//! asked about, never overwritten. The request then carries `If-Match` with the etag just read,
//! so a change made in between is not overwritten either: it is read and compared again.

use std::collections::HashSet;

use notedeck_types::{add_days, day_number};
use notedeck_types::calendar::{CalendarInfo, EventDraft, EventForm, EventSave, EventScope};
use notedeck_types::google::{Answer, EventDiff, Question, QuestionKind};
use serde_json::{json, Value};

use super::cal_queue::{Ask, Data, Fields, Change, Op, Shown, Snapshot, Time, ASK, CREATE, DELETE, EDIT, FAILED, PENDING};
use super::cal_store::{CalRow, EventRow};
use super::calendar_api::GEvent;
use super::calendar_sync::{stops, Gate};
use super::calendar_view::{wall, Offsets};
use super::http::ApiError;
use super::{cal_time, html_text, Error};

/// The setting that remembers where the last new event went.
pub(super) const LAST_CALENDAR: &str = "cal-last-calendar";
/// How often a change is compared again when the event keeps changing under it.
const ROUNDS: usize = 3;
const MAX_TITLE: usize = 1024;
const MAX_PLACE: usize = 1024;
const MAX_DESCRIPTION: usize = 8000;

/// What was shown in a form, handed back with the change.
#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
struct Seen {
    form: EventForm,
    /// The event as shown, waiting changes included.
    shown: Snapshot,
    /// As Google had it.
    google: Snapshot,
    /// `google` of a series is the series itself.
    exact: bool,
}

fn writable(c: &CalRow) -> bool {
    matches!(c.access.as_str(), "writer" | "owner")
}

/// The event is the user's to change: this is the organizer's own copy, on a calendar the
/// user owns. The organizer is then the calendar (for the primary one, the signed-in account
/// `me`). Google's `organizer.self` does not say this: it is true of everything a shared
/// calendar's own person organised. And the user's own event as it shows on another calendar
/// is a guest's copy: changing that would not change the event.
pub fn organizes(organizer: &str, c: &CalRow, me: &str) -> bool {
    let is = |who: &str| !who.is_empty() && organizer.eq_ignore_ascii_case(who);
    c.access == "owner" && (is(&c.id) || c.primary && is(me))
}

fn default_type(kind: &str) -> bool {
    matches!(kind, "" | "default")
}

const RETIMED: &str = "Google no longer has this occurrence where it was; the series may have been changed. Look at the calendar";
const OTHERS: &str = "Somebody else organises this event, so it is read-only here";
const SPECIAL: &str = "This kind of event (birthday, focus time and the like) can only be changed in Google Calendar";
const VIEW: &str = "NoteDeck changes events only in calendars you own or can edit, and this is not one";

/// Why an event can't be changed, or `None` when it can.
pub fn read_only(e: &EventRow, c: &CalRow, me: &str) -> Option<&'static str> {
    if !writable(c) {
        Some(VIEW)
    } else if !e.unsent && !organizes(&e.organizer, c, me) {
        Some(OTHERS)
    } else if !default_type(&e.event_type) {
        Some(SPECIAL)
    } else {
        None
    }
}

fn line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

fn text(t: &str) -> String {
    t.replace("\r\n", "\n").replace('\r', "\n")
}

/// The description as the form holds it: `(text, has formatting, too long to edit)`.
fn plain(raw: &str) -> (String, bool, bool) {
    let (shown, cut) = html_text::to_text_cut(raw);
    let kept = text(raw);
    let formatted = shown != kept.trim_end();
    (if formatted || cut { shown } else { kept }, formatted, cut)
}

fn form_of(calendar: &str, s: &Snapshot, offset: Offsets) -> EventForm {
    let mut form = EventForm {
        calendar: calendar.to_string(),
        title: line(&s.title),
        place: line(&s.place),
        description: plain(&s.description).0,
        ..EventForm::default()
    };
    cal_time::to_form(&s.time, &mut form, offset);
    form
}

/// Of what is to be written only: what Google already has is not judged.
fn limits(title: Option<&str>, place: Option<&str>, description: Option<&str>) -> Result<(), String> {
    for (value, max, what) in [(title, MAX_TITLE, "title"), (place, MAX_PLACE, "place"), (description, MAX_DESCRIPTION, "description")] {
        if value.is_some_and(|v| v.chars().count() > max) {
            return Err(format!("The {what} is too long"));
        }
    }
    Ok(())
}

fn zone_name(zone: &str) -> &str {
    let ok = zone.len() <= 64 && zone.chars().all(|c| c.is_ascii_alphanumeric() || "/_+-".contains(c));
    if ok { zone } else { "" }
}

/// What `google_event_delete` is handed for one occurrence that is on screen: `shown` as the
/// screen has it, `stored` as Google had it.
pub fn seen_of(calendar: &str, shown: &EventRow, stored: Option<&EventRow>, offset: Offsets) -> String {
    let mine = Snapshot::stored(shown);
    let google = stored.map_or_else(|| mine.clone(), Snapshot::stored);
    let seen = Seen { form: form_of(calendar, &mine, offset), shown: mine, google, exact: true };
    serde_json::to_string(&seen).unwrap_or_default()
}

/// What the form changes of what it first held. Fields the user left alone are not in it.
fn changes(seen: &Seen, form: &EventForm, zone: &str, offset: Offsets) -> Result<Fields, String> {
    let was = &seen.form;
    let change = |base: &str, to: String| Some(Change { base: base.to_string(), to });
    let mut out = Fields::default();
    if form.title.trim() != was.title.trim() {
        out.title = change(&seen.shown.title, line(form.title.trim()));
    }
    if form.place.trim() != was.place.trim() {
        out.place = change(&seen.shown.place, line(form.place.trim()));
    }
    let new = text(&form.description);
    if new.trim_end() != text(&was.description).trim_end() {
        if plain(&seen.shown.description).2 {
            return Err("This description is too long to edit here. Change it in Google Calendar".into());
        }
        out.description = change(&seen.shown.description, new.trim_end().to_string());
    }
    let moved = form.all_day != was.all_day
        || form.start_date != was.start_date
        || form.end_date != was.end_date
        || !form.all_day && (form.start_time != was.start_time || form.end_time != was.end_time);
    if moved {
        let to = cal_time::from_form(form, Some((was, &seen.shown.time)), zone_name(zone), offset)?;
        if !to.same(&seen.shown.time) {
            out.time = Some(Change { base: seen.shown.time.clone(), to });
        }
    }
    Ok(out)
}

/// The `start` or `end` of a request. `patch`: the other way of saying a time is removed.
fn when_json(t: &Time, end: bool, patch: bool) -> Value {
    let mut out = serde_json::Map::new();
    if t.all_day {
        out.insert("date".into(), json!(if end { &t.end_date } else { &t.start_date }));
        if patch {
            out.insert("dateTime".into(), Value::Null);
            out.insert("timeZone".into(), Value::Null);
        }
    } else {
        let at = chrono::DateTime::from_timestamp(if end { t.end_ts } else { t.start_ts }, 0).unwrap_or_default();
        out.insert("dateTime".into(), json!(at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)));
        let zone = if end { &t.end_zone } else { &t.start_zone };
        if !zone.is_empty() {
            out.insert("timeZone".into(), json!(zone));
        }
        if patch {
            out.insert("date".into(), Value::Null);
        }
    }
    Value::Object(out)
}

fn insert_body(id: &str, s: &Snapshot) -> Value {
    let mut body = json!({ "id": id, "summary": s.title, "start": when_json(&s.time, false, false), "end": when_json(&s.time, true, false) });
    if !s.place.is_empty() {
        body["location"] = json!(s.place);
    }
    if !s.description.is_empty() {
        body["description"] = json!(s.description);
    }
    body
}

/// The fields of an edit that changed here and in Google, and the request body for the rest.
/// Only what is still to be changed is in the body: guests, reminders, conference data and
/// everything else NoteDeck does not show are never sent.
fn compare(fields: &Fields, fresh: &Snapshot) -> (Vec<String>, serde_json::Map<String, Value>) {
    let mut conflicts = Vec::new();
    let mut body = serde_json::Map::new();
    let strings = [
        ("Title", "summary", &fields.title, &fresh.title),
        ("Place", "location", &fields.place, &fresh.place),
        ("Description", "description", &fields.description, &fresh.description),
    ];
    for (name, key, change, theirs) in strings {
        let Some(c) = change else { continue };
        let same = |a: &str, b: &str| text(a).trim_end() == text(b).trim_end();
        if same(theirs, &c.to) {
        } else if same(theirs, &c.base) {
            body.insert(key.into(), json!(c.to));
        } else {
            conflicts.push(name.to_string());
        }
    }
    if let Some(c) = &fields.time {
        if fresh.time.same(&c.to) {
        } else if fresh.time.same(&c.base) {
            body.insert("start".into(), when_json(&c.to, false, true));
            body.insert("end".into(), when_json(&c.to, true, true));
        } else {
            conflicts.push("Time".into());
        }
    }
    (conflicts, body)
}

/// An event that is to be deleted is not what the user saw any more.
fn changed_since(data: &Data, fresh: &Snapshot) -> bool {
    let (a, b) = (&data.google, &data.shown);
    let same = |x: &str, y: &str| text(x).trim_end() == text(y).trim_end();
    let text_changed = !(same(&fresh.title, &a.title) || same(&fresh.title, &b.title))
        || !(same(&fresh.place, &a.place) || same(&fresh.place, &b.place))
        || !(same(&fresh.description, &a.description) || same(&fresh.description, &b.description));
    // Of a series seen only through one occurrence, the time says nothing.
    let comparable = !data.all || data.exact;
    let time_changed = comparable && !(fresh.time.same(&a.time) || fresh.time.same(&b.time));
    let rule_changed = data.all && data.exact && fresh.recurrence != a.recurrence;
    text_changed || time_changed || rule_changed
}

/// Guests there are now that the user was not asked about.
fn unasked(data: &Data, fresh: &Snapshot) -> bool {
    fresh.guests.iter().any(|g| !data.asked.contains(g))
}

enum Sent {
    /// The change is done with.
    Done,
    /// It waits (also one that the user changed meanwhile): the later changes of the same
    /// event wait with it, so that nothing changes places.
    Held,
}

/// The request certainly did not change anything.
fn not_done(e: &Error) -> bool {
    matches!(
        e,
        Error::Api(ApiError::Rejected { .. } | ApiError::RateLimited { .. } | ApiError::NotFound | ApiError::PreconditionFailed | ApiError::Unauthorized)
            | Error::NeedsReconnect
    )
}

impl Gate<'_> {
    fn calendar_row(&self, id: &str) -> Result<Option<CalRow>, Error> {
        self.local(|s| Ok(s.calendars(&self.sub)?.into_iter().find(|c| c.id == id)))
    }

    /// The event as shown, if it may be changed.
    fn editable(&self, calendar: &str, id: &str) -> Result<Shown, String> {
        let (c, shown) = self
            .local(|s| {
                let row = s.calendars(&self.sub)?.into_iter().find(|c| c.id == calendar);
                Ok((row, s.event_with_changes(&self.sub, calendar, id, false)?))
            })
            .map_err(|e| e.to_string())?;
        let (Some(c), Some(shown)) = (c, shown) else { return Err("The event is not there any more".into()) };
        match read_only(&shown.row, &c, &self.email) {
            Some(why) => Err(why.into()),
            None => Ok(shown),
        }
    }

    /// Where a new event can go: only calendars the user owns, as an event made in another's
    /// calendar is organised by that calendar and read-only afterwards.
    fn writable_calendars(&self) -> Result<Vec<CalendarInfo>, String> {
        let all = self.local(|s| s.calendars(&self.sub)).map_err(|e| e.to_string())?;
        Ok(all
            .into_iter()
            .filter(|c| c.shown && c.access == "owner")
            .map(|c| CalendarInfo { id: c.id, name: c.name, color: c.color, primary: c.primary, shown: true, error: None })
            .collect())
    }

    /// The form of a new event: on `date`, from `start` to `end` minutes (`None`: all day).
    pub fn new_event(&self, date: &str, times: Option<(u32, u32)>, offset: Offsets) -> Result<EventDraft, String> {
        let calendars = self.writable_calendars()?;
        let last = self.local(|s| s.value(&self.sub, LAST_CALENDAR)).map_err(|e| e.to_string())?;
        let chosen = calendars
            .iter()
            .find(|c| Some(&c.id) == last.as_ref())
            .or_else(|| calendars.iter().find(|c| c.primary))
            .or(calendars.first())
            .ok_or("There is no calendar shown that you can add events to")?;
        let date = if day_number(date).is_some() && add_days(date, 0) == date { date.to_string() } else { wall(self.google.now() as i64, offset).0 };
        let mut form = EventForm { calendar: chosen.id.clone(), start_date: date.clone(), end_date: date.clone(), ..EventForm::default() };
        let clock = |m: u32| format!("{:02}:{:02}", m / 60, m % 60);
        match times {
            None => {
                form.all_day = true;
                (form.start_time, form.end_time) = ("09:00".into(), "10:00".into());
            }
            Some((from, to)) => {
                let from = from.min(24 * 60 - 1);
                let to = to.max(from);
                form.start_time = clock(from);
                if to >= 24 * 60 {
                    form.end_date = add_days(&date, 1);
                }
                form.end_time = clock(to % (24 * 60));
            }
        }
        Ok(EventDraft { form, calendars, ..EventDraft::default() })
    }

    /// The form of an event, to change or delete it. For a whole series Google is asked for
    /// the series; when it can't be reached, the occurrence stands for it.
    pub fn draft(&self, calendar: &str, id: &str, scope: EventScope, offset: Offsets) -> Result<EventDraft, String> {
        let shown = self.editable(calendar, id)?;
        let stored = self.local(|s| s.event(&self.sub, calendar, id)).map_err(|e| e.to_string())?;
        let mine = Snapshot::stored(&shown.row);
        let mut seen = Seen { google: stored.as_ref().map_or_else(|| mine.clone(), Snapshot::stored), shown: mine, exact: true, ..Seen::default() };
        let series = shown.row.recurring_id.clone();
        if scope == EventScope::All && !series.is_empty() {
            let row = self.calendar_row(calendar).map_err(|e| e.to_string())?.ok_or("The event is not there any more")?;
            // Whether to email is about the series' own guests. Out of reach they are not
            // known, and are asked about when it is sent.
            seen.shown.guests.clear();
            seen.exact = false;
            match self.api_once(|a| a.event(calendar, &series)) {
                Ok(master) if master.status != "cancelled" => {
                    if !organizes(&master.organizer.email, &row, &self.email) {
                        return Err(OTHERS.into());
                    }
                    if !default_type(&master.event_type) {
                        return Err(SPECIAL.into());
                    }
                    seen.google = Snapshot::of(&master);
                    seen.shown = seen.google.clone();
                    seen.exact = true;
                    for o in self.local(|s| s.ops(&self.sub)).map_err(|e| e.to_string())? {
                        if o.calendar == calendar && o.event == series && o.kind == EDIT {
                            o.data.fields.apply(&mut seen.shown);
                        }
                    }
                }
                Ok(_) => return Err("The series is not there any more".into()),
                Err(Error::Api(ApiError::Offline | ApiError::Server { .. } | ApiError::RateLimited { .. })) | Err(Error::NeedsReconnect) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        seen.form = form_of(calendar, &seen.shown, offset);
        let (_, formatted, cut) = plain(&seen.shown.description);
        Ok(EventDraft {
            form: seen.form.clone(),
            ask_guests: !seen.shown.guests.is_empty(),
            formatted,
            description_locked: cut,
            seen: serde_json::to_string(&seen).map_err(|e| e.to_string())?,
            calendars: Vec::new(),
        })
    }

    /// Queue a new event or a change.
    pub fn save(&self, save: &EventSave, offset: Offsets) -> Result<(), String> {
        let Some(id) = &save.id else { return self.create(save, offset) };
        let shown = self.editable(&save.calendar, id)?;
        let seen: Seen = serde_json::from_str(&save.seen).map_err(|_| "Open the event again".to_string())?;
        let fields = changes(&seen, &save.form, &save.zone, offset)?;
        if fields.is_empty() {
            return Ok(());
        }
        let to = |c: &Option<Change<String>>| c.as_ref().map(|c| c.to.clone());
        limits(to(&fields.title).as_deref(), to(&fields.place).as_deref(), to(&fields.description).as_deref())?;
        let series = shown.row.recurring_id.clone();
        let all = save.scope == EventScope::All && !series.is_empty();
        if all && fields.time.is_some() {
            return Err("The time of a whole series is changed in Google Calendar".into());
        }
        if !seen.shown.guests.is_empty() && save.notify.is_none() {
            return Err("Say whether Google should email the guests".into());
        }
        let mut after = seen.shown.clone();
        fields.apply(&mut after);
        let op = Op {
            calendar: save.calendar.clone(),
            event: if all { series.clone() } else { id.clone() },
            series: series.clone(),
            kind: EDIT.into(),
            data: Data {
                all,
                instance: !all && !series.is_empty(),
                fields,
                shown: after,
                google: seen.google,
                exact: seen.exact,
                notify: save.notify.filter(|_| !seen.shown.guests.is_empty()),
                asked: seen.shown.guests,
            },
            ..Op::default()
        };
        self.local(|s| s.queue_edit(&self.sub, op)).map_err(|e| e.to_string())
    }

    fn create(&self, save: &EventSave, offset: Offsets) -> Result<(), String> {
        limits(Some(&save.form.title), Some(&save.form.place), Some(&save.form.description))?;
        let calendar = save.form.calendar.clone();
        if !self.writable_calendars()?.iter().any(|c| c.id == calendar) {
            return Err(VIEW.into());
        }
        let time = cal_time::from_form(&save.form, None, zone_name(&save.zone), offset)?;
        let shown = Snapshot {
            title: line(save.form.title.trim()),
            place: line(save.form.place.trim()),
            description: text(&save.form.description).trim_end().to_string(),
            time,
            ..Snapshot::default()
        };
        let op = Op {
            calendar: calendar.clone(),
            // Chosen here, so that sending it twice makes one event: hex digits are base32hex.
            event: uuid::Uuid::new_v4().simple().to_string(),
            kind: CREATE.into(),
            data: Data { shown, exact: true, ..Data::default() },
            ..Op::default()
        };
        self.local(|s| {
            s.set_value(&self.sub, LAST_CALENDAR, Some(&calendar))?;
            s.add_op(&self.sub, &op)
        })
        .map_err(|e| e.to_string())
    }

    /// Queue a deletion (the user has confirmed it).
    pub fn delete_event(&self, delete: &EventSave) -> Result<(), String> {
        let id = delete.id.as_ref().ok_or("No event")?;
        let shown = self.editable(&delete.calendar, id)?;
        let seen: Seen = serde_json::from_str(&delete.seen).map_err(|_| "Open the event again".to_string())?;
        if !seen.shown.guests.is_empty() && delete.notify.is_none() {
            return Err("Say whether Google should email the guests".into());
        }
        let series = shown.row.recurring_id.clone();
        let all = delete.scope == EventScope::All && !series.is_empty();
        let op = Op {
            calendar: delete.calendar.clone(),
            event: if all { series.clone() } else { id.clone() },
            series: series.clone(),
            kind: DELETE.into(),
            data: Data {
                all,
                instance: !all && !series.is_empty(),
                exact: seen.exact,
                notify: delete.notify.filter(|_| !seen.shown.guests.is_empty()),
                asked: seen.shown.guests.clone(),
                google: seen.google,
                shown: seen.shown,
                fields: Fields::default(),
            },
            ..Op::default()
        };
        self.local(|s| s.queue_delete(&self.sub, op)).map_err(|e| e.to_string())
    }

    /// Show these calendars from now on. `waiting`: what to do with unsent changes of those
    /// that are hidden. Without it, when there are any, nothing is done and they are named.
    pub fn choose_calendars(&self, shown: &[String], waiting: Option<bool>) -> Result<Vec<String>, String> {
        self.local(|s| {
            let ops = s.ops(&self.sub)?;
            let hidden: Vec<CalRow> = s
                .calendars(&self.sub)?
                .into_iter()
                .filter(|c| c.shown && !shown.contains(&c.id) && ops.iter().any(|o| o.calendar == c.id))
                .collect();
            match waiting {
                None if !hidden.is_empty() => return Ok(hidden.into_iter().map(|c| c.name).collect()),
                Some(false) => s.atomically(|| {
                    for o in ops.iter().filter(|o| hidden.iter().any(|c| c.id == o.calendar)) {
                        s.remove_op(&self.sub, o.n)?;
                    }
                    Ok(())
                })?,
                _ => {}
            }
            s.choose_calendars(&self.sub, shown)?;
            Ok(Vec::new())
        })
        .map_err(|e| e.to_string())
    }

    // ------------------------------------------------------------ sending

    /// Send what waits. `again`: also look again at what waits for an answer. An error that
    /// leaves the rest nowhere to go ends it; the queue is kept.
    pub fn push(&self, again: bool) -> Result<(), Error> {
        let mut blocked = HashSet::new();
        let mut looked = HashSet::new();
        let mut trouble = None;
        loop {
            // Read each time: the user may add changes while one is being sent.
            let ops = self.local(|s| s.ops(&self.sub))?;
            let Some(op) = ops.iter().find(|o| !looked.contains(&o.n) && !blocked.contains(&o.group())) else { break };
            looked.insert(op.n);
            if op.state == FAILED || op.state == ASK && !again {
                blocked.insert(op.group());
                continue;
            }
            let then_deleted = ops.iter().any(|o| o.n > op.n && o.kind == DELETE && o.calendar == op.calendar && o.event == op.event);
            match self.send(op, then_deleted) {
                Ok(Sent::Done) => {}
                Ok(Sent::Held) => {
                    blocked.insert(op.group());
                }
                Err(e) if stops(&e) => return Err(e),
                // Google's trouble: try again another time.
                Err(e @ Error::Api(ApiError::Server { .. })) => {
                    blocked.insert(op.group());
                    trouble = Some(e);
                }
                Err(e) => {
                    blocked.insert(op.group());
                    self.fail(op, &e.to_string())?;
                }
            }
        }
        trouble.map_or(Ok(()), Err)
    }

    /// Refused: unless it changed since it was read, then it is looked at again first.
    fn fail(&self, op: &Op, why: &str) -> Result<(), Error> {
        self.local(|s| {
            let Some(mut o) = s.op(&self.sub, op.n)?.filter(|o| o.rev == op.rev) else { return Ok(()) };
            (o.state, o.problem) = (FAILED.into(), why.into());
            s.save_op(&self.sub, &o, false).map(drop)
        })
    }

    fn ask(&self, op: &Op, kind: &str, theirs: Snapshot, fields: Vec<String>) -> Result<Sent, Error> {
        self.put_ask(op, Ask { kind: kind.into(), theirs, fields, moved: false })
    }

    fn put_ask(&self, op: &Op, ask: Ask) -> Result<Sent, Error> {
        self.local(|s| {
            let Some(mut now) = s.op(&self.sub, op.n)?.filter(|now| now.rev == op.rev) else { return Ok(()) };
            // Unchanged: left alone, so that a dialog that is open stays good.
            if now.state == ASK && now.ask == ask {
                return Ok(());
            }
            (now.state, now.ask, now.problem) = (ASK.into(), ask, String::new());
            s.save_op(&self.sub, &now, false).map(drop)
        })?;
        Ok(Sent::Held)
    }

    /// The event as Google has it, or `None` when it has none.
    fn read(&self, calendar: &str, id: &str) -> Result<Option<GEvent>, Error> {
        match self.api(|a| a.event(calendar, id)) {
            Ok(e) => Ok(Some(e).filter(|e| e.status != "cancelled")),
            Err(Error::Api(ApiError::NotFound | ApiError::Gone)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn drop_op(&self, op: &Op) -> Result<Sent, Error> {
        self.local(|s| s.remove_op_if(&self.sub, op.n, op.rev).map(drop))?;
        Ok(Sent::Done)
    }

    /// Keep what Google answered and let the change go, in one step. A change that was folded
    /// in meanwhile stays, now seen against what Google has.
    fn written(&self, op: &Op, event: &GEvent) -> Result<Sent, Error> {
        self.local(|s| {
            if op.data.all && !event.recurrence.is_empty() {
                let f = &op.data.fields;
                for (column, change) in [("title", &f.title), ("place", &f.place), ("description", &f.description)] {
                    if let Some(c) = change {
                        s.write_series(&self.sub, &op.calendar, &op.event, column, &c.to)?;
                    }
                }
                // The series itself is not an event of any day.
                s.drop_written(&self.sub, &op.calendar, &op.event, false)?;
            } else {
                s.put_written(&self.sub, &op.calendar, event)?;
            }
            if !s.remove_op_if(&self.sub, op.n, op.rev)? {
                if let Some(mut now) = s.op(&self.sub, op.n)?.filter(|now| now.kind == EDIT) {
                    rebase(&mut now.data.fields, &op.data.fields);
                    if now.data.fields.is_empty() {
                        s.remove_op_if(&self.sub, now.n, now.rev)?;
                    } else {
                        s.save_op(&self.sub, &now, false)?;
                    }
                }
            }
            Ok(())
        })?;
        Ok(Sent::Done)
    }

    fn deleted(&self, op: &Op) -> Result<Sent, Error> {
        self.local(|s| {
            s.drop_written(&self.sub, &op.calendar, &op.event, op.data.all)?;
            s.remove_op_if(&self.sub, op.n, op.rev).map(drop)
        })?;
        Ok(Sent::Done)
    }

    /// The series has an occurrence about where `seen` was: it was not deleted there but
    /// given other times or another ID.
    fn still_around(&self, calendar: &str, series: &str, seen: &Time) -> Result<bool, Error> {
        const HALF: i64 = 12 * 3600;
        let middle = if seen.all_day {
            day_number(&seen.start_date).zip(day_number("1970-01-01")).map_or(0, |(d, e)| (d - e) * 86_400 + 12 * 3600)
        } else {
            seen.start_ts
        };
        let half = if seen.all_day { 3600 } else { HALF };
        let at = |t: i64| chrono::DateTime::from_timestamp(t, 0).unwrap_or_default().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let events = self.api(|a| a.window(calendar, &at(middle - half), &at(middle + half)))?;
        let prefix = format!("{series}_");
        Ok(events.iter().any(|e| {
            let of_series = e.recurring_event_id == series || e.recurring_event_id.starts_with(&prefix);
            let original = &e.original_start_time;
            let near = if seen.all_day {
                original.date.is_empty() || original.date == seen.start_date
            } else {
                chrono::DateTime::parse_from_rfc3339(&original.date_time).map_or(true, |t| (t.timestamp() - middle).abs() < HALF)
            };
            of_series && near && e.status != "cancelled"
        }))
    }

    /// An occurrence that Google does not show: it was cancelled, or the series is gone or
    /// was changed. `None` when it is there.
    fn occurrence_gone(&self, op: &Op) -> Result<Option<Sent>, Error> {
        let cancelled = match self.api(|a| a.event(&op.calendar, &op.event)) {
            Ok(e) if e.status != "cancelled" => return Ok(None),
            Ok(_) | Err(Error::Api(ApiError::Gone)) => true,
            Err(Error::Api(ApiError::NotFound)) => false,
            Err(e) => return Err(e),
        };
        let series = self.read(&op.calendar, &op.series)?;
        let moved = match &series {
            None => false,
            Some(_) => !cancelled || self.still_around(&op.calendar, &op.series, &op.data.google.time)?,
        };
        let sent = if op.kind != DELETE {
            self.put_ask(op, Ask { kind: "deleted".into(), moved, ..Ask::default() })?
        } else if moved {
            self.fail(op, RETIMED)?;
            Sent::Held
        } else {
            self.deleted(op)?
        };
        Ok(Some(sent))
    }

    fn send(&self, op: &Op, then_deleted: bool) -> Result<Sent, Error> {
        // Rights are checked again: the calendar's may have changed since.
        let Some(calendar) = self.calendar_row(&op.calendar)?.filter(writable) else {
            self.fail(op, VIEW)?;
            return Ok(Sent::Held);
        };
        if op.kind == CREATE {
            return self.send_create(op, then_deleted);
        }
        for _ in 0..ROUNDS {
            if op.data.instance {
                if let Some(sent) = self.occurrence_gone(op)? {
                    return Ok(sent);
                }
            }
            let Some(fresh) = self.read(&op.calendar, &op.event)? else {
                // Deleted on both sides.
                return if op.kind == DELETE { self.deleted(op) } else { self.ask(op, "deleted", Snapshot::default(), Vec::new()) };
            };
            let why = if !organizes(&fresh.organizer.email, &calendar, &self.email) {
                Some(OTHERS)
            } else if !default_type(&fresh.event_type) {
                Some(SPECIAL)
            } else {
                None
            };
            if let Some(why) = why {
                self.fail(op, why)?;
                return Ok(Sent::Held);
            }
            let theirs = Snapshot::of(&fresh);
            // What was changed as one event must still be one, and a series the one that was
            // seen: a rule that was never seen can't be compared.
            let repeats = !theirs.recurrence.is_empty();
            if !op.data.all && !op.data.instance && repeats {
                return self.ask(op, "repeats", theirs, Vec::new());
            }
            let seen_rule = &op.data.google.recurrence;
            let other_rule = if repeats { op.data.exact && theirs.recurrence != *seen_rule } else { !(op.data.exact && seen_rule.is_empty()) };
            // A deletion that saw the series itself is held against it below, rule and all.
            if op.data.all && other_rule && !(op.kind == DELETE && op.data.exact) {
                return self.ask(op, "rule", theirs, Vec::new());
            }
            let mut body = serde_json::Map::new();
            if op.kind == EDIT {
                if op.data.all && op.data.fields.time.is_some() {
                    self.fail(op, "The time of a whole series is changed in Google Calendar")?;
                    return Ok(Sent::Held);
                }
                let conflicts;
                (conflicts, body) = compare(&op.data.fields, &theirs);
                if !conflicts.is_empty() {
                    return self.ask(op, "conflict", theirs, conflicts);
                }
                if body.is_empty() {
                    return self.written(op, &fresh);
                }
            } else if changed_since(&op.data, &theirs) {
                return self.ask(op, "changed", theirs, Vec::new());
            }
            if unasked(&op.data, &theirs) {
                return self.ask(op, "guests", theirs, Vec::new());
            }
            let email = op.data.notify == Some(true) && !theirs.guests.is_empty();
            // Changed by the user since it was read: that is looked at next time.
            if !self.local(|s| s.set_tried(&self.sub, op.n, op.rev, true))? {
                return Ok(Sent::Held);
            }
            let id = &op.event;
            let sent = if op.kind == EDIT {
                let body = Value::Object(body);
                self.api(|a| a.patch(&op.calendar, id, &fresh.etag, &body, email)).map(Some)
            } else if op.data.instance {
                // One occurrence is cancelled, as Google's guide to repeating events says.
                let body = json!({ "status": "cancelled" });
                self.api(|a| a.patch(&op.calendar, id, &fresh.etag, &body, email)).map(|_| None)
            } else {
                self.api(|a| a.delete(&op.calendar, id, &fresh.etag, email)).map(|()| None)
            };
            match sent {
                Ok(Some(event)) => return self.written(op, &event),
                Ok(None) => return self.deleted(op),
                Err(Error::Api(ApiError::Gone)) if op.kind == DELETE => return self.deleted(op),
                Err(e) => {
                    // Never taken back when an earlier attempt may have got through.
                    if not_done(&e) && !op.tried {
                        self.local(|s| s.set_tried(&self.sub, op.n, op.rev, false))?;
                    }
                    match e {
                        // Changed, or gone, since it was read: read it again.
                        Error::Api(ApiError::PreconditionFailed | ApiError::NotFound | ApiError::Gone) => {}
                        e => return Err(e),
                    }
                }
            }
        }
        // It keeps changing: another time.
        Ok(Sent::Held)
    }

    fn send_create(&self, op: &Op, then_deleted: bool) -> Result<Sent, Error> {
        // Asked first: it may have arrived although the reply was lost, and while Google can't
        // be reached the event stays one that was never sent.
        match self.api(|a| a.event(&op.calendar, &op.event)) {
            // It arrived, and may have been deleted again since.
            Ok(e) if e.status == "cancelled" => return self.drop_op(op),
            Ok(e) => return self.written(op, &e),
            Err(Error::Api(ApiError::NotFound)) => {}
            Err(Error::Api(ApiError::Gone)) => return self.drop_op(op),
            Err(e) => return Err(e),
        }
        if then_deleted {
            // Never there, and not wanted: the deletion finds nothing either.
            return self.drop_op(op);
        }
        if !self.local(|s| s.set_tried(&self.sub, op.n, op.rev, true))? {
            return Ok(Sent::Held);
        }
        let body = insert_body(&op.event, &op.data.shown);
        match self.api(|a| a.insert(&op.calendar, &body)) {
            Ok(event) => self.written(op, &event),
            // The ID is ours, so it arrived.
            Err(Error::Api(ApiError::Conflict)) => match self.api(|a| a.event(&op.calendar, &op.event))? {
                e if e.status == "cancelled" => self.drop_op(op),
                e => self.written(op, &e),
            },
            Err(e) => {
                if not_done(&e) && !op.tried {
                    self.local(|s| s.set_tried(&self.sub, op.n, op.rev, false))?;
                }
                Err(e)
            }
        }
    }

    // ------------------------------------------------------------ questions

    /// What the user has to decide about events. Their numbers are negative, so that they are
    /// never taken for those of Tasks. Reads local data only.
    pub fn event_questions(&self, offset: Offsets) -> Result<Vec<Question>, String> {
        let ops = self.local(|s| s.ops(&self.sub)).map_err(|e| e.to_string())?;
        Ok(ops.iter().filter(|o| o.state != PENDING).map(|o| question(o, offset)).collect())
    }

    /// `n`: the question's number; `shown`: its revision as the user saw it.
    pub fn answer_event(&self, n: i64, shown: &str, answer: &Answer) -> Result<(), String> {
        const STALE: &str = "This changed since you looked at it. Look at the question again";
        self.local(|s| s.atomically(|| {
            let mut o = s.op(&self.sub, -n)?.filter(|o| o.state != PENDING).ok_or("That question is settled already")?;
            if revision(&o) != shown {
                return Err(STALE.into());
            }
            let ops = s.ops(&self.sub)?;
            // The change and the later ones of the same event.
            let and_later = |s: &super::store::Store| -> Result<(), String> {
                for later in ops.iter().filter(|x| x.n >= o.n && x.calendar == o.calendar && x.event == o.event) {
                    s.remove_op_if(&self.sub, later.n, later.rev)?;
                }
                Ok(())
            };
            let asked = if o.state == FAILED { "failed" } else { o.ask.kind.as_str() };
            match (asked, answer) {
                ("conflict", Answer::UseNote | Answer::UseGoogle) => {
                    let mine = *answer == Answer::UseNote;
                    let theirs = o.ask.theirs.clone();
                    let f = &mut o.data.fields;
                    for name in &o.ask.fields {
                        match name.as_str() {
                            // Mine: Google's value is the one now seen, and is replaced only if
                            // it is still that.
                            "Title" => decide(&mut f.title, &theirs.title, &mut o.data.shown.title, mine),
                            "Place" => decide(&mut f.place, &theirs.place, &mut o.data.shown.place, mine),
                            "Description" => decide(&mut f.description, &theirs.description, &mut o.data.shown.description, mine),
                            _ => decide(&mut f.time, &theirs.time, &mut o.data.shown.time, mine),
                        }
                    }
                    if o.data.fields.is_empty() {
                        return s.remove_op(&self.sub, o.n);
                    }
                }
                ("guests", Answer::Email(email)) => {
                    o.data.notify = Some(*email);
                    o.data.asked = o.ask.theirs.guests.clone();
                    s.set_email_answer(&self.sub, &o, *email, &o.data.asked)?;
                }
                ("changed", Answer::DeleteInGoogle) => {
                    o.data.google = o.ask.theirs.clone();
                    o.data.shown = o.ask.theirs.clone();
                    o.data.exact = true;
                    // The guests are still those the user was asked about; new ones are
                    // asked about next.
                }
                ("changed", Answer::UseGoogle) => return s.remove_op(&self.sub, o.n),
                ("deleted" | "guests" | "failed" | "repeats" | "rule", Answer::LetGo) => return and_later(s),
                // The series as it is now is what is meant.
                ("rule", Answer::UseNote) => {
                    o.data.google = o.ask.theirs.clone();
                    if o.kind == DELETE {
                        o.data.shown = o.ask.theirs.clone();
                    }
                    o.data.exact = true;
                }
                ("deleted", Answer::CreateAgain) if can_create_again(&o) => {
                    let mut shown = o.data.shown.clone();
                    for later in ops.iter().filter(|x| x.n >= o.n && x.calendar == o.calendar && x.event == o.event) {
                        later.data.fields.apply(&mut shown);
                        if later.kind == DELETE {
                            return and_later(s);
                        }
                    }
                    shown.guests.clear();
                    shown.recurrence.clear();
                    let new = Op {
                        calendar: o.calendar.clone(),
                        event: uuid::Uuid::new_v4().simple().to_string(),
                        kind: CREATE.into(),
                        data: Data { shown, exact: true, ..Data::default() },
                        ..Op::default()
                    };
                    and_later(s)?;
                    return s.add_op(&self.sub, &new);
                }
                ("failed", Answer::Retry) => {}
                _ => return Err("That is no answer to this question".into()),
            }
            (o.state, o.problem, o.ask) = (PENDING.into(), String::new(), Ask::default());
            if !s.save_op(&self.sub, &o, false)? {
                return Err(STALE.into());
            }
            Ok(())
        }))
        .map_err(|e| e.to_string())
    }
}

/// `now` holds newer wishes than `sent`, which Google has: they are seen against that.
fn rebase(now: &mut Fields, sent: &Fields) {
    fn one<T: Clone>(now: &mut Option<Change<T>>, sent: &Option<Change<T>>, same: impl Fn(&T, &T) -> bool) {
        if let (Some(n), Some(s)) = (now.as_mut(), sent) {
            n.base = s.to.clone();
            if same(&n.base, &n.to) {
                *now = None;
            }
        }
    }
    one(&mut now.title, &sent.title, String::eq);
    one(&mut now.place, &sent.place, String::eq);
    one(&mut now.description, &sent.description, String::eq);
    one(&mut now.time, &sent.time, |a, b| a == b);
}

fn decide<T: Clone>(change: &mut Option<Change<T>>, theirs: &T, shown: &mut T, mine: bool) {
    if !mine {
        *change = None;
        shown.clone_from(theirs);
    } else if let Some(c) = change {
        c.base = theirs.clone();
    }
}

fn can_create_again(o: &Op) -> bool {
    // A series would come back as one event, and an occurrence that moved is still there.
    o.kind == EDIT && !o.data.all && !(o.state == ASK && o.ask.moved)
}

/// What was asked, as one value: an answer only counts for the question it was given to.
fn revision(o: &Op) -> String {
    let shown = json!([o.n, o.kind, o.state, o.ask, o.problem, o.data.fields, o.data.notify]);
    crate::fsutil::version(shown.to_string().as_bytes())
}

/// A time as a question shows it, on this computer's clock.
fn said(t: &Time, offset: Offsets) -> String {
    let mut form = EventForm::default();
    cal_time::to_form(t, &mut form, offset);
    let day = |d: &str| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").map_or_else(|_| d.to_string(), |d| d.format("%-d %B %Y").to_string());
    let (first, last) = (day(&form.start_date), day(&form.end_date));
    match (t.all_day, form.start_date == form.end_date) {
        (true, true) => format!("{first}, all day"),
        (true, false) => format!("{first} to {last}, all day"),
        (false, true) => format!("{first}, {} to {}", form.start_time, form.end_time),
        (false, false) => format!("{first}, {} to {last}, {}", form.start_time, form.end_time),
    }
}

fn short(text: &str) -> String {
    let text = if text.is_empty() { "(empty)" } else { text };
    match text.char_indices().nth(300) {
        Some((i, _)) => format!("{}\u{2026}", &text[..i]),
        None => text.to_string(),
    }
}

fn question(o: &Op, offset: Offsets) -> Question {
    let failed = o.state == FAILED;
    let kind = match (failed, o.ask.kind.as_str()) {
        (true, _) => QuestionKind::EventFailed,
        (_, "conflict") => QuestionKind::EventConflict,
        (_, "deleted") => QuestionKind::EventDeleted,
        (_, "guests") => QuestionKind::EventGuests,
        (_, "repeats" | "rule") => QuestionKind::EventRepeatChanged,
        _ => QuestionKind::EventDeleteChanged,
    };
    let mut mine = o.data.shown.clone();
    o.data.fields.apply(&mut mine);
    let theirs = &o.ask.theirs;
    let diff = |field: &str, a: String, b: String| EventDiff { field: field.into(), mine: a, google: b };
    let fields = match kind {
        QuestionKind::EventConflict => o
            .ask
            .fields
            .iter()
            .map(|name| match name.as_str() {
                "Title" => diff(name, short(&mine.title), short(&theirs.title)),
                "Place" => diff(name, short(&mine.place), short(&theirs.place)),
                "Description" => diff(name, short(&plain(&mine.description).0), short(&plain(&theirs.description).0)),
                _ => diff(name, said(&mine.time, offset), said(&theirs.time, offset)),
            })
            .collect(),
        _ => Vec::new(),
    };
    let title = if kind == QuestionKind::EventDeleteChanged { &theirs.title } else { &mine.title };
    let when = said(if kind == QuestionKind::EventDeleteChanged { &theirs.time } else { &mine.time }, offset);
    let what = match (o.kind.as_str(), o.data.all) {
        (DELETE, false) => "Deleting it",
        (DELETE, true) => "Deleting the whole series",
        (CREATE, _) => "Adding it",
        (_, true) => "Your change of the whole series",
        _ => "Your change",
    };
    let mut detail = match o.ask.kind.as_str() {
        _ if failed => format!("{what} did not work. {}.", o.problem),
        "repeats" => "This event repeats now in Google Calendar. Your change was meant for one event, so nothing was sent.".to_string(),
        "rule" => "The way this series repeats changed in Google Calendar after you made your change, so nothing was sent.".to_string(),
        _ => format!("{what} waits. When: {when}."),
    };
    if kind == QuestionKind::EventDeleted && o.ask.moved {
        detail.push_str(" The series is still there, or its times were changed, so this occurrence can't be made again. Look at the calendar.");
    } else if kind == QuestionKind::EventDeleted && o.data.instance {
        detail.push_str(" Creating it again makes a single event, outside the series.");
    }
    Question {
        id: -o.n,
        revision: revision(o),
        kind,
        title: if title.is_empty() { "(No title)".into() } else { short(title) },
        field: o.kind.clone(),
        detail,
        fields,
        can_create_again: can_create_again(o),
        can_use_note: o.state == ASK && o.ask.kind == "rule",
        ..Question::default()
    }
}
