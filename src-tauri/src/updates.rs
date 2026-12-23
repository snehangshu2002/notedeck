//! New versions of NoteDeck. The Windows setup and the AppImage are replaced by NoteDeck itself:
//! downloaded in the background, checked against the public key in `tauri.conf.json`, installed at
//! a relaunch. A package that apt or another package manager looks after is left to it: NoteDeck
//! only says that there is a newer version, and notices when it has been installed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use notedeck_types::updates::{section, UpdatePhase, UpdateStatus, UpdateWay};
use tauri::utils::config::BundleType;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, UpdaterExt};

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
const TICK: Duration = Duration::from_secs(5);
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
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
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

/// Checks now and then, and watches for a program file that a package manager has replaced. The
/// clock on the wall is used, because the other one stands still while the computer sleeps.
fn watch(app: &AppHandle) {
    let mut due = SystemTime::now() + FIRST_CHECK;
    let mut program = Program::here(app);
    loop {
        std::thread::sleep(TICK);
        if let Some(version) = program.as_mut().and_then(|p| p.replaced()) {
            let current = app.package_info().version.to_string();
            if version != current {
                change(app, |s| {
                    if s.version != version {
                        s.notes = String::new();
                    }
                    s.version = version;
                    s.phase = UpdatePhase::Installed;
                    s.error = String::new();
                });
            }
        }
        let now = SystemTime::now();
        // Also after the clock was set back by a lot.
        let far = due.duration_since(now).is_ok_and(|d| d > CHECK_EVERY);
        if now < due && !far {
            continue;
        }
        due = now + CHECK_EVERY;
        // One process looks after the downloads.
        if !lock(&app.state::<Updates>().status).automatic || !crate::desktop::holds_app_lock(app) {
            due = now + RETRY_AFTER;
            continue;
        }
        if let Err(e) = tauri::async_runtime::block_on(check(app)) {
            eprintln!("updates: {e}");
            due = now + RETRY_AFTER;
        }
    }
}

/// The installed program file, where dpkg looks after it.
struct Program {
    path: PathBuf,
    stamp: Option<(u64, SystemTime)>,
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

    /// The version dpkg has installed, once the file is no longer the one that is running.
    fn replaced(&mut self) -> Option<String> {
        let now = Self::stamp(&self.path)?;
        if Some(now) == self.stamp {
            return None;
        }
        // Not before dpkg is done with the package: asked again at the next tick.
        let version = installed_version()?;
        self.stamp = Some(now);
        Some(version)
    }
}

fn installed_version() -> Option<String> {
    let out = std::process::Command::new("dpkg-query")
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
    let _ = check(&app).await;
}

#[tauri::command]
pub fn update_set_automatic(app: AppHandle, state: State<AppState>, on: bool) -> R<()> {
    lock(&state.config).update_check_off = !on;
    state.save_config()?;
    change(&app, |s| s.automatic = on);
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
        assert_eq!(way(Some(BundleType::Nsis), false, false, false), UpdateWay::Manual, "no key to check a download with");
    }

    #[test]
    fn dpkg_is_believed_only_when_it_is_done() {
        assert_eq!(parse_dpkg("installed 0.4.0"), Some("0.4.0".into()));
        assert_eq!(parse_dpkg("unpacked 0.4.0"), None);
        assert_eq!(parse_dpkg(""), None);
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
