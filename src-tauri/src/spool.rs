//! Quick capture's hand-off between processes: one small file per captured text in
//! `<config folder>/capture/`, and two lock files. It is scoped to the config folder, so an
//! app with its own settings never receives another one's text.
//!
//! `app.lock` is held by the running app as long as it runs: it takes new files in. `drain.lock`
//! is held while files are processed, so no two processes handle the same one. A file is deleted
//! only after its line is written. The locks are the operating system's and end with the process.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::fsutil;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Entry {
    pub text: String,
    /// When it was captured (Unix seconds). It decides the day and the time of the line.
    pub time: i64,
    /// Written just before the note is saved, to tell after a crash whether it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Pending>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Pending {
    pub root: u32,
    pub path: String,
    /// Version of the note once the line is in it.
    pub after: String,
    pub line: String,
    /// How often the note had that line before.
    pub had: usize,
}

pub fn dir(config_dir: &Path) -> PathBuf {
    config_dir.join("capture")
}

fn write(path: &Path, entry: &Entry) -> Result<(), String> {
    let json = serde_json::to_vec(entry).map_err(|e| e.to_string())?;
    fsutil::atomic_write(path, &json)
}

/// Store a captured text; returns the file's name. Names sort by the time of writing.
pub fn add(dir: &Path, entry: &Entry) -> Result<String, String> {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let name = format!("{ms:015}-{}-{:04}.json", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    write(&dir.join(&name), entry)?;
    Ok(name)
}

/// The waiting files, oldest first.
pub fn list(dir: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = read
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".json") && !n.starts_with('.'))
        .collect();
    names.sort();
    names
}

fn lock_file(dir: &Path, name: &str) -> Result<File, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    File::options().read(true).write(true).create(true).truncate(false).open(dir.join(name)).map_err(|e| e.to_string())
}

/// Become the app that takes captures in, until the returned file is closed. `None`: another one is.
pub fn app_lock(dir: &Path) -> Option<File> {
    let f = lock_file(dir, "app.lock").ok()?;
    f.try_lock().ok()?;
    Some(f)
}

/// `app_lock`, waiting until whoever holds it ends. `None`: the lock can't be used.
pub fn app_lock_wait(dir: &Path) -> Option<File> {
    let f = lock_file(dir, "app.lock").ok()?;
    f.lock().ok()?;
    Some(f)
}

/// Tell the running app that this process signed in to Google: the one that syncs may be
/// another and asleep.
pub fn tell_google(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    fs::write(dir.join("google"), b"").map_err(|e| e.to_string())
}

/// Did another process say so? Each telling counts once.
pub fn take_google_news(dir: &Path) -> bool {
    fs::remove_file(dir.join("google")).is_ok()
}

/// Is an app running that will take captures in? A shared lock, so two askers don't see each other.
pub fn app_running(dir: &Path) -> bool {
    lock_file(dir, "app.lock").is_ok_and(|f| matches!(f.try_lock_shared(), Err(fs::TryLockError::WouldBlock)))
}

/// Ask the running app to show the quick capture window.
pub fn ask_window(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    fs::write(dir.join("show"), b"").map_err(|e| e.to_string())
}

/// Was the window asked for? Old requests (the app died meanwhile) are dropped.
pub fn take_window_request(dir: &Path) -> bool {
    let p = dir.join("show");
    let Ok(meta) = fs::metadata(&p) else { return false };
    let fresh = meta.modified().ok().and_then(|m| m.elapsed().ok()).is_none_or(|age| age.as_secs() < 30);
    fs::remove_file(&p).is_ok() && fresh
}

/// Folders and files another process was asked to open (`notedeck <path>`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct OpenAsk {
    pub paths: Vec<String>,
    /// The launcher's permission to take the focus ("": none).
    #[serde(default)]
    pub token: String,
}

/// Ask the running app to open them. It removes the returned file when it does.
pub fn ask_open(dir: &Path, ask: &OpenAsk) -> Result<PathBuf, String> {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{ms:015}-{}.open", std::process::id()));
    fsutil::atomic_write(&path, &serde_json::to_vec(ask).map_err(|e| e.to_string())?)?;
    Ok(path)
}

/// What was asked for, oldest first. What nobody took back in time (its process died) is dropped.
pub fn take_open(dir: &Path) -> Vec<OpenAsk> {
    let Ok(read) = fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = read.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|e| e == "open")).collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|p| {
            let fresh = fs::metadata(&p).ok()?.modified().ok().and_then(|m| m.elapsed().ok()).is_none_or(|age| age.as_secs() < 30);
            let ask = fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok());
            // Whoever removes the file opens the paths.
            fs::remove_file(&p).ok()?;
            ask.filter(|_| fresh)
        })
        .collect()
}

/// How one file fared: where its line went, or why it is still waiting.
pub struct Outcome<T> {
    pub name: String,
    pub result: Result<T, String>,
}

/// Process the waiting files that `wanted` picks, oldest first. `apply` writes the line, calling
/// its second argument just before it saves; the file is deleted only when `apply` succeeds.
pub fn drain<T>(
    dir: &Path,
    wanted: impl Fn(&str) -> bool,
    mut apply: impl FnMut(&Entry, &dyn Fn(Pending) -> Result<(), String>) -> Result<T, String>,
) -> Result<Vec<Outcome<T>>, String> {
    let lock = lock_file(dir, "drain.lock")?;
    lock.lock().map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for name in list(dir).into_iter().filter(|n| wanted(n)) {
        let path = dir.join(&name);
        let read = match fs::read(&path) {
            Ok(b) => serde_json::from_slice::<Entry>(&b).map_err(|e| format!("{} can't be read: {e}", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => Err(e.to_string()),
        };
        let result = read.and_then(|entry| {
            let mark = |p: Pending| write(&path, &Entry { pending: Some(p), ..entry.clone() });
            apply(&entry, &mark)
        });
        if result.is_ok() {
            if let Err(e) = fs::remove_file(&path) {
                // It stays marked as pending, so it is recognized as done next time.
                eprintln!("capture: cannot remove {}: {e}", path.display());
            }
        }
        out.push(Outcome { name, result });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;

    fn entry(text: &str) -> Entry {
        Entry { text: text.into(), time: 1_700_000_000, pending: None }
    }

    #[test]
    fn files_are_processed_in_order_and_deleted_only_on_success() {
        let d = temp_dir("spool");
        add(&d, &entry("one")).unwrap();
        let two = add(&d, &entry("two")).unwrap();
        add(&d, &entry("three")).unwrap();
        let mut seen = Vec::new();
        let out = drain(&d, |_| true, |e, _| {
            seen.push(e.text.clone());
            if e.text == "two" { Err("no".into()) } else { Ok(()) }
        })
        .unwrap();
        assert_eq!(seen, ["one", "two", "three"]);
        assert_eq!(out.len(), 3);
        assert_eq!(list(&d), [two]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_crash_leaves_the_file_with_what_was_about_to_happen() {
        let d = temp_dir("spool-crash");
        add(&d, &entry("one")).unwrap();
        let p = Pending { root: 1, path: "a.md".into(), after: "v".into(), line: "- x".into(), had: 0 };
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = drain::<()>(&d, |_| true, |_, mark| {
                mark(p.clone()).unwrap();
                panic!("killed");
            });
        }));
        assert!(crashed.is_err());
        let mut got = None;
        drain(&d, |_| true, |e, _| {
            got = e.pending.clone();
            Ok(())
        })
        .unwrap();
        assert_eq!(got, Some(p));
        assert!(list(&d).is_empty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn two_drains_never_take_the_same_file() {
        let d = temp_dir("spool-two");
        for i in 0..20 {
            add(&d, &entry(&i.to_string())).unwrap();
        }
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let d = d.clone();
                std::thread::spawn(move || drain(&d, |_| true, |e, _| Ok(e.text.clone())).unwrap().len())
            })
            .collect();
        assert_eq!(threads.into_iter().map(|t| t.join().unwrap()).sum::<usize>(), 20);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn only_one_app_takes_captures_in() {
        let d = temp_dir("spool-lock");
        assert!(!app_running(&d));
        let held = app_lock(&d).unwrap();
        assert!(app_running(&d));
        assert!(app_lock(&d).is_none());
        drop(held);
        assert!(!app_running(&d));
        assert!(app_lock(&d).is_some());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn broken_files_stay_and_do_not_block_the_others() {
        let d = temp_dir("spool-bad");
        fs::write(d.join("0.json"), "{half").unwrap();
        fs::write(d.join(".nd-1-1.tmp"), "half").unwrap();
        add(&d, &entry("ok")).unwrap();
        let out = drain(&d, |_| true, |_, _| Ok(())).unwrap();
        assert!(out[0].result.is_err() && out[1].result.is_ok());
        assert_eq!(list(&d), ["0.json"]);
        assert!(!take_window_request(&d));
        ask_window(&d).unwrap();
        assert!(take_window_request(&d));
        assert!(!take_window_request(&d));
        fs::remove_dir_all(&d).unwrap();
    }
}
