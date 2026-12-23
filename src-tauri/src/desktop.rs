//! The running app's side of daily notes and quick capture: taking captured texts in, the
//! capture window, the tray icon, and the commands.

use std::collections::HashMap;
use std::fs::File;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use notedeck_types::daily::{CaptureNotice, Expanded, NoteRef, Template};
use notedeck_types::{Config, Root};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use crate::daily::{self, Appender};
use crate::db;
use crate::library::check_name;
use crate::spool::{self, Entry};
use crate::state::{AppState, Loc};

type R<T> = Result<T, String>;

const CAPTURE_WINDOW: &str = "capture";
/// How long a text that could not be added waits before the next try.
const RETRY: Duration = Duration::from_secs(30);

pub struct Captures {
    dir: std::path::PathBuf,
    /// Held while this process is the app that takes captures in.
    lock: Mutex<Option<File>>,
    /// One processing run at a time; holds why each waiting file waits.
    failed: Mutex<HashMap<String, (Instant, String)>>,
}

fn config_of(state: &AppState) -> Config {
    state.config.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> R<T> + Send + 'static) -> R<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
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
    let lock = Mutex::new(spool::app_lock(&dir));
    app.manage(Captures { dir, lock, failed: Mutex::default() });
    let app = app.clone();
    std::thread::spawn(move || {
        if show_window {
            open_window(&app);
        }
        loop {
            let captures = app.state::<Captures>();
            let mine = {
                let mut lock = captures.lock.lock().unwrap_or_else(|e| e.into_inner());
                // Another instance held it: take over when that one ends.
                if lock.is_none() {
                    *lock = spool::app_lock(&captures.dir);
                }
                lock.is_some()
            };
            if mine {
                crate::mcp::link::tend(&app, &config_dir);
                if spool::take_window_request(&captures.dir) {
                    open_window(&app);
                }
                if !spool::list(&captures.dir).is_empty() {
                    if let Err(e) = drain(&app, None) {
                        eprintln!("capture: {e}");
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(700));
        }
    });
    Ok(())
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
        Some(w) => {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
        None => {
            let Some(config) = app.config().app.windows.first() else { return };
            if let Err(e) = tauri::WebviewWindowBuilder::from_config(app, config).and_then(|b| b.build()) {
                eprintln!("main window: {e}");
            }
        }
    }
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
            let root = c.roots.iter().find(|r| r.id == root).ok_or("Unknown library")?;
            daily::create_from_template(c, libs, root, &parent, &name, &template, &daily::stamp(db::now()))
        })
    })
    .await
}

fn set_setting(c: &mut Config, key: &str, value: &str) -> R<()> {
    let value = value.trim();
    let library = |c: &Config| -> R<u32> {
        let id: u32 = value.parse().map_err(|_| "Unknown library")?;
        if id != 0 && !c.roots.iter().any(|r| r.id == id) {
            return Err("Unknown library".into());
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
        app.state::<Captures>().failed.lock().unwrap_or_else(|e| e.into_inner()).clear();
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
