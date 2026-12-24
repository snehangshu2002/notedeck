//! New versions of NoteDeck. The Windows setup and the AppImage are replaced by NoteDeck itself:
//! downloaded in the background, checked against the public key in `tauri.conf.json`, installed at
//! a relaunch. A package that apt or another package manager looks after is left to it: NoteDeck
//! only says that there is a newer version, and notices when it has been installed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use notedeck_types::updates::{section, UpdatePhase, UpdateStatus, UpdateWay};
use tauri::utils::config::BundleType;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::state::lock;
use crate::state::{AppDirs, AppState};

type R<T> = Result<T, String>;

const CHANGELOG: &str = include_str!("../../CHANGELOG.md");
const RELEASES: &str = "https://github.com/snehangshu2002/notedeck/releases/latest";
const APT_PAGE: &str = "https://snehangshu2002.github.io/notedeck/update.html";
/// The file list of the installed package, there while dpkg looks after this copy.
const DPKG_LIST: &str = "/var/lib/dpkg/info/notedeck.list";

const FIRST_CHECK: Duration = Duration::from_secs(20);
const CHECK_EVERY: Duration = Duration::from_secs(12 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
/// How often dpkg is asked whether it is done, once it has replaced the program file.
const DPKG_TICK: Duration = Duration::from_secs(2);
/// It may be waiting for an answer of the user. After this only a new event or a click counts.
const DPKG_LIMIT: Duration = Duration::from_secs(10 * 60);
/// How long the other windows get to save what is open in them.
const SETTLE: Duration = Duration::from_secs(8);

#[derive(Default)]
pub struct Updates {
    status: Mutex<UpdateStatus>,
    /// The downloaded update and the file it is in.
    ready: Mutex<Option<(Update, PathBuf)>>,
    /// One check or download at a time.
    running: tokio::sync::Mutex<()>,
    /// The windows that have saved what they could, for `update_relaunch`.
    settled: Mutex<HashSet<String>>,
    /// Something happened that `watch` has to look at.
    woken: (Mutex<bool>, Condvar),
}

impl Updates {
    /// Sleep until `wake`, or for `limit` at most.
    fn sleep(&self, limit: Option<Duration>) {
        let (woken, bell) = &self.woken;
        let mut woken = lock(woken);
        if !*woken {
            woken = match limit {
                Some(limit) => bell.wait_timeout_while(woken, limit, |w| !*w).unwrap_or_else(|e| e.into_inner()).0,
                None => bell.wait_while(woken, |w| !*w).unwrap_or_else(|e| e.into_inner()),
            };
        }
        *woken = false;
    }
}

/// Have the thread look whether there is something to do: a window got the focus, a setting
/// changed, the app lock was won, or the program file was replaced.
pub fn wake(app: &AppHandle) {
    if let Some(updates) = app.try_state::<Updates>() {
        *lock(&updates.woken.0) = true;
        updates.woken.1.notify_one();
    }
}

/// How a copy installed as `bundle` gets a new version.
fn way(bundle: Option<BundleType>, has_key: bool, appimage: bool, in_dpkg: bool) -> UpdateWay {
    match bundle {
        Some(BundleType::Nsis) if has_key => UpdateWay::Itself,
        Some(BundleType::AppImage) if has_key && appimage => UpdateWay::Itself,
        Some(BundleType::Deb) if in_dpkg => UpdateWay::Apt,
        // The .msi may need an administrator; the .deb may have been repackaged for another system.
        _ => UpdateWay::Manual,
    }
}

fn way_here(app: &AppHandle) -> UpdateWay {
    #[cfg(debug_assertions)]
    match std::env::var("NOTEDECK_UPDATE_WAY").as_deref() {
        Ok("itself") => return UpdateWay::Itself,
        Ok("apt") => return UpdateWay::Apt,
        _ => {}
    }
    let updater = app.config().plugins.0.get("updater");
    let has_key = updater.and_then(|u| u.get("pubkey")).and_then(|k| k.as_str()).is_some_and(|k| !k.is_empty());
    #[cfg(target_os = "linux")]
    let appimage = app.env().appimage.is_some();
    #[cfg(not(target_os = "linux"))]
    let appimage = false;
    way(tauri::utils::platform::bundle_type(), has_key, appimage, Path::new(DPKG_LIST).exists())
}

/// Change the status and tell every window about it.
fn change(app: &AppHandle, f: impl FnOnce(&mut UpdateStatus)) {
    let now = {
        let mut status = lock(&app.state::<Updates>().inner().status);
        let before = status.clone();
        f(&mut status);
        if *status == before {
            return;
        }
        status.clone()
    };
    let _ = app.emit("update-status", now);
}

/// The news to show once after an update. A first start has none: everything is new.
fn news(seen: &str, first_start: bool, current: &str) -> String {
    if seen == current || (seen.is_empty() && first_start) {
        return String::new();
    }
    section(CHANGELOG, current).unwrap_or_default().to_string()
}

pub fn start(app: &AppHandle) {
    let current = app.package_info().version.to_string();
    let state = app.state::<AppState>();
    let (seen, first_start, automatic) = {
        let c = lock(&state.config);
        (c.seen_version.clone(), c.roots.is_empty(), !c.update_check_off)
    };
    let news = news(&seen, first_start, &current);
    if news.is_empty() && seen != current {
        remember_seen(&state, &current);
    }
    app.manage(Updates {
        status: Mutex::new(UpdateStatus { current, way: way_here(app), automatic, news, ..Default::default() }),
        ..Default::default()
    });
    // The Mac beta is not part of the releases, so there is nothing to look for.
    if cfg!(target_os = "macos") {
        return;
    }
    // A build made for development has no releases of its own.
    #[cfg(debug_assertions)]
    if std::env::var_os("NOTEDECK_UPDATE_URL").is_none() {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || watch(&app));
}

fn remember_seen(state: &AppState, version: &str) {
    lock(&state.config).seen_version = version.to_string();
    if let Err(e) = state.save_config() {
        eprintln!("updates: {e}");
    }
}

fn unix(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// When to look again if nothing wakes the thread. `None`: only when something does.
fn pause(checks: bool, dpkg_busy: bool, due: SystemTime, now: SystemTime) -> Option<Duration> {
    let check = checks.then(|| due.duration_since(now).unwrap_or_default());
    [check, dpkg_busy.then_some(DPKG_TICK)].into_iter().flatten().min()
}

/// Checks when it is time, and notices a program file that a package manager has replaced. The
/// thread sleeps in between. "Due" is a time on the wall clock: timers stand still while the
/// computer sleeps, and the first focus after that brings a late check.
fn watch(app: &AppHandle) {
    let updates = app.state::<Updates>();
    let mut due = SystemTime::now() + FIRST_CHECK;
    let mut program = Program::here(app);
    let _watcher = program.as_ref().and_then(|p| p.watcher(app));
    let mut dpkg_since: Option<Instant> = None;
    loop {
        // One process looks after the downloads.
        let checks = lock(&updates.status).automatic && crate::desktop::holds_app_lock(app);
        let dpkg_busy = dpkg_since.is_some_and(|t| t.elapsed() < DPKG_LIMIT);
        updates.sleep(pause(checks, dpkg_busy, due, SystemTime::now()));

        match program.as_mut().map(|p| p.look(installed_version)) {
            Some(Look::Busy) => dpkg_since = dpkg_since.or_else(|| Some(Instant::now())),
            Some(Look::Replaced(version)) => {
                dpkg_since = None;
                installed(app, version);
            }
            Some(Look::Same) | None => dpkg_since = None,
        }

        let now = SystemTime::now();
        // Also when the clock was set back by a lot.
        let far = due.duration_since(now).is_ok_and(|d| d > CHECK_EVERY);
        let checks = lock(&updates.status).automatic && crate::desktop::holds_app_lock(app);
        if !checks || (now < due && !far) {
            continue;
        }
        due = match tauri::async_runtime::block_on(check(app)) {
            Ok(()) => SystemTime::now() + CHECK_EVERY,
            Err(e) => {
                eprintln!("updates: {e}");
                SystemTime::now() + RETRY_AFTER
            }
        };
    }
}

/// A package manager has installed `version`.
fn installed(app: &AppHandle, version: String) {
    if version == app.package_info().version.to_string() {
        return;
    }
    change(app, |s| {
        if s.version != version {
            s.notes = String::new();
        }
        s.version = version;
        s.phase = UpdatePhase::Installed;
        s.error = String::new();
    });
}

/// The installed program file, where dpkg looks after it.
struct Program {
    path: PathBuf,
    stamp: Option<(u64, SystemTime)>,
}

#[derive(Debug, PartialEq)]
enum Look {
    Same,
    /// The file is another one, but dpkg is not done with the package.
    Busy,
    Replaced(String),
}

impl Program {
    fn here(app: &AppHandle) -> Option<Self> {
        if lock(&app.state::<Updates>().status).way != UpdateWay::Apt {
            return None;
        }
        let path = std::env::current_exe().ok()?;
        Some(Program { stamp: Self::stamp(&path), path })
    }

    fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
        let m = std::fs::metadata(path).ok()?;
        Some((m.len(), m.modified().ok()?))
    }

    /// Wakes the thread when the file changes. Without it (no watcher to be had) the next focus of
    /// a window does.
    fn watcher(&self, app: &AppHandle) -> Option<notify_debouncer_mini::notify::RecommendedWatcher> {
        use notify_debouncer_mini::notify::{self, EventKind, RecursiveMode, Watcher};
        let (app, path) = (app.clone(), self.path.clone());
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            // The folder is watched, because dpkg puts a new file in place of the old one.
            if event.is_ok_and(|e| !matches!(e.kind, EventKind::Access(_)) && e.paths.contains(&path)) {
                wake(&app);
            }
        })
        .ok()?;
        watcher.watch(self.path.parent()?, RecursiveMode::NonRecursive).ok()?;
        Some(watcher)
    }

    /// Whether the file is still the one that is running, else the `version` dpkg has installed.
    fn look(&mut self, version: impl Fn() -> Option<String>) -> Look {
        let now = Self::stamp(&self.path);
        if now == self.stamp {
            return Look::Same;
        }
        match now.and_then(|_| version()) {
            Some(version) => {
                self.stamp = now;
                Look::Replaced(version)
            }
            None => Look::Busy,
        }
    }
}

fn installed_version() -> Option<String> {
    let out = crate::proc::command("dpkg-query")
        .args(["-W", "-f=${db:Status-Status} ${Version}", "notedeck"])
        .output()
        .ok()?;
    parse_dpkg(&String::from_utf8_lossy(&out.stdout))
}

fn parse_dpkg(out: &str) -> Option<String> {
    let version = out.trim().strip_prefix("installed ")?;
    (!version.is_empty()).then(|| version.to_string())
}

/// Look for a newer version, and download it where NoteDeck installs it itself.
async fn check(app: &AppHandle) -> R<()> {
    let updates = app.state::<Updates>();
    let _one = updates.running.lock().await;
    if matches!(lock(&updates.status).phase, UpdatePhase::Installed) {
        return Ok(());
    }
    change(app, |s| {
        s.checking = true;
        s.error = String::new();
    });
    let result = look(app).await;
    change(app, |s| {
        s.checking = false;
        if let Err(e) = &result {
            s.error = e.clone();
            if s.phase == UpdatePhase::Downloading {
                s.phase = UpdatePhase::Available;
            }
        }
    });
    result
}

async fn look(app: &AppHandle) -> R<()> {
    let updates = app.state::<Updates>();
    #[allow(unused_mut)]
    let mut builder = app.updater_builder().timeout(Duration::from_secs(30)).configure_client(|c| {
        // A download may take long, but not stand still.
        c.connect_timeout(Duration::from_secs(20)).read_timeout(Duration::from_secs(60))
    });
    #[cfg(debug_assertions)]
    {
        if let Ok(url) = std::env::var("NOTEDECK_UPDATE_URL") {
            let url = url.parse().map_err(|e| format!("{e}"))?;
            builder = builder.endpoints(vec![url]).map_err(|e| e.to_string())?;
        }
        if let Ok(key) = std::env::var("NOTEDECK_UPDATE_KEY") {
            builder = builder.pubkey(key);
        }
    }
    let handle = app.clone();
    let updater = builder
        // Windows ends the process without `RunEvent::Exit`.
        .on_before_exit(move || {
            crate::end_children(&handle);
            handle.cleanup_before_exit();
        })
        .build()
        .map_err(|e| e.to_string())?;
    let found = updater.check().await.map_err(|e| format!("Could not look for a new version: {e}"))?;
    change(app, |s| s.checked_at = unix(SystemTime::now()));
    let Some(mut update) = found else {
        change(app, |s| {
            s.phase = UpdatePhase::None;
            s.version = String::new();
            s.notes = String::new();
        });
        lock(&updates.ready).take();
        return Ok(());
    };
    // The version names a file below.
    let version = update.version.clone();
    if version.contains(['/', '\\']) {
        return Err("The new version has a strange name".into());
    }
    if lock(&updates.ready).as_ref().is_some_and(|(u, _)| u.version == version) {
        return Ok(());
    }
    let itself = lock(&updates.status).way == UpdateWay::Itself;
    change(app, |s| {
        s.version = version.clone();
        s.notes = update.body.clone().unwrap_or_default();
        s.phase = if itself { UpdatePhase::Downloading } else { UpdatePhase::Available };
        s.percent = 0;
    });
    if !itself {
        return Ok(());
    }
    update.timeout = None;
    let dir = AppDirs::of(app)?.cache.join("updates");
    let file = dir.join(format!("{version}.update"));
    if !usable(&update, &file) {
        let mut got = 0u64;
        let bytes = update
            .download(
                |chunk, total| {
                    got += chunk as u64;
                    let percent = total.filter(|t| *t > 0).map_or(0, |t| (got * 100 / t).min(100) as u8);
                    change(app, |s| s.percent = percent);
                },
                || {},
            )
            .await
            .map_err(|e| format!("Could not download version {version}: {e}"))?;
        keep_only(&dir, &file, &bytes).map_err(|e| format!("Could not keep the download: {e}"))?;
    }
    crate::mem::trim_heap();
    *lock(&updates.ready) = Some((update, file));
    change(app, |s| s.phase = UpdatePhase::Ready);
    Ok(())
}

/// The download of an earlier run, if it is whole and signed.
fn usable(update: &Update, file: &Path) -> bool {
    std::fs::read(file).is_ok_and(|bytes| update.verify(&bytes).is_ok())
}

/// Store a download in place of the earlier ones.
fn keep_only(dir: &Path, file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    clear(dir);
    std::fs::create_dir_all(dir)?;
    let part = file.with_extension("part");
    std::fs::write(&part, bytes)?;
    std::fs::rename(part, file)
}

/// Remove the downloads in NoteDeck's own cache folder.
fn clear(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = f.path();
        if path.extension().is_some_and(|e| e == "update" || e == "part") {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[tauri::command]
pub fn update_status(updates: State<Updates>) -> UpdateStatus {
    lock(&updates.status).clone()
}

/// "Check now". How it went is in the status.
#[tauri::command]
pub async fn update_check(app: AppHandle) {
    if !cfg!(target_os = "macos") {
        let _ = check(&app).await;
    }
}

#[tauri::command]
pub fn update_set_automatic(app: AppHandle, state: State<AppState>, on: bool) -> R<()> {
    lock(&state.config).update_check_off = !on;
    state.save_config()?;
    change(&app, |s| s.automatic = on);
    wake(&app);
    Ok(())
}

#[tauri::command]
pub fn update_news_seen(app: AppHandle, state: State<AppState>) {
    let current = app.package_info().version.to_string();
    if lock(&state.config).seen_version != current {
        remember_seen(&state, &current);
    }
    change(&app, |s| s.news = String::new());
}

/// Open the page that says how to get the new version.
#[tauri::command]
pub fn update_page(app: AppHandle, updates: State<Updates>) -> R<()> {
    let apt = lock(&updates.status).way == UpdateWay::Apt;
    app.opener().open_url(if apt { APT_PAGE } else { RELEASES }, None::<&str>).map_err(|e| e.to_string())
}

/// A window has saved what it could.
#[tauri::command]
pub fn update_settled(window: WebviewWindow, updates: State<Updates>) {
    lock(&updates.settled).insert(window.label().to_string());
}

/// Start the new version. The window that asks has saved its own file; the others are asked here,
/// and nothing happens while one of them has text that is not on disk. Returns a question that
/// has to be answered first (`force`: it was).
#[tauri::command]
pub async fn update_relaunch(app: AppHandle, window: WebviewWindow, force: bool) -> R<Option<String>> {
    let updates = app.state::<Updates>();
    let phase = lock(&updates.status).phase;
    if !matches!(phase, UpdatePhase::Ready | UpdatePhase::Installed) {
        return Err("There is no new version to start".into());
    }
    let kernels = app.state::<crate::kernel::KernelManager>().count();
    if kernels > 0 && !force {
        let many = if kernels == 1 { "A notebook is" } else { "Notebooks are" };
        return Ok(Some(format!("{many} connected to Python. Relaunching stops it, and variables are lost. Saved cells and results stay.")));
    }
    settle(&app, window.label()).await?;
    let open: Vec<String> = app.state::<crate::unsaved::Unsaved>().names(&app);
    if !open.is_empty() {
        return Err(format!("Save or close this first: {}", open.join(", ")));
    }
    if phase == UpdatePhase::Ready {
        let _one = updates.running.lock().await;
        let Some((update, file)) = lock(&updates.ready).clone() else {
            return Err("The download is gone. Check for updates again.".into());
        };
        // Does not come back on Windows: the setup starts the new version.
        let done = tauri::async_runtime::spawn_blocking(move || -> R<()> {
            let bytes = std::fs::read(&file).map_err(|e| format!("The download is gone: {e}"))?;
            update.install(&bytes).map_err(|e| format!("The new version could not be installed: {e}"))?;
            let _ = std::fs::remove_file(&file);
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        if let Err(e) = done {
            // Downloaded again at the next check.
            lock(&updates.ready).take();
            change(&app, |s| {
                s.phase = UpdatePhase::Available;
                s.error = e.clone();
            });
            return Err(e);
        }
    }
    app.request_restart();
    Ok(None)
}

/// Let the other windows save, and wait until they have.
async fn settle(app: &AppHandle, asking: &str) -> R<()> {
    let updates = app.state::<Updates>();
    lock(&updates.settled).clear();
    let others: Vec<String> = app.webview_windows().into_keys().filter(|l| l == "main" || l.starts_with("tab-")).filter(|l| l != asking).collect();
    if others.is_empty() {
        return Ok(());
    }
    app.emit("update-settle", asking).map_err(|e| e.to_string())?;
    let until = std::time::Instant::now() + SETTLE;
    loop {
        let there = app.webview_windows();
        if others.iter().all(|l| lock(&updates.settled).contains(l) || !there.contains_key(l)) {
            return Ok(());
        }
        if std::time::Instant::now() > until {
            return Err("Another NoteDeck window is still busy. Look at it, then try again.".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_of_package_has_its_way() {
        assert_eq!(way(Some(BundleType::Nsis), true, false, false), UpdateWay::Itself);
        assert_eq!(way(Some(BundleType::AppImage), true, true, false), UpdateWay::Itself);
        assert_eq!(way(Some(BundleType::AppImage), true, false, false), UpdateWay::Manual, "unpacked: there is no file to replace");
        assert_eq!(way(Some(BundleType::Deb), true, false, true), UpdateWay::Apt);
        assert_eq!(way(Some(BundleType::Deb), true, false, false), UpdateWay::Manual, "repackaged for another system");
        assert_eq!(way(Some(BundleType::Msi), true, false, false), UpdateWay::Manual);
        assert_eq!(way(None, true, false, true), UpdateWay::Manual);
        assert_eq!(way(Some(BundleType::App), true, false, false), UpdateWay::Manual);
        assert_eq!(way(Some(BundleType::Dmg), true, false, false), UpdateWay::Manual);
        assert_eq!(way(Some(BundleType::Nsis), false, false, false), UpdateWay::Manual, "no key to check a download with");
    }

    #[test]
    fn dpkg_is_believed_only_when_it_is_done() {
        assert_eq!(parse_dpkg("installed 0.4.0"), Some("0.4.0".into()));
        assert_eq!(parse_dpkg("unpacked 0.4.0"), None);
        assert_eq!(parse_dpkg(""), None);
    }

    #[test]
    fn a_replaced_program_counts_once_dpkg_is_done() {
        let file = std::env::temp_dir().join(format!("nd-program-{}", uuid::Uuid::new_v4()));
        std::fs::write(&file, "old").unwrap();
        let mut p = Program { stamp: Program::stamp(&file), path: file.clone() };
        let done = || Some("0.4.0".to_string());
        assert_eq!(p.look(done), Look::Same);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(p.look(done), Look::Busy, "gone for a moment");
        std::fs::write(&file, "newer").unwrap();
        assert_eq!(p.look(|| None), Look::Busy, "unpacked, not configured");
        assert_eq!(p.look(done), Look::Replaced("0.4.0".into()));
        assert_eq!(p.look(done), Look::Same, "said once");
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn the_thread_sleeps_until_there_is_something_to_do() {
        let now = SystemTime::now();
        let due = now + CHECK_EVERY;
        assert_eq!(pause(true, false, due, now), Some(CHECK_EVERY));
        assert_eq!(pause(true, false, now, due), Some(Duration::ZERO), "late: the computer slept");
        assert_eq!(pause(false, false, due, now), None, "turned off, or another process checks: no timer");
        assert_eq!(pause(true, true, due, now), Some(DPKG_TICK));
        assert_eq!(pause(false, true, due, now), Some(DPKG_TICK));

        let updates = Updates::default();
        *lock(&updates.woken.0) = true;
        updates.sleep(None);
        assert!(!*lock(&updates.woken.0), "a wake-up before the sleep is not lost, and counts once");
        updates.sleep(Some(Duration::from_millis(5)));
    }

    #[test]
    fn news_is_shown_once_and_not_at_the_first_start() {
        assert!(!news("0.3.0", false, "0.3.1").is_empty());
        assert!(!news("", false, "0.3.1").is_empty(), "from a version that did not keep this");
        assert!(news("0.3.1", false, "0.3.1").is_empty());
        assert!(news("", true, "0.3.1").is_empty());
        assert!(news("0.3.1", false, "99.0.0").is_empty(), "nothing is written about it");
    }

    #[test]
    fn only_the_newest_download_is_kept() {
        let dir = std::env::temp_dir().join(format!("nd-updates-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for old in ["1.0.0.update", "1.1.0.part", "other.txt"] {
            std::fs::write(dir.join(old), "x").unwrap();
        }
        let file = dir.join("1.2.0.update");
        keep_only(&dir, &file, b"new").unwrap();
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["1.2.0.update", "other.txt"]);
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
