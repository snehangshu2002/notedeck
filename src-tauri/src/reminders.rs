//! Desktop reminders: before Google Calendar events, and once a day with the tasks that are due.
//!
//! What is due is decided by pure functions of the stored events, the record of what was shown,
//! and a clock that is handed in. A thin loop feeds them, in the NoteDeck that holds the app
//! lock only, from local files: no network and no keyring.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Condvar, Mutex};
use std::time::Duration;

use notedeck_types::{add_days, day_number, Bucket, TaskFilter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};

use crate::google::engine::Engine;
use crate::google::Managed;
use crate::state::AppState;
use crate::{db, desktop, fsutil, tasks};

/// The earliest a reminder of Google can be: four weeks before.
pub const MAX_BEFORE: i64 = 40_320;
/// Shown reminders are remembered this long after their event ended.
const KEEP: i64 = 30 * 86_400;
const TICK: Duration = Duration::from_secs(20);
/// Events named in one combined reminder, and tasks in the daily summary.
const LISTED: usize = 5;
const TASKS_LISTED: usize = 3;
const MAX_TEXT: usize = 100;
/// How long "Test reminder" waits for the notification service.
const TEST_LIMIT: Duration = Duration::from_secs(10);
pub const FILE: &str = "reminders.json";
#[cfg(any(windows, target_os = "macos", test))]
const APP_ID: &str = "dev.notedeck.app";

/// Seconds east of UTC at an instant.
pub type Offsets<'a> = &'a dyn Fn(i64) -> i64;

/// An event with its popup reminders.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Upcoming {
    /// The account, calendar and event id.
    pub id: (String, String, String),
    pub title: String,
    pub place: String,
    pub all_day: bool,
    /// The first day, local.
    pub day: String,
    /// The instants; local midnights for an all-day event.
    pub start: i64,
    pub end: i64,
    /// Minutes before the start.
    pub minutes: Vec<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    /// Reminders that were shown (hashed), and when each can be forgotten.
    pub shown: BTreeMap<String, i64>,
    /// The day the task summary was last looked after.
    pub summary_day: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub title: String,
    pub body: String,
}

/// The counts and first titles of the tasks that are due.
#[derive(Debug, Clone, Default)]
pub struct Due {
    pub overdue: u32,
    pub today: u32,
    pub titles: Vec<String>,
}

/// The instant a local day begins.
pub fn midnight(day: &str, offset: Offsets) -> i64 {
    let utc = (day_number(day).unwrap_or(0) - day_number("1970-01-01").unwrap_or(0)) * 86_400;
    let guess = utc - offset(utc);
    utc - offset(guess)
}

/// The local date and minute of the day.
fn wall(now: i64, offset: Offsets) -> (String, u32) {
    let local = now + offset(now);
    (add_days("1970-01-01", local.div_euclid(86_400)), (local.rem_euclid(86_400) / 60) as u32)
}

/// `HH:MM` as minutes after midnight.
pub fn time_of_day(text: &str) -> Option<u32> {
    let (h, m) = text.split_once(':')?;
    let part = |s: &str, max: u32| {
        (!s.is_empty() && s.len() <= 2 && s.bytes().all(|c| c.is_ascii_digit())).then(|| s.parse::<u32>().ok()).flatten().filter(|v| *v <= max)
    };
    Some(part(h, 23)? * 60 + part(m, 59)?)
}

fn key(e: &Upcoming, minutes: i64) -> String {
    let start = if e.all_day { e.day.clone() } else { e.start.to_string() };
    let mut hash = Sha256::new();
    for part in [&e.id.0, &e.id.1, &e.id.2, &start, &minutes.to_string()] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    hash.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// The events to remind of now, each once, and marked as shown. A reminder whose time has
/// passed (the computer slept, NoteDeck was not running) still counts while the event runs.
pub fn due_events<'a>(events: &'a [Upcoming], record: &mut Record, now: i64) -> Vec<&'a Upcoming> {
    record.shown.retain(|_, until| *until >= now);
    let mut out: Vec<&Upcoming> = Vec::new();
    for e in events {
        // An event without a length still gets its reminder in the minute it starts.
        if now >= e.end.max(e.start + 60) {
            continue;
        }
        let mut new = false;
        for m in e.minutes.iter().copied().filter(|m| (0..=MAX_BEFORE).contains(m) && e.start - m * 60 <= now) {
            new |= record.shown.insert(key(e, m), e.end.max(e.start) + KEEP).is_none();
        }
        if new {
            out.push(e);
        }
    }
    out.sort_by(|a, b| (a.start, &a.title).cmp(&(b.start, &b.title)));
    // The same meeting in two calendars is one reminder.
    out.dedup_by(|a, b| a.id.2 == b.id.2 && a.start == b.start);
    out
}

fn short(text: &str) -> String {
    let text = notedeck_types::daily::one_line(text);
    match text.char_indices().nth(MAX_TEXT) {
        Some((at, _)) => format!("{}\u{2026}", &text[..at]),
        None => text,
    }
}

/// Linux notification servers may read markup in the body, so nothing there looks like it.
pub fn plain_body(text: &str) -> String {
    if cfg!(target_os = "linux") {
        text.replace('&', "\u{ff06}").replace('<', "\u{2039}").replace('>', "\u{203a}")
    } else {
        text.to_string()
    }
}

fn when(e: &Upcoming, today: &str, offset: Offsets) -> String {
    let (day, minute) = if e.all_day { (e.day.clone(), 0) } else { wall(e.start, offset) };
    let name = if day == today {
        "Today".to_string()
    } else if day == add_days(today, 1) {
        "Tomorrow".to_string()
    } else {
        day
    };
    if e.all_day {
        format!("{name}, all day")
    } else {
        format!("{name} {:02}:{:02}", minute / 60, minute % 60)
    }
}

/// One notification for all the events that are due together.
pub fn event_message(events: &[&Upcoming], now: i64, offset: Offsets) -> Option<Message> {
    let today = wall(now, offset).0;
    let name = |e: &Upcoming| Some(short(&e.title)).filter(|t| !t.is_empty()).unwrap_or_else(|| "(No title)".into());
    match events {
        [] => None,
        [e] => {
            let place = short(&e.place);
            let mut body = when(e, &today, offset);
            if !place.is_empty() {
                body = format!("{body}\n{place}");
            }
            Some(Message { title: name(e), body: plain_body(&body) })
        }
        many => {
            let mut lines: Vec<String> = many.iter().take(LISTED).map(|e| format!("{} \u{b7} {}", when(e, &today, offset), name(e))).collect();
            if many.len() > LISTED {
                lines.push(format!("and {} more", many.len() - LISTED));
            }
            Some(Message { title: format!("{} upcoming events", many.len()), body: plain_body(&lines.join("\n")) })
        }
    }
}

/// Whether today's summary is to be looked after now: once a day, from the chosen time on. A
/// clock that was set back a day or two does not bring it again.
pub fn summary_due(done: &str, today: &str, minute: u32, at: u32) -> bool {
    let repeated = match (day_number(done), day_number(today)) {
        (Some(done), Some(today)) => (0..=2).contains(&(done - today)),
        _ => false,
    };
    !repeated && minute >= at
}

pub fn summary_message(due: &Due) -> Option<Message> {
    let total = due.overdue + due.today;
    let tasks = |n: u32| if n == 1 { "1 task".to_string() } else { format!("{n} tasks") };
    let title = match (due.today, due.overdue) {
        (0, 0) => return None,
        (today, 0) => format!("{} due today", tasks(today)),
        (0, late) => format!("{} overdue", tasks(late)),
        (today, late) => format!("{} due today, {late} overdue", tasks(today)),
    };
    let mut lines: Vec<String> =
        due.titles.iter().take(TASKS_LISTED).map(|t| short(t)).map(|t| if t.is_empty() { "(No text)".into() } else { t }).map(|t| format!("\u{2022} {t}")).collect();
    let listed = lines.len() as u32;
    if total > listed {
        lines.push(format!("and {} more", total - listed));
    }
    Some(Message { title, body: plain_body(&lines.join("\n")) })
}

/// What one look needs to know.
pub struct World<'a> {
    pub now: i64,
    pub offset: Offsets<'a>,
    /// Empty when event reminders are off or there is no calendar.
    pub events: Vec<Upcoming>,
    /// The minute of the day the task summary is wanted at, when it is on.
    pub summary_at: Option<u32>,
    /// The due tasks on a date; `None` while the libraries are still being indexed.
    pub tasks: &'a dyn Fn(&str) -> Option<Due>,
}

/// What is to be shown now. The record is brought up to date, so it is to be stored before
/// anything is shown.
pub fn look(world: &World, record: &mut Record) -> Vec<Message> {
    let mut out = Vec::new();
    let due = due_events(&world.events, record, world.now);
    out.extend(event_message(&due, world.now, world.offset));
    if let Some(at) = world.summary_at {
        let (today, minute) = wall(world.now, world.offset);
        if summary_due(&record.summary_day, &today, minute, at) {
            if let Some(tasks) = (world.tasks)(&today) {
                record.summary_day = today;
                out.extend(summary_message(&tasks));
            }
        }
    }
    out
}

fn read(file: &Path) -> Record {
    std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Look, store what will be shown, and only then show it. `memory` is what this run showed,
/// which counts even when the file can't be written.
pub fn step(holds: bool, file: &Path, memory: &mut Record, world: &World, show: &mut dyn FnMut(Message)) -> Result<(), String> {
    // Only the NoteDeck that holds the app lock reminds.
    if !holds {
        return Ok(());
    }
    let stored = read(file);
    let mut record = stored.clone();
    record.shown.extend(memory.shown.clone());
    // This run's own is the latest, also after a wrong clock and when the file can't be written.
    if !memory.summary_day.is_empty() {
        record.summary_day.clone_from(&memory.summary_day);
    }
    let messages = look(world, &mut record);
    let kept = if record == stored {
        Ok(())
    } else {
        serde_json::to_vec(&record).map_err(|e| e.to_string()).and_then(|json| fsutil::atomic_write(file, &json))
    };
    *memory = record;
    messages.into_iter().for_each(show);
    kept
}

/// Hand a notification to the desktop.
pub fn notify(message: &Message) -> Result<(), String> {
    let mut n = notify_rust::Notification::new();
    n.appname("NoteDeck").summary(&message.title).body(&message.body);
    #[cfg(all(unix, not(target_os = "macos")))]
    n.auto_icon();
    // Without this the library asks AppleScript for an app to show it as. Only the first call counts.
    #[cfg(target_os = "macos")]
    let _ = notify_rust::set_application(APP_ID);
    // Windows shows it as NoteDeck's only for the installed app.
    #[cfg(windows)]
    {
        let built = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.parent()?.file_name()? == "target")).unwrap_or(false);
        if !built {
            // `identifier` of tauri.conf.json (a test compares them).
            n.app_id(APP_ID);
        }
    }
    n.show().map(drop).map_err(|e| e.to_string())
}

/// `notify` that gives up waiting: a notification service that hangs must not hang the caller.
fn notify_within(message: Message, limit: Duration) -> Result<(), String> {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(notify(&message));
    });
    result.recv_timeout(limit).unwrap_or_else(|_| Err("the notification service did not answer".into()))
}

fn collect_tasks(app: &AppHandle, today: &str) -> Option<Due> {
    let state = app.state::<AppState>();
    if !app.state::<Engine>().ready(&state) {
        return None;
    }
    let sources = tasks::sources(&state);
    let google = app.state::<Managed>().get().ok().and_then(|g| {
        let sub = g.account().ok()??.sub;
        Some((crate::google::store::Store::existing(g.dir()).ok()??, sub))
    });
    let mut due = Due::default();
    for bucket in [Bucket::Overdue, Bucket::Today] {
        let filter = TaskFilter { today: today.to_string(), bucket, ..TaskFilter::default() };
        let notes = tasks::list(&sources, &filter).ok()?;
        due.titles.extend(notes.tasks.iter().take(TASKS_LISTED).map(|t| crate::tasks::text_of(&t.task).to_string()));
        let mut count = notes.counts[bucket as usize];
        if let Some((store, sub)) = &google {
            if let Ok(only) = crate::google::tasks_ops::google_only(store, sub, &filter) {
                count += only.counts[bucket as usize];
                due.titles.extend(only.tasks.iter().take(TASKS_LISTED).map(|t| t.title.clone()));
            }
        }
        match bucket {
            Bucket::Overdue => due.overdue = count as u32,
            _ => due.today = count as u32,
        }
    }
    Some(due)
}

fn tick(app: &AppHandle, file: &Path, memory: &Mutex<Record>) {
    let state = app.state::<AppState>();
    let (events_off, summary_at) = {
        let config = state.config.lock().unwrap_or_else(|e| e.into_inner());
        let at = config.task_summary.then(|| time_of_day(&config.task_summary_time).unwrap_or(9 * 60));
        (config.event_reminders_off, at)
    };
    let now = db::now();
    let offset = crate::google::local_offset;
    let events = match app.state::<Managed>().get() {
        Ok(google) if !events_off => crate::google::upcoming_events(&google, now, &offset).unwrap_or_else(|e| {
            eprintln!("reminders: {e}");
            Vec::new()
        }),
        _ => Vec::new(),
    };
    let tasks = |today: &str| collect_tasks(app, today);
    let world = World { now, offset: &offset, events, summary_at, tasks: &tasks };
    let mut memory = memory.lock().unwrap_or_else(|e| e.into_inner());
    let kept = step(desktop::holds_app_lock(app), file, &mut memory, &world, &mut |message| {
        // On its own thread, and never tried again: without a notification service nothing piles up.
        std::thread::spawn(move || {
            if let Err(e) = notify(&message) {
                eprintln!("reminders: cannot show a notification: {e}");
            }
        });
    });
    if let Err(e) = kept {
        eprintln!("reminders: {e}");
    }
}

/// Where a thread with nothing to wait for sleeps.
pub struct Sleeper {
    guard: Mutex<()>,
    woken: Condvar,
}

impl Sleeper {
    pub const fn new() -> Self {
        Sleeper { guard: Mutex::new(()), woken: Condvar::new() }
    }

    /// Sleep, without a timer, until `ready`. It is checked again at every `wake`.
    pub fn until(&self, ready: impl Fn() -> bool) {
        let mut guard = self.guard.lock().unwrap_or_else(|e| e.into_inner());
        while !ready() {
            guard = self.woken.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn wake(&self) {
        let _guard = self.guard.lock().unwrap_or_else(|e| e.into_inner());
        self.woken.notify_all();
    }
}

static SLEEPER: Sleeper = Sleeper::new();

/// A setting or the Google account changed: there may be something to remind of now.
pub fn wake() {
    SLEEPER.wake();
}

/// Whether a reminder can ever become due: the task summary is on, or event reminders are and
/// somebody is connected to Google.
pub fn can_be_due(task_summary: bool, event_reminders_off: bool, account: impl FnOnce() -> bool) -> bool {
    task_summary || (!event_reminders_off && account())
}

/// Look for due reminders while the app runs. Called once from `setup`, after the app lock.
pub fn start(app: AppHandle) {
    let Ok(dir) = crate::state::AppDirs::of(&app).map(|d| d.data) else { return };
    let file: PathBuf = dir.join(FILE);
    std::thread::spawn(move || {
        let _ = std::fs::create_dir_all(&dir);
        let memory = Mutex::new(Record::default());
        loop {
            SLEEPER.until(|| {
                let (summary, off) = {
                    let state = app.state::<AppState>();
                    let config = state.config.lock().unwrap_or_else(|e| e.into_inner());
                    (config.task_summary, config.event_reminders_off)
                };
                // Another NoteDeck reminds as long as it has the lock; getting it wakes this thread.
                desktop::holds_app_lock(&app) && can_be_due(summary, off, || crate::google::commands::has_account(&app))
            });
            std::thread::sleep(Duration::from_secs(3));
            if desktop::holds_app_lock(&app) {
                tick(&app, &file, &memory);
                std::thread::sleep(TICK - Duration::from_secs(3));
            }
        }
    });
}

/// "Test reminder" in Settings.
#[tauri::command]
pub async fn test_reminder() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let message = Message { title: "NoteDeck test reminder".into(), body: "Reminders look like this.".into() };
        notify_within(message, TEST_LIMIT)
            .map(|()| "The test reminder was handed to your desktop. If none appeared, check that notifications for NoteDeck are allowed and \u{201c}do not disturb\u{201d} is off.".to_string())
            .map_err(|e| format!("No reminder could be shown: {e}. Is a notification service running?"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
