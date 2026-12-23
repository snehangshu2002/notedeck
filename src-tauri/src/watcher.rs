//! Watches library folders for changes made outside the app and keeps the
//! index and the UI in sync.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{new_debouncer, DebounceEventResult, Debouncer};
use tauri::{AppHandle, Emitter, Manager};

use crate::db;
use crate::history::Keeper;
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

/// Files seen to go, or to appear, and when.
type Seen = Vec<(Instant, Stamped)>;

/// Carry what belongs to renamed and returned files.
fn carry(root: &Path, db: &Db, adjacent: bool, history: Option<&Keeper>, gone: &mut Seen, fresh: &mut Seen) {
    let list = |v: &Seen| v.iter().map(|(_, f)| f.clone()).collect::<Vec<_>>();
    let (went, came) = (list(gone), list(fresh));
    let stamp = |p: &str| keep::local_stamp(root, p);
    {
        let mut conn = db.lock().unwrap_or_else(|e| e.into_inner());
        let _ = keep::follow_moves(&mut conn, root, adjacent, &went, &came);
        let _ = keep::restore_returned(&mut conn, root, adjacent, stamp);
    }
    // After the lock: the history store can be busy for seconds.
    if let Some(keeper) = history {
        keeper.outside_changes(&went, &came, stamp, i64::MAX);
    }
    // Done with the pairs just followed: left in the lists, their names would make the next
    // rename of the same file look ambiguous. A new name that is gone again stays, as nothing
    // could be followed to it.
    for (old, new) in keep::find_moves(&went, &came) {
        if stamp(&new).is_some() {
            gone.retain(|(_, f)| f.0 != old);
            fresh.retain(|(_, f)| f.0 != new);
        }
    }
}

pub fn watch(app: AppHandle, root_id: u32, root: PathBuf, db: Db) -> Option<WatchHandle> {
    let root_cb = root.clone();
    // A rename arrives as one file gone and one new, not always in the same batch.
    let mut gone: Vec<(Instant, Stamped)> = Vec::new();
    let mut fresh: Vec<(Instant, Stamped)> = Vec::new();
    let mut debouncer = new_debouncer(Duration::from_millis(600), move |res: DebounceEventResult| {
        let Ok(events) = res else { return };
        let mut changed = false;
        let mut relink = false;
        let now = Instant::now();
        gone.retain(|(t, _)| now - *t < RENAME_WINDOW);
        fresh.retain(|(t, _)| now - *t < RENAME_WINDOW);
        for ev in events {
            let Some(rel) = to_rel(&root_cb, &ev.path) else { continue };
            if rel.is_empty() || should_skip(&ev.path, &rel) || crate::meta_sync::is_adjacent_sidecar(&ev.path) {
                continue;
            }
            changed = true;
            if let Some(engine) = app.try_state::<crate::google::engine::Engine>() {
                engine.note_changed(&ev.path, db::now() as u64);
            }
            if ev.path.is_file() {
                fresh.extend(new_file(&root_cb, &db, &ev.path).map(|f| (now, f)));
                relink |= indexer::index_changed(&root_cb, &db, &ev.path);
            } else if !ev.path.exists() {
                let conn = db.lock().unwrap_or_else(|e| e.into_inner());
                gone.extend(db::indexed_stamps(&conn, &rel).unwrap_or_default().into_iter().map(|f| (now, f)));
                let _ = db::remove_index(&conn, &rel);
                relink = true;
            } else if ev.path.is_dir() {
                // A folder appeared (e.g. moved in): index its contents.
                for path in collect_indexable_files(&ev.path) {
                    fresh.extend(new_file(&root_cb, &db, &path).map(|f| (now, f)));
                    relink |= indexer::index_changed(&root_cb, &db, &path);
                }
            }
        }
        if relink {
            indexer::resolve_all_links(&mut db.lock().unwrap_or_else(|e| e.into_inner()));
        }
        if changed {
            let adjacent = app.state::<AppState>().adjacent_sidecars();
            let list = |v: &Seen| v.iter().map(|(_, f)| f.clone()).collect::<Vec<_>>();
            crate::google::follow_outside(&app.state::<AppState>(), root_id, &list(&gone), &list(&fresh));
            let history = crate::commands::keeper(&app.state::<AppState>(), root_id).ok();
            carry(&root_cb, &db, adjacent, history.as_ref(), &mut gone, &mut fresh);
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

    #[test]
    fn a_later_batch_follows_a_renamed_file_on() {
        let dir = temp_dir("chain");
        for name in ["a.md", "plain.md", "one.md"] {
            fs::write(dir.join(name), format!("text of {name}")).unwrap();
        }
        fs::write(dir.join("two.md"), "text of one.md").unwrap();
        let kept = crate::history::testing::Kept::new(&dir);
        for name in ["a.md", "plain.md", "one.md"] {
            kept.keeper.force(name, format!("{name} v1").as_bytes(), "save").unwrap();
        }
        let db: Db = std::sync::Arc::new(std::sync::Mutex::new(db::open(&dir).unwrap()));
        db::set_tags(&mut db.lock().unwrap(), "a.md", &["x".into()]).unwrap();
        let tags = |p: &str| db::get_tags(&db.lock().unwrap(), p).unwrap().len();
        let seen = |p: &str, s: (i64, i64)| (Instant::now(), (p.to_string(), s.0, s.1));
        let stamp_of = |p: &str| stamp(&dir.join(p)).unwrap();
        let (mut gone, mut fresh) = (Vec::new(), Vec::new());

        // One rename per batch, with the lists kept in between as the watcher does.
        let rename = |from: &str, to: &str, gone: &mut Seen, fresh: &mut Seen| {
            let at = stamp_of(from);
            fs::rename(dir.join(from), dir.join(to)).unwrap();
            gone.push(seen(from, at));
            fresh.push(seen(to, at));
            carry(&dir, &db, false, Some(&kept.next_command()), gone, fresh);
        };
        rename("a.md", "b.md", &mut gone, &mut fresh);
        rename("b.md", "c.md", &mut gone, &mut fresh);
        assert_eq!(kept.of("c.md"), [b"a.md v1"]);
        assert_eq!(tags("c.md"), 1);
        rename("c.md", "a.md", &mut gone, &mut fresh);
        rename("a.md", "d.md", &mut gone, &mut fresh);
        assert_eq!(kept.of("d.md"), [b"a.md v1"]);
        assert_eq!(tags("d.md"), 1);
        // Also for a file without tags or notes, renamed there and back.
        rename("plain.md", "other.md", &mut gone, &mut fresh);
        rename("other.md", "plain.md", &mut gone, &mut fresh);
        assert_eq!(kept.of("plain.md"), [b"plain.md v1"]);
        assert!(gone.is_empty() && fresh.is_empty(), "followed pairs are done with");

        // Two candidates: they stay, for a later batch to tell apart.
        let at = stamp_of("one.md");
        fs::rename(dir.join("one.md"), dir.join("e.md")).unwrap();
        fs::rename(dir.join("two.md"), dir.join("f.md")).unwrap();
        gone.push(seen("one.md", at));
        fresh.extend([seen("e.md", at), seen("f.md", at)]);
        carry(&dir, &db, false, Some(&kept.keeper), &mut gone, &mut fresh);
        assert_eq!((gone.len(), fresh.len()), (1, 2));
        assert_eq!(kept.of("one.md"), [b"one.md v1"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
