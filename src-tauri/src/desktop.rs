//! The running app's side of daily notes and quick capture: taking captured texts in, the
//! capture window, the tray icon, and the commands.

use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use notedeck_types::daily::{CaptureNotice, Expanded, NoteRef, Template};
use notedeck_types::{Config, Root};
use notify_debouncer_mini::notify::{self, EventKind, RecursiveMode, Watcher};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use crate::commands::blocking;
use crate::daily::{self, Appender};
use crate::db;
use crate::library::check_name;
use crate::spool::{self, Entry};
use crate::state::{AppState, Loc};

type R<T> = Result<T, String>;

const CAPTURE_WINDOW: &str = "capture";
/// How long a text that could not be added waits before the next try.
const RETRY: Duration = Duration::from_secs(30);
/// How often to look when the folder can't be watched or the lock can't be waited for.
const FALLBACK: Duration = Duration::from_secs(3);
/// From a change in the capture folder to looking at it: the process that wrote a text there
/// for itself takes it first.
const SETTLE: Duration = Duration::from_millis(200);

pub struct Captures {
    dir: std::path::PathBuf,
    /// Held while this process is the app that takes captures in.
    lock: Mutex<Option<File>>,
    /// One processing run at a time; holds why each waiting file waits.
    failed: Mutex<HashMap<String, (Instant, String)>>,
    /// Wakes the thread that takes captures in.
    signal: Sender<Signal>,
}

impl Captures {
    fn wake(&self) {
        let _ = self.signal.send(Signal::Changed);
    }
}

/// What can wake the thread of the capture folder.
enum Signal {
    /// Something in the folder, or a setting, changed.
    Changed,
    /// The waiting for the app lock is over. `None`: it can't be waited for.
    Locked(Option<File>),
    #[cfg(test)]
    Stop,
}

/// What the thread is left with after a look.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Waits {
    /// Until a failed text is tried again.
    retry: Option<Duration>,
    /// AI access is wanted, but its door could not be opened.
    door_closed: bool,
}

/// How long to sleep when nothing wakes the thread. `None`: until something does.
fn next_wait(waits: Waits, watching: bool, lock_to_poll: bool) -> Option<Duration> {
    let door = waits.door_closed.then_some(RETRY);
    let fallback = (!watching || lock_to_poll).then_some(FALLBACK);
    [waits.retry, door, fallback].into_iter().flatten().min()
}

/// Until the first of the waiting texts is due again. `None` when nothing waits.
fn retry_in(waiting: &[String], failed: &HashMap<String, (Instant, String)>) -> Option<Duration> {
    let left = |name: &String| failed.get(name).map_or(RETRY, |(at, _)| RETRY.saturating_sub(at.elapsed()));
    // Never at once: a look that could do nothing must not repeat without a pause.
    waiting.iter().map(left).min().map(|d| d.max(Duration::from_secs(1)))
}

/// A change that a look has to follow. Reading is not one, and neither is what is gone again.
fn matters(event: &notify::Event) -> bool {
    let ours = |p: &Path| {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        (name == "show" || name == "google" || (name.ends_with(".open") && !name.starts_with('.')) || (name.ends_with(".json") && !name.starts_with('.'))) && p.exists()
    };
    event.need_rescan() || (!matches!(event.kind, EventKind::Access(_)) && event.paths.iter().any(|p| ours(p)))
}

fn watch(dir: &Path, signal: Sender<Signal>) -> notify::Result<notify::RecommendedWatcher> {
    std::fs::create_dir_all(dir).map_err(notify::Error::io)?;
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // After an error something may have been missed, so look.
        if event.as_ref().map_or(true, matters) {
            let _ = signal.send(Signal::Changed);
        }
    })?;
    watcher.watch(dir, RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

fn wait_for_lock(dir: &Path, signal: Sender<Signal>) {
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let _ = signal.send(Signal::Locked(spool::app_lock_wait(&dir)));
    });
}

/// Sleep until there is something to take in, and `look` then. `owned`: this process holds the
/// app lock. `look` gets the lock when it is won later, and whether this process holds it.
fn attend(dir: &Path, signal: Sender<Signal>, wake: Receiver<Signal>, mut owned: bool, mut look: impl FnMut(Option<File>, bool) -> Waits) {
    // Watched before the first look, so that nothing written in between is missed.
    let watcher = watch(dir, signal.clone()).map_err(|e| eprintln!("capture: cannot watch {}, looking every few seconds: {e}", dir.display()));
    if !owned {
        wait_for_lock(dir, signal);
    }
    let mut poll_lock = false;
    let mut won = None;
    loop {
        let waits = look(won.take(), owned);
        let woken = match next_wait(waits, watcher.is_ok(), !owned && poll_lock) {
            None => wake.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(limit) => wake.recv_timeout(limit),
        };
        let mut next = match woken {
            Ok(s) => Some(s),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if matches!(next, Some(Signal::Changed)) {
            std::thread::sleep(SETTLE);
        }
        // One look answers everything that has piled up.
        while let Some(s) = next.take().or_else(|| wake.try_recv().ok()) {
            match s {
                Signal::Changed => {}
                Signal::Locked(Some(f)) => (won, owned) = (Some(f), true),
                Signal::Locked(None) => poll_lock = true,
                #[cfg(test)]
                Signal::Stop => return,
            }
        }
        if !owned && poll_lock {
            won = spool::app_lock(dir);
            owned = won.is_some();
        }
    }
}

fn config_of(state: &AppState) -> Config {
    state.config.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Run `f` with the config and the way to reach the libraries.
pub(crate) fn with_libs<T>(app: &AppHandle, f: impl FnOnce(&Config, &daily::Libraries) -> R<T>) -> R<T> {
    let state = app.state::<AppState>();
    let libs = |root: &Root| -> R<Loc> { state.loc(root.id) };
    f(&config_of(&state), &libs)
}

/// Add the waiting captures (or just `only`) to their notes and tell the windows.
fn drain(app: &AppHandle, only: Option<&str>) -> R<Option<String>> {
    let captures = app.state::<Captures>();
    let state = app.state::<AppState>();
    let mut failed = captures.failed.lock().unwrap_or_else(|e| e.into_inner());
    let config = config_of(&state);
    let libs = |root: &Root| -> R<Loc> { state.loc(root.id) };
    let appender = Appender { config: &config, libs: &libs, history: &state.history };
    let wanted = |name: &str| match only {
        Some(only) => name == only,
        None => failed.get(name).is_none_or(|(at, _)| at.elapsed() >= RETRY),
    };
    let outcomes = spool::drain(&captures.dir, wanted, |e, mark| appender.append(e, mark))?;
    let mut added = None;
    for o in outcomes {
        let notice = match o.result {
            Ok((note, history)) => {
                failed.remove(&o.name);
                if let Some(message) = history {
                    app.dialog().message(message).title("Version history").kind(MessageDialogKind::Warning).show(|_| {});
                }
                added = Some(note.path.clone());
                CaptureNotice { root: note.root, path: note.path, error: None }
            }
            Err(e) => {
                let told = failed.insert(o.name, (Instant::now(), e.clone())).is_some_and(|(_, was)| was == e);
                if told {
                    continue;
                }
                CaptureNotice { error: Some(e), ..Default::default() }
            }
        };
        let _ = app.emit("captured", notice);
    }
    // `only` was taken by an earlier run: that run noted it if it failed.
    if let (None, Some(name)) = (&added, only) {
        if let Some((_, e)) = failed.get(name) {
            return Err(e.clone());
        }
    }
    Ok(added)
}

/// This is the process that holds the app lock: the one that talks to Google.
pub fn holds_app_lock(app: &AppHandle) -> bool {
    app.try_state::<Captures>().is_some_and(|c| c.lock.lock().unwrap_or_else(|e| e.into_inner()).is_some())
}

/// Take captures in while the app runs. Called once from `setup`.
pub fn start(app: &AppHandle, show_window: bool) -> R<()> {
    let config_dir = crate::state::AppDirs::of(app)?.config;
    let dir = spool::dir(&config_dir);
    let lock = spool::app_lock(&dir);
    let owned = lock.is_some();
    let (signal, wake) = channel();
    app.manage(Captures { dir: dir.clone(), lock: Mutex::new(lock), failed: Mutex::default(), signal: signal.clone() });
    let app = app.clone();
    std::thread::spawn(move || {
        if show_window {
            open_window(&app);
        }
        attend(&dir, signal, wake, owned, |won, owned| look(&app, &config_dir, won, owned));
    });
    Ok(())
}

/// One look at what there is to do. Only the NoteDeck that holds the app lock does any of it.
fn look(app: &AppHandle, config_dir: &Path, won: Option<File>, owned: bool) -> Waits {
    let captures = app.state::<Captures>();
    let wake_google = || {
        app.state::<crate::google::engine::Engine>().wake_up();
        crate::reminders::wake();
    };
    if let Some(lock) = won {
        // Not locked while waiting for it: `holds_app_lock` takes this mutex.
        *captures.lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(lock);
        wake_google();
        crate::updates::wake(app);
    }
    if !owned {
        return Waits::default();
    }
    let door_closed = crate::mcp::link::tend(app, config_dir);
    if spool::take_window_request(&captures.dir) {
        open_window(app);
    }
    for ask in spool::take_open(&captures.dir) {
        app.state::<crate::open::Opening>().add(ask.paths);
        show_main(app, ask.token);
        let _ = app.emit("open-paths", ());
    }
    if spool::take_google_news(&captures.dir) {
        wake_google();
    }
    let due = {
        let failed = captures.failed.lock().unwrap_or_else(|e| e.into_inner());
        spool::list(&captures.dir).iter().any(|n| failed.get(n).is_none_or(|(at, _)| at.elapsed() >= RETRY))
    };
    if due {
        if let Err(e) = drain(app, None) {
            eprintln!("capture: {e}");
        }
    }
    let waiting = spool::list(&captures.dir);
    let mut failed = captures.failed.lock().unwrap_or_else(|e| e.into_inner());
    failed.retain(|name, _| waiting.contains(name));
    Waits { retry: retry_in(&waiting, &failed), door_closed }
}

/// Something this thread looks after may have changed (the AI access setting).
pub fn settings_changed(app: &AppHandle) {
    if let Some(captures) = app.try_state::<Captures>() {
        captures.wake();
    }
}

/// This process signed in to Google. The one that syncs and reminds may be another.
pub fn signed_in_to_google(app: &AppHandle) {
    if let Some(captures) = app.try_state::<Captures>() {
        if let Err(e) = spool::tell_google(&captures.dir) {
            eprintln!("google: {e}");
        }
    }
}

/// Show the quick capture window. Not to be called on the main thread (Windows deadlocks).
fn open_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(CAPTURE_WINDOW) {
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    let built = tauri::WebviewWindowBuilder::new(app, CAPTURE_WINDOW, tauri::WebviewUrl::default())
        .initialization_script("window.__ND_CAPTURE = true;")
        .title("Quick capture \u{2014} NoteDeck")
        .inner_size(480.0, 260.0)
        .min_inner_size(360.0, 220.0)
        .always_on_top(true)
        .focused(true)
        .build();
    match built {
        #[cfg(target_os = "linux")]
        Ok(window) => {
            let _ = window.with_webview(|webview| crate::tune_webkit(&webview.inner()));
        }
        #[cfg(not(target_os = "linux"))]
        Ok(_) => {}
        Err(e) => eprintln!("capture window: {e}"),
    }
}

/// Bring NoteDeck to the front, opening its main window again if that was closed.
fn show_app(app: &AppHandle) {
    let windows = app.webview_windows();
    let window = windows.get("main").or_else(|| windows.iter().find(|(l, _)| *l != CAPTURE_WINDOW).map(|(_, w)| w));
    match window {
        Some(w) => to_front(w),
        None => new_main(app),
    }
}

fn to_front(w: &tauri::WebviewWindow) {
    let _ = w.unminimize();
    let _ = w.show();
    let _ = w.set_focus();
}

fn new_main(app: &AppHandle) {
    let Some(config) = app.config().app.windows.first() else { return };
    match tauri::WebviewWindowBuilder::from_config(app, config).and_then(|b| b.build()) {
        #[cfg(target_os = "linux")]
        Ok(window) => {
            // Without this the system may end the app while the window opens.
            let _ = window.with_webview(|webview| crate::tune_webkit(&webview.inner()));
        }
        #[cfg(not(target_os = "linux"))]
        Ok(_) => {}
        Err(e) => eprintln!("main window: {e}"),
    }
}

/// Bring the main window to the front, or make it again: it opens what another process was asked
/// to open. `token`: that process's permission to take the focus.
fn show_main(app: &AppHandle, token: String) {
    let Some(w) = app.get_webview_window("main") else { return new_main(app) };
    #[cfg(target_os = "linux")]
    if !token.is_empty() {
        let window = w.clone();
        let _ = app.run_on_main_thread(move || {
            use gtk::prelude::GtkWindowExt;
            if let Ok(window) = window.gtk_window() {
                window.set_startup_id(&token);
            }
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = token;
    to_front(&w);
}

/// Files and folders that Finder asks to open (`notedeck <path>` elsewhere).
#[cfg(target_os = "macos")]
pub fn opened(app: &AppHandle, paths: Vec<String>) {
    app.state::<crate::open::Opening>().add(paths);
    // At a cold start this can come before `setup`; the window then takes them when it starts.
    if app.try_state::<Captures>().is_none() {
        return;
    }
    show_main(app, String::new());
    let _ = app.emit("open-paths", ());
}

/// The tray's "Today's note": the main window opens it, or a window of its own if that is gone.
fn tray_today(app: &AppHandle) {
    if app.get_webview_window("main").is_some() {
        show_app(app);
        let _ = app.emit("daily-open-today", ());
        return;
    }
    let note = with_libs(app, |c, libs| daily::ensure_daily(c, libs, &daily::stamp(db::now())));
    let opened = note.and_then(|n| {
        tauri::async_runtime::block_on(crate::commands::open_tab_window(app.clone(), app.state(), n.root, n.path))
    });
    if let Err(e) = opened {
        app.dialog().message(e).title("Today's note").kind(MessageDialogKind::Warning).show(|_| {});
    }
}

/// The tray icon's library panics when it is not installed, so look for it first.
#[cfg(target_os = "linux")]
fn tray_available() -> bool {
    [c"libayatana-appindicator3.so.1", c"libappindicator3.so.1"].iter().any(|name| {
        // SAFETY: a fixed, NUL-terminated name; the handle is only tested and closed.
        unsafe {
            let handle = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY);
            !handle.is_null() && libc::dlclose(handle) == 0
        }
    })
}

#[cfg(not(target_os = "linux"))]
fn tray_available() -> bool {
    true
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let item = |id: &str, label: &str| MenuItem::with_id(app, id, label, true, None::<&str>);
    let menu = Menu::with_items(
        app,
        &[&item("capture", "Quick capture\u{2026}")?, &item("today", "Today's note")?, &item("show", "Show NoteDeck")?],
    )?;
    let mut tray = TrayIconBuilder::with_id("main").tooltip("NoteDeck").menu(&menu).on_menu_event(|app, event| {
        let (app, id) = (app.clone(), event.id().0.clone());
        std::thread::spawn(move || match id.as_str() {
            "capture" => open_window(&app),
            "today" => tray_today(&app),
            "show" => show_app(&app),
            _ => {}
        });
    });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Add the tray icon where the desktop has one; the app works the same without.
pub fn tray(app: &AppHandle) {
    if !tray_available() {
        eprintln!("tray: no indicator library, so no tray icon");
        return;
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build_tray(app))) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => eprintln!("tray: {e}"),
        Err(_) => eprintln!("tray: could not be created"),
    }
}

#[tauri::command]
pub async fn daily_today(app: AppHandle) -> R<NoteRef> {
    blocking(move || with_libs(&app, |c, libs| daily::ensure_daily(c, libs, &daily::stamp(db::now())))).await
}

#[tauri::command]
pub async fn daily_templates(app: AppHandle) -> R<Vec<Template>> {
    blocking(move || with_libs(&app, daily::list_templates)).await
}

#[tauri::command]
pub async fn daily_expand(app: AppHandle, template: String, title: String) -> R<Expanded> {
    blocking(move || with_libs(&app, |c, libs| daily::expand_template(c, libs, &template, &title, &daily::stamp(db::now())))).await
}

#[tauri::command]
pub async fn daily_create(app: AppHandle, root: u32, parent: String, name: String, template: String) -> R<NoteRef> {
    blocking(move || {
        let name = check_name(&name)?;
        with_libs(&app, |c, libs| {
            let root = c.roots.iter().find(|r| r.id == root).ok_or("This folder is no longer open")?;
            daily::create_from_template(c, libs, root, &parent, &name, &template, &daily::stamp(db::now()))
        })
    })
    .await
}

fn set_setting(c: &mut Config, key: &str, value: &str) -> R<()> {
    let value = value.trim();
    let library = |c: &Config| -> R<u32> {
        let id: u32 = value.parse().map_err(|_| "This folder is no longer open")?;
        if id != 0 && !c.roots.iter().any(|r| r.id == id) {
            return Err("This folder is no longer open".into());
        }
        Ok(id)
    };
    let rel = |what: &str| -> R<String> {
        let v = value.trim_matches('/');
        if !v.is_empty() {
            notedeck_types::daily::check_rel(v, what)?;
        }
        Ok(v.to_string())
    };
    match key {
        "dailyRoot" => c.daily_root = library(c)?,
        "templateRoot" => c.template_root = library(c)?,
        "dailyFolder" => c.daily_folder = rel("The folder")?,
        "templateFolder" => c.template_folder = rel("The folder")?,
        "dailyTemplate" => c.daily_template = rel("The template")?,
        "dailyFormat" => {
            notedeck_types::daily::format_date(value, &daily::stamp(db::now()))?;
            c.daily_format = value.to_string();
        }
        "captureTarget" if matches!(value, "daily" | "inbox") => c.capture_target = value.to_string(),
        "inboxFile" => {
            let next = Config { inbox_file: value.to_string(), ..c.clone() };
            c.inbox_file = daily::inbox_path(&next)?;
        }
        "meetingFolder" => c.meeting_folder = rel("The folder")?,
        "meetingTemplate" => {
            let template = rel("The template")?;
            if !template.is_empty() && !db::is_markdown(&template) {
                return Err("A meeting note template has to be a Markdown file".into());
            }
            c.meeting_template = template;
        }
        "eventReminders" if matches!(value, "on" | "off") => c.event_reminders_off = value == "off",
        "taskSummary" if matches!(value, "on" | "off") => c.task_summary = value == "on",
        "taskSummaryTime" => {
            let minutes = crate::reminders::time_of_day(value).ok_or("Enter a time as HH:MM")?;
            c.task_summary_time = format!("{:02}:{:02}", minutes / 60, minutes % 60);
        }
        _ => return Err("Unknown setting".into()),
    }
    Ok(())
}

// Async: a running drain (an SSH library can be slow) holds `failed`, and the main thread must
// not wait for it.
#[tauri::command]
pub async fn set_daily_setting(app: AppHandle, key: String, value: String) -> R<()> {
    blocking(move || {
        let state = app.state::<AppState>();
        set_setting(&mut state.config.lock().unwrap_or_else(|e| e.into_inner()), &key, &value)?;
        // What waits may fit the new setting.
        let captures = app.state::<Captures>();
        captures.failed.lock().unwrap_or_else(|e| e.into_inner()).clear();
        captures.wake();
        // The reminders may have something to wake up for now.
        crate::reminders::wake();
        state.save_config()
    })
    .await
}

#[tauri::command]
pub async fn capture_open(app: AppHandle) {
    open_window(&app);
}

/// The quick capture window's "Add": returns the note the line went to. An error means the
/// text is kept and added later.
#[tauri::command]
pub async fn capture_submit(app: AppHandle, text: String) -> R<String> {
    blocking(move || {
        if text.trim().is_empty() {
            return Err("Nothing to add".into());
        }
        let dir = app.state::<Captures>().dir.clone();
        let name = spool::add(&dir, &Entry { text, time: db::now(), pending: None })
            .map_err(|e| format!("Cannot store the text: {e}"))?;
        match drain(&app, Some(&name)) {
            Ok(path) => Ok(path.unwrap_or_default()),
            Err(e) => Ok(format!("!{e}")),
        }
    })
    .await
}

/// Captures that are waiting and why, for a window that starts after they were tried.
#[tauri::command]
pub async fn capture_status(app: AppHandle) -> R<Vec<CaptureNotice>> {
    blocking(move || {
        let captures = app.state::<Captures>();
        let failed = captures.failed.lock().unwrap_or_else(|e| e.into_inner());
        Ok(failed.values().map(|(_, e)| CaptureNotice { error: Some(e.clone()), ..Default::default() }).collect())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;

    const SOON: Duration = Duration::from_secs(10);

    /// `attend` on a thread of its own; what each look saw comes back on the channel.
    fn attending<T: Send + 'static>(
        dir: &Path,
        owned: bool,
        mut look: impl FnMut(Option<File>, bool) -> (T, Waits) + Send + 'static,
    ) -> (Sender<Signal>, Receiver<T>, std::thread::JoinHandle<()>) {
        let (signal, wake) = channel();
        let (saw, seen) = channel();
        let (dir, tx) = (dir.to_path_buf(), signal.clone());
        let thread = std::thread::spawn(move || {
            attend(&dir, tx, wake, owned, |won, owned| {
                let (what, waits) = look(won, owned);
                let _ = saw.send(what);
                waits
            })
        });
        (signal, seen, thread)
    }

    fn stop(signal: Sender<Signal>, thread: std::thread::JoinHandle<()>) {
        signal.send(Signal::Stop).unwrap();
        thread.join().unwrap();
    }

    #[test]
    fn what_another_process_leaves_is_noticed_without_a_timer() {
        let d = temp_dir("attend");
        // Asked before the app started.
        spool::ask_window(&d).unwrap();
        let dir = d.clone();
        let (signal, seen, thread) = attending(&d, true, move |_, _| {
            let found = (spool::take_window_request(&dir), spool::list(&dir).len(), spool::take_google_news(&dir));
            (found, Waits::default())
        });
        assert_eq!(seen.recv_timeout(SOON).unwrap(), (true, 0, false));
        // macOS can still report what was written just before the watch began: a look or two, then none.
        let late = (0..3).take_while(|_| seen.recv_timeout(Duration::from_millis(1500)).is_ok()).count();
        assert!(late < 3, "not asleep");
        // Looks until one finds what was written: a watcher may report it more than once.
        let find = |want: (bool, usize, bool)| {
            let began = Instant::now();
            while seen.recv_timeout(SOON).expect("not noticed") != want {}
            began.elapsed()
        };
        spool::add(&d, &Entry { text: "one".into(), time: 1, pending: None }).unwrap();
        assert!(find((false, 1, false)) < Duration::from_secs(2));
        spool::ask_window(&d).unwrap();
        find((true, 1, false));
        spool::tell_google(&d).unwrap();
        find((false, 1, true));
        while seen.recv_timeout(Duration::from_millis(800)).is_ok() {}
        // Lock files and what is read are nothing to wake up for.
        std::fs::read(d.join(spool::list(&d).remove(0))).unwrap();
        std::fs::write(d.join("drain.lock"), b"").unwrap();
        assert!(seen.recv_timeout(Duration::from_millis(800)).is_err());
        stop(signal, thread);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_app_takes_over_when_the_one_with_the_lock_ends() {
        let d = temp_dir("takeover");
        let held = spool::app_lock(&d).unwrap();
        let mut lock = None;
        let (signal, seen, thread) = attending(&d, false, move |won, owned| {
            let got = won.is_some();
            lock = lock.take().or(won);
            ((got, owned), Waits::default())
        });
        assert_eq!(seen.recv_timeout(SOON).unwrap(), (false, false));
        assert!(seen.recv_timeout(Duration::from_millis(800)).is_err(), "no polling meanwhile");
        drop(held);
        assert_eq!(seen.recv_timeout(SOON).unwrap(), (true, true));
        assert!(spool::app_lock(&d).is_none(), "it is held now");
        stop(signal, thread);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_timer_runs_only_while_something_waits_for_it() {
        let idle = Waits::default();
        assert_eq!(next_wait(idle, true, false), None, "no timer when idle");
        assert_eq!(next_wait(idle, false, false), Some(FALLBACK), "no watcher");
        assert_eq!(next_wait(idle, true, true), Some(FALLBACK), "no way to wait for the lock");
        assert_eq!(next_wait(Waits { door_closed: true, ..idle }, true, false), Some(RETRY));
        let second = Duration::from_secs(1);
        assert_eq!(next_wait(Waits { retry: Some(second), door_closed: true }, false, false), Some(second));

        let mut failed = HashMap::new();
        assert_eq!(retry_in(&[], &failed), None);
        failed.insert("a".to_string(), (Instant::now(), "no".to_string()));
        let left = retry_in(&["a".to_string()], &failed).unwrap();
        assert!(left > RETRY - second && left <= RETRY);
        failed.insert("b".to_string(), (Instant::now().checked_sub(RETRY).unwrap_or_else(Instant::now), "no".to_string()));
        assert!(retry_in(&["a".to_string(), "b".to_string()], &failed).unwrap() >= second);

        // A look that asks to be woken again is, and then sleeps.
        let d = temp_dir("retry");
        let mut looks = 0;
        let (signal, seen, thread) = attending(&d, true, move |_, _| {
            looks += 1;
            (looks, Waits { retry: (looks < 3).then_some(Duration::from_millis(100)), door_closed: false })
        });
        for n in 1..=3 {
            assert_eq!(seen.recv_timeout(SOON).unwrap(), n);
        }
        assert!(seen.recv_timeout(Duration::from_millis(800)).is_err());
        stop(signal, thread);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn settings_are_checked() {
        let mut c = Config::default();
        for (k, v) in [("dailyFolder", "../x"), ("dailyFormat", "x"), ("captureTarget", "y"), ("inboxFile", "a.pdf"), ("dailyRoot", "3"), ("other", "1"), ("meetingFolder", "a/../b"), ("meetingTemplate", "Templates/a.html"), ("taskSummaryTime", "24:00"), ("taskSummaryTime", "9"), ("eventReminders", "yes")] {
            assert!(set_setting(&mut c, k, v).is_err(), "{k} {v}");
        }
        assert_eq!(c, Config::default());
        set_setting(&mut c, "dailyFolder", "/Journal/").unwrap();
        set_setting(&mut c, "dailyFormat", " YYYY/DD ").unwrap();
        set_setting(&mut c, "inboxFile", "in/box.txt").unwrap();
        set_setting(&mut c, "dailyTemplate", "").unwrap();
        set_setting(&mut c, "meetingFolder", "Work/Meetings/").unwrap();
        set_setting(&mut c, "meetingTemplate", "Templates/m.md").unwrap();
        set_setting(&mut c, "eventReminders", "off").unwrap();
        set_setting(&mut c, "taskSummary", "on").unwrap();
        set_setting(&mut c, "taskSummaryTime", "7:05").unwrap();
        assert_eq!((c.meeting_folder.as_str(), c.meeting_template.as_str(), c.task_summary_time.as_str()), ("Work/Meetings", "Templates/m.md", "07:05"));
        assert!(c.event_reminders_off && c.task_summary);
        assert_eq!((c.daily_folder.as_str(), c.daily_format.as_str(), c.inbox_file.as_str()), ("Journal", "YYYY/DD", "in/box.txt"));
    }
}
