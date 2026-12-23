use std::cell::Cell;

use super::*;
use crate::fsutil::tests::temp_dir;

const DAY: i64 = 86_400;

fn utc(_: i64) -> i64 {
    0
}

/// `YYYY-MM-DD` and minutes, in UTC.
fn at(day: &str, minute: i64) -> i64 {
    midnight(day, &utc) + minute * 60
}

fn event(id: &str, start: i64, minutes: &[i64]) -> Upcoming {
    Upcoming {
        id: ("sub".into(), "cal".into(), id.into()),
        title: format!("Event {id}"),
        place: "Room".into(),
        all_day: false,
        day: wall(start, &utc).0,
        start,
        end: start + 3600,
        minutes: minutes.to_vec(),
    }
}

fn ids(list: Vec<&Upcoming>) -> Vec<&str> {
    list.iter().map(|e| e.id.2.as_str()).collect()
}

#[test]
fn a_reminder_is_due_once_and_a_moved_event_reminds_again() {
    let start = at("2026-12-22", 600);
    let mut record = Record::default();
    let e = [event("a", start, &[10])];
    assert!(due_events(&e, &mut record, start - 601).is_empty());
    assert_eq!(ids(due_events(&e, &mut record, start - 600)), ["a"]);
    assert!(due_events(&e, &mut record, start - 599).is_empty());
    assert!(due_events(&e, &mut record, start).is_empty());
    // After a restart, from what was stored.
    let mut record: Record = serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap();
    assert!(due_events(&e, &mut record, start - 500).is_empty());
    let moved = [event("a", start + 7200, &[10])];
    assert!(due_events(&moved, &mut record, start - 500).is_empty());
    assert_eq!(ids(due_events(&moved, &mut record, start + 6600)), ["a"]);
}

#[test]
fn a_missed_reminder_shows_only_while_the_event_runs() {
    let start = at("2026-12-22", 600);
    let e = [event("a", start, &[30, 10])];
    // The computer slept past both: one reminder, not two, and nothing later.
    let mut record = Record::default();
    assert_eq!(ids(due_events(&e, &mut record, start + 1800)), ["a"]);
    assert_eq!(record.shown.len(), 2);
    assert!(due_events(&e, &mut record, start + 1900).is_empty());
    assert!(due_events(&e, &mut Record::default(), start + 3600).is_empty());
    // Each reminder of an event comes in its turn.
    let mut record = Record::default();
    assert_eq!(due_events(&e, &mut record, start - 1800).len(), 1);
    assert_eq!(due_events(&e, &mut record, start - 600).len(), 1);
    // No length: in the minute it starts.
    let instant = [Upcoming { end: start, ..event("z", start, &[0]) }];
    assert_eq!(due_events(&instant, &mut Record::default(), start + 30).len(), 1);
    // Out of range.
    assert!(due_events(&[event("x", start, &[-5, MAX_BEFORE + 1])], &mut Record::default(), start).is_empty());
}

#[test]
fn old_records_are_cleaned_up() {
    let start = at("2026-12-22", 600);
    let mut record = Record::default();
    due_events(&[event("a", start, &[10])], &mut record, start);
    due_events(&[], &mut record, start + 30 * DAY);
    assert_eq!(record.shown.len(), 1);
    due_events(&[], &mut record, start + 32 * DAY);
    assert!(record.shown.is_empty());
}

#[test]
fn all_day_events_count_from_local_midnight() {
    // New York: the clock goes forward on 2027-03-14.
    let spring = at("2027-03-14", 7 * 60);
    let ny = move |t: i64| if t >= spring { -4 * 3600 } else { -5 * 3600 };
    assert_eq!(midnight("2027-03-14", &ny), at("2027-03-14", 300));
    assert_eq!(midnight("2027-03-15", &ny), at("2027-03-15", 240));
    let e = Upcoming { all_day: true, day: "2027-03-15".into(), start: midnight("2027-03-15", &ny), end: midnight("2027-03-16", &ny), ..event("d", 0, &[6 * 60]) };
    let mut record = Record::default();
    let six_before = at("2027-03-14", 22 * 60);
    assert!(due_events(std::slice::from_ref(&e), &mut record, six_before - 1).is_empty());
    let due = due_events(std::slice::from_ref(&e), &mut record, six_before);
    assert_eq!(event_message(&due, six_before, &ny).unwrap().body, "Tomorrow, all day\nRoom");
    // Another time zone does not bring it back.
    let moved = Upcoming { start: e.start + 3600, end: e.end + 3600, ..e };
    assert!(due_events(&[moved], &mut record, six_before + 4000).is_empty());
}

#[test]
fn several_events_make_one_notification_without_markup() {
    let start = at("2026-12-22", 600);
    let mut events: Vec<Upcoming> = (0..7).map(|i| event(&i.to_string(), start + i * 60, &[60])).collect();
    events[0].title = "<b>&\n x".into();
    // The same meeting in a second calendar.
    events.push(Upcoming { id: ("sub".into(), "other".into(), "1".into()), ..events[1].clone() });
    let mut record = Record::default();
    let due = due_events(&events, &mut record, start);
    let m = event_message(&due, start, &utc).unwrap();
    assert_eq!(m.title, "7 upcoming events");
    assert_eq!(m.body.lines().count(), 6);
    assert!(m.body.ends_with("and 2 more"), "{}", m.body);
    if cfg!(target_os = "linux") {
        assert!(m.body.starts_with("Today 10:00 \u{b7} \u{2039}b\u{203a}\u{ff06} x\n"), "{}", m.body);
    }
    let one = event_message(&[&Upcoming { title: String::new(), place: "a".repeat(500), ..event("q", start, &[]) }], start, &utc).unwrap();
    assert_eq!(one.title, "(No title)");
    assert!(one.body.chars().count() < 130);
    assert_eq!(event_message(&[], start, &utc), None);
}

#[test]
fn the_summary_says_how_many_and_the_first_titles() {
    let due = |overdue, today, titles: &[&str]| Due { overdue, today, titles: titles.iter().map(|t| t.to_string()).collect() };
    assert_eq!(summary_message(&due(0, 0, &[])), None);
    assert_eq!(summary_message(&due(0, 1, &["a"])).unwrap(), Message { title: "1 task due today".into(), body: "\u{2022} a".into() });
    let m = summary_message(&due(2, 3, &["a", "b", "c", "d", "e"])).unwrap();
    assert_eq!(m.title, "3 tasks due today, 2 overdue");
    assert_eq!(m.body, "\u{2022} a\n\u{2022} b\n\u{2022} c\nand 2 more");
    assert_eq!(summary_message(&due(2, 0, &["", "b"])).unwrap().title, "2 tasks overdue");
    assert_eq!(time_of_day("9:05"), Some(545));
    for bad in ["", "9", "24:00", "09:60", "-1:00", "a:b", "009:00", "+9:00"] {
        assert_eq!(time_of_day(bad), None, "{bad}");
    }
}

#[test]
fn the_summary_comes_once_a_day() {
    assert!(!summary_due("", "2026-12-22", 539, 540));
    assert!(summary_due("", "2026-12-22", 540, 540));
    // Started later that day.
    assert!(summary_due("2026-12-21", "2026-12-22", 1000, 540));
    assert!(!summary_due("2026-12-22", "2026-12-22", 1000, 540));
    // The clock set back.
    assert!(!summary_due("2026-12-22", "2026-12-21", 1000, 540));
    assert!(!summary_due("2026-12-22", "2026-12-20", 1000, 540));
    // A clock that was wrong by years does not silence it.
    assert!(summary_due("2040-01-01", "2026-12-22", 1000, 540));
}

fn world<'a>(now: i64, offset: Offsets<'a>, tasks: &'a dyn Fn(&str) -> Option<Due>) -> World<'a> {
    World { now, offset, events: Vec::new(), summary_at: Some(150), tasks }
}

#[test]
fn a_look_waits_for_the_index_and_is_stored_before_anything_is_shown() {
    let dir = temp_dir("remind");
    let file = dir.join(FILE);
    let ready = Cell::new(false);
    let tasks = |_: &str| ready.get().then(|| Due { today: 1, titles: vec!["t".into()], overdue: 0 });
    let mut memory = Record::default();
    let shown = Cell::new(0);
    let now = at("2026-12-22", 600);
    let mut show = |_| {
        assert!(!read(&file).summary_day.is_empty(), "stored first");
        shown.set(shown.get() + 1);
    };
    step(true, &file, &mut memory, &world(now, &utc, &tasks), &mut show).unwrap();
    assert_eq!((shown.get(), file.exists()), (0, false));
    ready.set(true);
    // A second NoteDeck says and stores nothing.
    step(false, &file, &mut Record::default(), &world(now, &utc, &tasks), &mut show).unwrap();
    assert!(!file.exists());
    step(true, &file, &mut memory, &world(now, &utc, &tasks), &mut show).unwrap();
    step(true, &file, &mut memory, &world(now + 60, &utc, &tasks), &mut show).unwrap();
    // A restart.
    step(true, &file, &mut Record::default(), &world(now + 120, &utc, &tasks), &mut show).unwrap();
    assert_eq!(shown.get(), 1);
    // The next day, and nothing due then: nothing shown, and it is not asked again that day.
    let none = |_: &str| Some(Due::default());
    step(true, &file, &mut memory, &world(now + DAY, &utc, &none), &mut show).unwrap();
    step(true, &file, &mut memory, &world(now + DAY + 60, &utc, &tasks), &mut show).unwrap();
    assert_eq!(shown.get(), 1);
    // A broken record file is started again.
    std::fs::write(&file, "{").unwrap();
    step(true, &file, &mut Record::default(), &world(now, &utc, &tasks), &mut show).unwrap();
    assert_eq!(shown.get(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_record_that_cannot_be_stored_still_does_not_repeat() {
    let dir = temp_dir("remind-ro");
    let file = dir.join("no/such/folder").join(FILE);
    let tasks = |_: &str| Some(Due { today: 1, ..Due::default() });
    let mut memory = Record::default();
    let mut shown = 0;
    for _ in 0..3 {
        assert!(step(true, &file, &mut memory, &world(at("2026-12-22", 600), &utc, &tasks), &mut |_| shown += 1).is_err() || shown == 1);
    }
    assert_eq!(shown, 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn clock_change_days_have_one_summary() {
    // Forward at 02:00 local (UTC-5 to UTC-4): 02:30 does not exist that day.
    let spring = at("2027-03-14", 7 * 60);
    let ny = move |t: i64| if t >= spring { -4 * 3600 } else { -5 * 3600 };
    let tasks = |_: &str| Some(Due { today: 1, ..Due::default() });
    let mut record = Record::default();
    assert!(look(&world(spring - 60, &ny, &tasks), &mut record).is_empty());
    assert_eq!(look(&world(spring, &ny, &tasks), &mut record).len(), 1);
    // Back at 02:00 local: 01:30 to 02:00 happens twice.
    let autumn = at("2027-11-07", 6 * 60);
    let back = move |t: i64| if t >= autumn { -5 * 3600 } else { -4 * 3600 };
    let mut record = Record::default();
    let early = |now| World { summary_at: Some(90), ..world(now, &back, &tasks) };
    assert_eq!(look(&early(at("2027-11-07", 330)), &mut record).len(), 1);
    assert!(look(&early(at("2027-11-07", 390)), &mut record).is_empty());
}

#[test]
fn the_windows_app_id_is_the_apps_identifier() {
    let config: serde_json::Value = serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    assert_eq!(config["identifier"], APP_ID);
}

#[test]
fn nothing_can_be_due_without_a_summary_or_an_account() {
    let asked = Cell::new(false);
    let account = |there: bool| {
        let asked = &asked;
        move || {
            asked.set(true);
            there
        }
    };
    assert!(!can_be_due(false, false, account(false)));
    assert!(can_be_due(false, false, account(true)));
    assert!(!can_be_due(false, true, account(true)), "event reminders are off");
    asked.set(false);
    assert!(can_be_due(true, true, account(false)));
    assert!(!asked.get(), "the account is not looked at when the summary is wanted anyway");
}

#[test]
fn the_reminder_thread_sleeps_until_woken_with_something_to_do() {
    let sleeper = Sleeper::new();
    let ready = std::sync::atomic::AtomicBool::new(false);
    let checks = std::sync::atomic::AtomicU32::new(0);
    let order = std::sync::atomic::Ordering::SeqCst;
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        let (sleeper_ref, checks_ref, ready_ref) = (&sleeper, &checks, &ready);
        scope.spawn(move || {
            let (sleeper, checks, ready) = (sleeper_ref, checks_ref, ready_ref);
            sleeper.until(|| {
                checks.fetch_add(1, order);
                ready.load(order)
            });
            tx.send(()).unwrap();
        });
        let pause = Duration::from_millis(400);
        assert!(rx.recv_timeout(pause).is_err());
        assert_eq!(checks.load(order), 1, "no timer: it looked once");
        sleeper.wake();
        assert!(rx.recv_timeout(pause).is_err(), "woken, but still nothing to do");
        ready.store(true, order);
        sleeper.wake();
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
    });
}
