//! Watches library folders for changes made outside the app and keeps the
//! index and the UI in sync.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{new_debouncer, DebounceEventResult, Debouncer};
use tauri::{AppHandle, Emitter, Manager};

use crate::db;
use crate::indexer;
use crate::keep::{self, Stamped};
use crate::library::{is_ignored_dir, is_skipped, stamp};
use crate::state::{to_rel, AppState, Db};

pub struct WatchHandle {
    _debouncer: Debouncer<RecommendedWatcher>,
}

/// `rel` is `abs` relative to the library root. A deleted `abs` can't be told apart from a file.
fn should_skip(abs: &Path, rel: &str) -> bool {
    let (parents, name) = rel.rsplit_once('/').unwrap_or(("", rel));
    parents.split('/').any(is_ignored_dir) || is_skipped(abs, name)
}

fn collect_indexable_files(dir: &Path) -> Vec<PathBuf> {
    let walker = walkdir::WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !is_skipped(e.path(), &e.file_name().to_string_lossy()));
    walker
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .collect()
}

/// How long a vanished file waits for its new name.
const RENAME_WINDOW: Duration = Duration::from_secs(10);

/// `abs` with its stamp, if the index doesn't know it yet.
fn new_file(root: &Path, db: &Db, abs: &Path) -> Option<Stamped> {
    let rel = to_rel(root, abs)?;
    let (mtime, size) = stamp(abs)?;
    let conn = db.lock().unwrap_or_else(|e| e.into_inner());
    db::file_stamp(&conn, &rel).is_none().then_some((rel, mtime, size))
}

pub fn watch(app: AppHandle, root_id: u32, root: PathBuf, db: Db) -> Option<WatchHandle> {
    let root_cb = root.clone();
    // A rename arrives as one file gone and one new, not always in the same batch.
    let mut gone: Vec<(Instant, Stamped)> = Vec::new();
    let mut fresh: Vec<(Instant, Stamped)> = Vec::new();
    let mut debouncer = new_debouncer(Duration::from_millis(600), move |res: DebounceEventResult| {
        let Ok(events) = res else { return };
        let mut changed = false;
        let now = Instant::now();
        gone.retain(|(t, _)| now - *t < RENAME_WINDOW);
        fresh.retain(|(t, _)| now - *t < RENAME_WINDOW);
        for ev in events {
            let Some(rel) = to_rel(&root_cb, &ev.path) else { continue };
            if rel.is_empty() || should_skip(&ev.path, &rel) || crate::meta_sync::is_adjacent_sidecar(&ev.path) {
                continue;
            }
            changed = true;
            if ev.path.is_file() {
                fresh.extend(new_file(&root_cb, &db, &ev.path).map(|f| (now, f)));
                indexer::index_file(&root_cb, &db, &ev.path);
            } else if !ev.path.exists() {
                let conn = db.lock().unwrap_or_else(|e| e.into_inner());
                gone.extend(db::indexed_stamps(&conn, &rel).unwrap_or_default().into_iter().map(|f| (now, f)));
                let _ = db::remove_index(&conn, &rel);
            } else if ev.path.is_dir() {
                // A folder appeared (e.g. moved in): index its contents.
                for path in collect_indexable_files(&ev.path) {
                    fresh.extend(new_file(&root_cb, &db, &path).map(|f| (now, f)));
                    indexer::index_file(&root_cb, &db, &path);
                }
            }
        }
        if changed {
            let adjacent = app.state::<AppState>().adjacent_sidecars();
            let list = |v: &[(Instant, Stamped)]| v.iter().map(|(_, f)| f.clone()).collect::<Vec<_>>();
            {
                let mut conn = db.lock().unwrap_or_else(|e| e.into_inner());
                let _ = keep::follow_moves(&mut conn, &root_cb, adjacent, &list(&gone), &list(&fresh));
                let _ = keep::restore_returned(&mut conn, &root_cb, adjacent, |p| keep::local_stamp(&root_cb, p));
            }
            let _ = app.emit("library-changed", root_id);
        }
    })
    .ok()?;
    debouncer.watcher().watch(&root, RecursiveMode::Recursive).ok()?;
    Some(WatchHandle { _debouncer: debouncer })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-watcher-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn skips_hidden_and_ignored_folders() {
        let dir = temp_dir("filter");
        fs::write(dir.join("visible.md"), "ok").unwrap();
        fs::write(dir.join(".hidden.md"), "skip").unwrap();
        fs::write(dir.join("~$lock.docx"), "skip").unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join(".git/config"), "skip").unwrap();
        fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        fs::write(dir.join("node_modules/pkg/index.js"), "skip").unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/keep.md"), "ok").unwrap();
        fs::create_dir_all(dir.join("sub/node_modules")).unwrap();
        fs::write(dir.join("sub/node_modules/dep.js"), "skip").unwrap();

        fs::create_dir_all(dir.join("target/debug")).unwrap();
        fs::write(dir.join("target/debug/notes.txt"), "skip").unwrap();
        fs::write(dir.join("build"), "a file, not a folder").unwrap();

        let mut names: Vec<String> = collect_indexable_files(&dir)
            .into_iter()
            .map(|p| to_rel(&dir, &p).unwrap())
            .collect();
        names.sort();

        assert_eq!(names, vec!["build", "sub/keep.md", "visible.md"]);
        let skip = |rel: &str| should_skip(&dir.join(rel), rel);
        assert!(skip(".hidden"));
        assert!(skip("~$temp.docx"));
        assert!(skip("node_modules"));
        assert!(skip("target/debug/notes.txt"));
        assert!(skip("sub/node_modules/gone.js"), "deleted files in ignored folders are skipped too");
        assert!(!skip("build"));
        assert!(!skip("notes"));
        let _ = fs::remove_dir_all(&dir);
    }
}
