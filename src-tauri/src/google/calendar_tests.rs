//! The Calendar sync against the fake server. Dates are taken from today, as the windows are.

use std::sync::MutexGuard;

use notedeck_types::add_days;
use notedeck_types::calendar::{CalEvent, EventDetail};
use serde_json::{json, Value};

use super::calendar_sync::{base_window, covers, month_window, Gate, EXTRA_WINDOWS};
use super::calendar_view::{self, item, local_offset, wall, web_link};
use super::cal_store::{CalRow, EventRow};
use super::engine::Engine;
use super::fake::{calendar_entry, Calendars, Fake, Tasks};
use super::http::Endpoints;
use super::secrets::Secrets;
use super::store::Store;
use super::tasks_sync::Env;
use super::tests::{browser, builtin, Shared, TestClock, TestSettings};
use super::*;
use crate::state::AppState;

pub(super) const ME: &str = "ada@example.com";
/// Google's IDs of subscribed calendars hold `#` and `@`.
pub(super) const TEAM: &str = "en.team#holiday@group.v.calendar.google.com";
pub(super) const HIDDEN: &str = "hidden@example.com";
pub(super) const BOTH: GoogleParts = GoogleParts { tasks: true, calendar: true };
pub(super) const CALENDAR: GoogleParts = GoogleParts { tasks: false, calendar: true };

pub(super) struct Rig {
    pub(super) tmp: PathBuf,
    pub(super) state: AppState,
    pub(super) fake: Fake,
    pub(super) api: Arc<Mutex<Calendars>>,
    pub(super) tasks: Arc<Mutex<Tasks>>,
    pub(super) google: Arc<Google>,
    pub(super) clock: TestClock,
    pub(super) engine: Engine,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp);
    }
}

impl Rig {
    pub(super) fn unconnected() -> Self {
        let tmp = std::env::temp_dir().join(format!("notedeck-gcal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(tmp.join("lib")).unwrap();
        let state = AppState::for_test(&tmp.join("state"), &[&tmp.join("lib")]);
        let fake = Fake::start();
        let tasks = fake.tasks();
        let api = fake.calendars();
        lock(&api).list = vec![
            calendar_entry(ME, "Ada", true, true),
            calendar_entry(TEAM, "Team", false, true),
            calendar_entry(HIDDEN, "Hidden", false, false),
        ];
        let clock = TestClock::default();
        let google = Arc::new(Google::new(
            tmp.join("google"),
            Endpoints::fake(&fake.base).unwrap(),
            Box::new(clock.clone()),
            Secrets::new(Box::new(Shared::default())),
            Box::new(TestSettings::default()),
            Some(builtin()),
            Box::new(|| {}),
        ));
        Rig { tmp, state, fake, api, tasks, google, clock, engine: Engine::default() }
    }

    pub(super) fn new() -> Self {
        let rig = Self::unconnected();
        rig.google.connect(CALENDAR, &browser).unwrap();
        rig
    }

    pub(super) fn api(&self) -> MutexGuard<'_, Calendars> {
        lock(&self.api)
    }

    pub(super) fn today(&self) -> String {
        wall(self.google.now() as i64, &local_offset).0
    }

    /// The date `n` days from today.
    pub(super) fn day(&self, n: i64) -> String {
        add_days(&self.today(), n)
    }

    /// An event of one hour at midday UTC, `n` days from today.
    pub(super) fn timed(&self, id: &str, title: &str, n: i64) -> Value {
        let day = self.day(n);
        json!({ "id": id, "summary": title, "start": { "dateTime": format!("{day}T12:00:00Z"), "timeZone": "Europe/Berlin" },
                "end": { "dateTime": format!("{day}T13:00:00Z"), "timeZone": "Europe/Berlin" } })
    }

    pub(super) fn all_day(&self, id: &str, from: i64, to: i64) -> Value {
        json!({ "id": id, "summary": id, "start": { "date": self.day(from) }, "end": { "date": self.day(to) } })
    }

    pub(super) fn put(&self, calendar: &str, event: Value) {
        self.api().put(calendar, event);
    }

    pub(super) fn env<T>(&self, work: impl FnOnce(&Env) -> T) -> T {
        work(&Env { google: &self.google, state: &self.state, indexed: &|_| true, busy: &|_| false, told: &|_| {}, hook: &|_| false })
    }

    pub(super) fn sync(&self) -> Result<(), Error> {
        self.env(|env| self.engine.sync_all(env))
    }

    pub(super) fn fetch_missing(&self) -> Result<(), Error> {
        self.engine.sync_calendar(&self.google, false)
    }

    pub(super) fn store<T>(&self, work: impl FnOnce(&Store, &str) -> T) -> T {
        let store = Store::existing(self.google.dir()).unwrap().unwrap();
        let sub = store.account().unwrap().unwrap().sub;
        work(&store, &sub)
    }

    pub(super) fn gate(&self) -> Gate<'_> {
        Gate::new(&self.google).unwrap().unwrap()
    }

    pub(super) fn shown(&self, from: i64, to: i64) -> Vec<CalEvent> {
        let (from, to) = (self.day(from), self.day(to));
        self.store(|s, sub| calendar_view::between(s, sub, &from, &to, &local_offset).unwrap())
    }

    /// The titles around today, in the order shown.
    pub(super) fn titles(&self) -> Vec<String> {
        self.shown(-25, 30).into_iter().map(|e| e.title).collect()
    }

    pub(super) fn detail(&self, calendar: &str, id: &str) -> Option<EventDetail> {
        self.store(|s, sub| calendar_view::detail(s, sub, calendar, id, &local_offset).unwrap())
    }

    pub(super) fn status(&self) -> notedeck_types::google::SyncStatus {
        self.engine.status(&self.google, &self.state)
    }

    pub(super) fn token(&self, calendar: &str) -> String {
        self.store(|s, sub| s.calendars(sub).unwrap().into_iter().find(|c| c.id == calendar).unwrap().sync_token)
    }

    /// The calendar requests made by `work`, as `(path, query has a sync token, is a window)`.
    pub(super) fn requests(&self, work: impl FnOnce()) -> Vec<(String, bool, bool)> {
        let before = self.fake.all().len();
        work();
        self.fake
            .all()
            .into_iter()
            .skip(before)
            .map(|s| (s.path.clone(), s.field("syncToken").is_some(), s.field("timeMin").is_some()))
            .collect()
    }
}

#[test]
fn nobody_connected_and_no_calendar_access_ask_nothing() {
    let rig = Rig::unconnected();
    rig.sync().unwrap();
    rig.fetch_missing().unwrap();
    assert_eq!(rig.fake.requests(), 0);
    assert!(!rig.tmp.join("google/sync.db").exists());
    rig.google.connect(GoogleParts { tasks: true, calendar: false }, &browser).unwrap();
    let made = rig.requests(|| {
        rig.sync().unwrap();
        rig.fetch_missing().unwrap();
    });
    assert!(made.iter().all(|r| !r.0.starts_with("/calendar/")), "{made:?}");
    assert!(rig.status().calendar_last_sync.is_none() && rig.status().calendar_error.is_none());
}

#[test]
fn reads_the_shown_calendars_in_pages_and_then_only_asks_for_changes() {
    let rig = Rig::new();
    rig.api().page_size = 1;
    rig.put(ME, rig.timed("a", "Mine", 1));
    rig.put(ME, rig.timed("b", "Mine too", 2));
    rig.put(TEAM, rig.all_day("holiday", 0, 1));
    rig.put(HIDDEN, rig.timed("x", "Not shown", 1));
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["holiday", "Mine", "Mine too"]);
    assert!(rig.fake.all().iter().all(|s| !s.path.contains("hidden")));
    let status = rig.status();
    assert!(status.calendar_last_sync.is_some() && status.calendar_error.is_none() && status.error.is_none());

    // Idle: one feed request for each shown calendar, and nothing else.
    let made = rig.requests(|| rig.sync().unwrap());
    assert_eq!(made.len(), 2, "{made:?}");
    assert!(made.iter().all(|r| r.1 && !r.2 && r.0.ends_with("/events")));
    // The same parameters with every call of a token's life.
    let feeds: Vec<_> = rig.fake.all().into_iter().filter(|s| s.path.ends_with("/events") && s.field("timeMin").is_none()).collect();
    let fixed = |s: &super::fake::Seen| {
        s.fields.iter().filter(|(k, _)| k != "syncToken" && k != "pageToken").cloned().collect::<Vec<_>>()
    };
    assert!(feeds.iter().all(|s| fixed(s) == fixed(&feeds[0])));
}

#[test]
fn changes_in_old_windows_moves_and_deletions_arrive() {
    let rig = Rig::new();
    rig.put(ME, rig.timed("old", "Last month", -20));
    rig.put(ME, rig.timed("move", "Moves away", 3));
    rig.put(ME, rig.timed("gone", "Deleted", 4));
    let start = base_window(&rig.today()).0;
    // It begins before the first kept day and ends inside.
    rig.put(ME, json!({ "id": "edge", "summary": "Edge", "start": { "date": add_days(&start, -10) }, "end": { "date": add_days(&start, 1) } }));
    rig.sync().unwrap();
    let edge = || rig.store(|s, sub| calendar_view::between(s, sub, &start, &start, &local_offset).unwrap());
    assert_eq!(edge().iter().map(|e| e.title.clone()).collect::<Vec<_>>(), ["Edge"]);
    rig.put(ME, rig.timed("old", "Renamed", -20));
    rig.put(ME, rig.timed("move", "Moves away", 900));
    rig.api().delete(ME, "gone");
    rig.sync().unwrap();
    assert_eq!(rig.titles().into_iter().filter(|t| t != "Edge").collect::<Vec<_>>(), ["Renamed"]);
    assert_eq!(edge().len(), 1);
    // Outside every kept window: not stored.
    assert!(rig.shown(895, 905).is_empty());
    assert!(rig.detail(ME, "move").is_none());
}

#[test]
fn a_repeating_event_with_a_changed_and_a_cancelled_occurrence() {
    let rig = Rig::new();
    let mut master = rig.timed("r", "Standup", 1);
    master["recurrence"] = json!(["RRULE:FREQ=DAILY;COUNT=4"]);
    rig.put(ME, master);
    rig.sync().unwrap();
    assert_eq!(rig.titles().len(), 4);
    let mut moved = rig.timed("r_x", "Standup, later", 2);
    moved["recurringEventId"] = "r".into();
    moved["originalStartTime"] = rig.timed("", "", 2)["start"].clone();
    rig.put(ME, moved);
    rig.put(ME, json!({ "id": "r_y", "status": "cancelled", "recurringEventId": "r", "originalStartTime": rig.timed("", "", 3)["start"] }));
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["Standup", "Standup, later", "Standup"]);
}

#[test]
fn an_expired_token_starts_again_and_keeps_the_rest() {
    let rig = Rig::new();
    rig.put(ME, rig.timed("a", "Mine", 1));
    rig.put(TEAM, rig.timed("t", "Team", 2));
    rig.sync().unwrap();
    let before = rig.token(ME);
    // A deletion the lost token would have told about.
    rig.api().delete(ME, "a");
    rig.put(ME, rig.timed("b", "New", 1));
    rig.api().expired.insert(ME.into());
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["New", "Team"]);
    assert_ne!(rig.token(ME), before);
    assert!(rig.status().calendar_error.is_none());
}

#[test]
fn a_token_is_kept_only_after_the_last_page_and_a_failed_read_is_repeated() {
    let rig = Rig::new();
    rig.api().page_size = 1;
    rig.put(ME, rig.timed("a", "One", 1));
    rig.sync().unwrap();
    let token = rig.token(ME);
    rig.put(ME, rig.timed("a", "One!", 1));
    rig.put(ME, rig.timed("b", "Two", 2));
    // The second page of the feed fails.
    rig.api().faults.push(("pageToken=1", 500));
    for _ in 0..6 {
        rig.api().faults.push(("pageToken=1", 500));
    }
    rig.sync().unwrap();
    assert_eq!(rig.token(ME), token);
    assert!(rig.status().calendar_error.unwrap().starts_with("Ada: "));
    assert_eq!(rig.titles(), ["One"]);
    rig.api().faults.clear();
    // The feed gets through, the window does not: nothing stored is lost, and the next round
    // reads it again although the feed has nothing new.
    for _ in 0..4 {
        rig.api().faults.push(("timeMin", 500));
    }
    rig.sync().unwrap();
    assert_ne!(rig.token(ME), token);
    assert_eq!(rig.titles(), ["One"]);
    rig.api().faults.clear();
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["One!", "Two"]);
    assert!(rig.status().calendar_error.is_none());
}

#[test]
fn a_reply_over_the_size_cap_is_asked_for_in_smaller_pages() {
    let rig = Rig::new();
    rig.api().bloat_above = 100;
    rig.put(ME, rig.timed("a", "Big calendar", 1));
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["Big calendar"]);
}

#[test]
fn one_calendar_failing_does_not_stop_the_others_and_a_removed_one_goes() {
    let rig = Rig::new();
    rig.put(ME, rig.timed("a", "Mine", 1));
    rig.put(TEAM, rig.timed("t", "Team's", 2));
    rig.sync().unwrap();
    rig.api().broken.insert(TEAM.into(), 403);
    rig.put(ME, rig.timed("a", "Mine now", 1));
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["Mine now", "Team's"]);
    assert!(rig.status().calendar_error.unwrap().starts_with("Team: "));
    assert!(rig.status().calendar_last_sync.is_some());
    // Removed at Google.
    rig.api().broken.insert(TEAM.into(), 404);
    rig.api().list.retain(|c| c["id"] != TEAM);
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["Mine now"]);
    assert!(rig.status().calendar_error.is_none());
    assert_eq!(rig.store(|s, sub| s.calendars(sub).unwrap().len()), 2);
}

#[test]
fn a_calendar_that_is_unticked_goes_and_comes_back_when_ticked() {
    let rig = Rig::new();
    rig.put(ME, rig.timed("a", "Mine", 1));
    rig.put(TEAM, rig.timed("t", "Team's", 2));
    rig.put(HIDDEN, rig.timed("h", "Hidden's", 3));
    rig.sync().unwrap();
    let choose = |ids: &[&str]| {
        let gate = rig.gate();
        let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        gate.local(|s| s.choose_calendars(&gate.sub, &ids)).unwrap();
    };
    choose(&[ME, HIDDEN]);
    assert_eq!(rig.titles(), ["Mine"]);
    assert_eq!(rig.token(TEAM), "");
    let made = rig.requests(|| rig.fetch_missing().unwrap());
    assert!(made.iter().all(|r| r.0.contains("hidden")), "only the new one is read: {made:?}");
    assert_eq!(rig.titles(), ["Mine", "Hidden's"]);
    // Changed while it was off.
    rig.put(TEAM, rig.timed("t", "Team's new", 2));
    choose(&[ME, TEAM]);
    rig.fetch_missing().unwrap();
    assert_eq!(rig.titles(), ["Mine", "Team's new"]);
    // The choice stays when Google's list is read again.
    rig.google.gated(&rig.gate().sub, rig.google.epoch(), &rig.google.generation(&rig.gate().sub).unwrap(), |s| {
        s.set_value(&rig.store(|_, sub| sub.to_string()), "cal-list-at", None)
    })
    .unwrap();
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["Mine", "Team's new"]);
}

#[test]
fn opened_months_are_fetched_kept_and_limited_and_the_usual_time_moves_on() {
    let rig = Rig::new();
    rig.put(ME, rig.timed("far", "Far away", 400));
    rig.put(ME, rig.timed("soon", "Soon", 1));
    rig.sync().unwrap();
    let open = |day: i64| {
        let (from, to) = month_window(&rig.day(day), &rig.day(day + 6));
        let gate = rig.gate();
        gate.local(|s| s.use_extra_window(&gate.sub, (&from, &to), EXTRA_WINDOWS)).unwrap();
    };
    let covered = |day: i64| {
        let (from, to) = (rig.day(day), rig.day(day + 6));
        rig.store(|s, sub| covers(s.windows(sub, ME).unwrap().iter().map(|w| (w.from.as_str(), w.to.as_str())), &from, &to))
    };
    assert!(!covered(400) && rig.shown(398, 402).is_empty());
    open(400);
    let made = rig.requests(|| rig.fetch_missing().unwrap());
    // Only the missing window of each calendar: no feed, no list.
    assert_eq!(made.len(), 2, "{made:?}");
    assert!(made.iter().all(|r| r.2));
    assert!(covered(400));
    assert_eq!(rig.shown(398, 402)[0].title, "Far away");
    // A later change in that month arrives with the rounds.
    rig.put(ME, rig.timed("far", "Far, renamed", 400));
    rig.sync().unwrap();
    assert_eq!(rig.shown(398, 402)[0].title, "Far, renamed");
    // Only the most recently opened ones are kept.
    for month in 1..=EXTRA_WINDOWS as i64 {
        open(400 + 40 * month);
    }
    rig.sync().unwrap();
    assert!(!covered(400) && rig.shown(398, 402).is_empty());
    assert_eq!(rig.store(|s, sub| s.windows(sub, ME).unwrap().len()), 1 + EXTRA_WINDOWS);
    // Two months pass: the usual window moves, the old one goes.
    let old = base_window(&rig.today());
    rig.clock.ahead.fetch_add(62 * 24 * 3600, std::sync::atomic::Ordering::SeqCst);
    let new = base_window(&rig.today());
    assert_ne!(old, new);
    rig.sync().unwrap();
    let windows = rig.store(|s, sub| s.windows(sub, ME).unwrap());
    assert!(windows.iter().any(|w| (w.from.clone(), w.to.clone()) == new));
    assert!(windows.iter().all(|w| (w.from.clone(), w.to.clone()) != old));
    // Yesterday's "soon" is more than a month back now, and gone.
    assert!(rig.shown(-65, -55).iter().all(|e| e.title != "Soon") || new.0 <= rig.day(-61));
}

#[test]
fn tasks_and_calendar_fail_on_their_own() {
    let rig = Rig::unconnected();
    rig.google.connect(BOTH, &browser).unwrap();
    rig.put(ME, rig.timed("a", "Mine", 1));
    // Tasks fails.
    lock(&rig.tasks).faults.push(("GET", "/users/@me/lists", super::fake::Fault::Reason(403, "accessNotConfigured")));
    assert!(rig.sync().is_err());
    assert_eq!(rig.titles(), ["Mine"]);
    let status = rig.status();
    assert!(status.error.is_some() && status.calendar_error.is_none() && status.calendar_last_sync.is_some(), "{status:?}");
    // Calendar fails.
    rig.api().faults.push(("calendarList", 401));
    rig.api().faults.push(("calendarList", 401));
    rig.api().faults.push(("/events", 401));
    rig.api().faults.push(("/events", 401));
    assert!(rig.sync().is_err());
    let status = rig.status();
    assert!(status.error.is_none() && status.last_sync.is_some() && status.calendar_error.is_some(), "{status:?}");
    assert_eq!(rig.titles(), ["Mine"]);
}

#[test]
fn a_disconnect_during_a_round_leaves_nothing() {
    for again in [false, true] {
        let rig = Rig::new();
        rig.put(ME, rig.timed("a", "Mine", 1));
        rig.api().faults.push(("timeMin", 429));
        let google = rig.google.clone();
        *lock(&rig.clock.on_sleep) = Some(Box::new(move || {
            google.disconnect().unwrap();
            if again {
                google.connect(CALENDAR, &browser).unwrap();
            }
        }));
        assert!(rig.sync().is_err());
        assert_eq!(rig.tmp.join("google/sync.db").exists(), again, "not made again by the old round");
        if again {
            assert!(rig.store(|s, sub| s.calendars(sub).unwrap().is_empty()), "nothing of the old round");
        }
    }
}

#[test]
fn an_event_shows_text_only_and_only_google_links_open() {
    let rig = Rig::new();
    let mut e = rig.timed("a", "Review\nof   plans", 1);
    e["description"] = "<p>Bring <b>notes</b></p><script>alert(1)</script><a href=\"javascript:x()\">here</a> &amp; there".into();
    e["location"] = "Room 2".into();
    e["htmlLink"] = "https://www.google.com/calendar/event?eid=abc".into();
    e["attendees"] = json!([
        { "email": ME, "self": true, "responseStatus": "declined" },
        { "email": "b@example.com", "displayName": "Bo", "responseStatus": "accepted", "organizer": true },
        { "email": "room@example.com", "resource": true },
    ]);
    rig.put(ME, e);
    let mut bad = rig.timed("b", "Elsewhere", 2);
    bad["htmlLink"] = "https://google.com.evil.example/x".into();
    rig.put(ME, bad);
    let mut private = rig.timed("p", "Secret", 3);
    private["visibility"] = "private".into();
    private["description"] = "hidden".into();
    rig.put(TEAM, private.clone());
    private["id"] = "own".into();
    rig.put(ME, private);
    rig.api().list[1]["accessRole"] = "reader".into();
    rig.api().list[1]["backgroundColor"] = "red;} x{".into();
    rig.sync().unwrap();
    let detail = rig.detail(ME, "a").unwrap();
    assert_eq!(detail.event.title, "Review of plans");
    assert!(detail.event.declined && detail.can_open);
    assert_eq!(detail.description, "Bring notes\nhere & there");
    assert_eq!((detail.place.as_str(), detail.zone.as_str(), detail.calendar_name.as_str()), ("Room 2", "Europe/Berlin", "Ada"));
    assert_eq!(detail.guests.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), [ME, "Bo"]);
    assert!(!rig.detail(ME, "b").unwrap().can_open);
    // Somebody else's private event is just "busy"; one's own is shown.
    let theirs = rig.detail(TEAM, "p").unwrap();
    assert!(theirs.event.busy && theirs.event.title.is_empty() && theirs.description.is_empty() && theirs.guests.is_empty());
    assert_eq!(theirs.event.color, "#4f6bed");
    assert_eq!(rig.detail(ME, "own").unwrap().event.title, "Secret");
}

#[test]
fn only_https_google_links_are_opened() {
    for good in ["https://www.google.com/calendar/event?eid=1", "https://calendar.google.com/x", "https://google.com/"] {
        assert!(web_link(good).is_some(), "{good}");
    }
    for bad in [
        "", "http://www.google.com/x", "javascript:alert(1)", "file:///etc/passwd", "https://google.com.evil.example/",
        "https://evilgoogle.com/", "https://www.google.com@evil.example/", "https://user@www.google.com/",
        "https://www.google.com:8443/", "https://evil.example/?https://google.com", "https:\\\\evil.example\\.google.com",
    ] {
        assert!(web_link(bad).is_none(), "{bad}");
    }
}

/// US Eastern time of 2027: UTC-4 from 14 March 07:00 UTC to 7 November 06:00 UTC, else UTC-5.
fn eastern(ts: i64) -> i64 {
    let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp();
    if (at("2027-03-14T07:00:00Z")..at("2027-11-07T06:00:00Z")).contains(&ts) { -4 * 3600 } else { -5 * 3600 }
}

#[test]
fn local_days_and_minutes_in_any_zone_also_on_clock_change_days() {
    let row = |start: &str, end: &str| {
        let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp();
        EventRow { start_ts: at(start), end_ts: at(end), attendees: "[]".into(), ..EventRow::default() }
    };
    let cal = CalRow {
        reminders: "[]".into(),
        id: "c".into(), name: "c".into(), color: "#000000".into(), access: "owner".into(),
        primary: true, shown: true, sync_token: String::new(), error: String::new(),
    };
    let times = |e: &CalEvent| (e.start_day.clone(), e.start_min, e.end_day.clone(), e.end_min);
    let day = |d: &str| d.to_string();
    // The 23 hour day: its midnights are 23 hours apart, and 3 o'clock follows 2 o'clock.
    let spring = item(&row("2027-03-14T05:00:00Z", "2027-03-15T04:00:00Z"), &cal, &eastern);
    assert_eq!(times(&spring), (day("2027-03-14"), 0, day("2027-03-15"), 0));
    assert!(spring.on("2027-03-14") && !spring.on("2027-03-15"));
    let skipped = item(&row("2027-03-14T06:30:00Z", "2027-03-14T07:30:00Z"), &cal, &eastern);
    assert_eq!(times(&skipped), (day("2027-03-14"), 90, day("2027-03-14"), 210));
    // The 25 hour day.
    let autumn = item(&row("2027-11-07T04:00:00Z", "2027-11-08T05:00:00Z"), &cal, &eastern);
    assert_eq!(times(&autumn), (day("2027-11-07"), 0, day("2027-11-08"), 0));
    assert!(autumn.in_all_day_row() && !autumn.on("2027-11-08"));
    let twice = item(&row("2027-11-07T05:30:00Z", "2027-11-07T06:15:00Z"), &cal, &eastern);
    assert_eq!(times(&twice), (day("2027-11-07"), 90, day("2027-11-07"), 75));
    assert_eq!(twice.segment("2027-11-07").map(|s| (s.start, s.end)), Some((90, 90)));
    // The same instant elsewhere is another day.
    let e = row("2027-06-30T22:30:00Z", "2027-06-30T23:00:00Z");
    assert_eq!(times(&item(&e, &cal, &|_| 5 * 3600 + 45 * 60)), (day("2027-07-01"), 255, day("2027-07-01"), 285));
    assert_eq!(times(&item(&e, &cal, &|_| -10 * 3600)), (day("2027-06-30"), 750, day("2027-06-30"), 780));
    // An all-day event is the same days everywhere, and its end is not one of them.
    let trip = EventRow { all_day: true, start_date: "2027-07-01".into(), end_date: "2027-07-03".into(), ..EventRow::default() };
    for offset in [-11 * 3600, 0, 14 * 3600] {
        assert_eq!(times(&item(&trip, &cal, &|_| offset)), (day("2027-07-01"), 0, day("2027-07-02"), 0));
    }
    assert_eq!(wall(-1, &|_| 0), (day("1969-12-31"), 1439));
}

#[test]
fn errors_name_no_event_text() {
    let rig = Rig::new();
    rig.put(ME, rig.timed("a", "Very private title", 1));
    rig.api().faults.push(("timeMin", 400));
    rig.sync().unwrap();
    let error = rig.status().calendar_error.unwrap();
    assert!(!error.contains("Very private") && !error.contains("details that must not"), "{error}");
}

#[test]
fn overlapping_windows_agree_about_an_event_in_both() {
    let rig = Rig::new();
    let end = base_window(&rig.today()).1;
    // An opened month that reaches back over the end of the usual window.
    let extra = (add_days(&end, -10), add_days(&end, 30));
    let gate = rig.gate();
    gate.local(|s| s.use_extra_window(&gate.sub, (&extra.0, &extra.1), EXTRA_WINDOWS)).unwrap();
    let at = |id: &str, day: &str| json!({ "id": id, "summary": id, "start": { "date": day }, "end": { "date": add_days(day, 1) } });
    let (both, later) = (add_days(&end, -5), add_days(&end, 10));
    rig.put(ME, at("e", &both));
    rig.sync().unwrap();
    let on = |day: &str| rig.store(|s, sub| calendar_view::between(s, sub, day, day, &local_offset).unwrap().len());
    assert_eq!((on(&both), on(&later)), (1, 0));
    // Moved out of the usual window, into the opened one only.
    rig.put(ME, at("e", &later));
    rig.sync().unwrap();
    assert_eq!((on(&both), on(&later)), (0, 1));
    rig.put(ME, at("e", &both));
    rig.sync().unwrap();
    assert_eq!((on(&both), on(&later)), (1, 0));
    rig.api().delete(ME, "e");
    rig.sync().unwrap();
    assert_eq!((on(&both), on(&later)), (0, 0));
}

#[test]
fn one_event_can_be_asked_for_by_itself_also_a_deleted_one() {
    let rig = Rig::new();
    rig.put(TEAM, rig.timed("a", "Mine", 1));
    rig.put(TEAM, rig.timed("b", "Gone", 1));
    rig.api().delete(TEAM, "b");
    let send = |r| rig.google.authorized_while(&rig.gate().sub, r, &|| true);
    let api = super::calendar_api::Api { base: rig.google.endpoints().calendar.clone(), send: &send, retries: 0, limits: Default::default() };
    assert_eq!(api.event(TEAM, "a").unwrap().summary, "Mine");
    assert_eq!(api.event(TEAM, "b").unwrap().status, "cancelled");
    assert_eq!(api.event(TEAM, "c"), Err(Error::Api(super::http::ApiError::NotFound)));
}
