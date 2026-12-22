//! Version history: snapshots of files as they were before NoteDeck changed them. One store for
//! all libraries, in `<app data dir>/history/`, so nothing is added to the libraries themselves.
//!
//! `index.db` says which file had which content when; the content is in `blobs/<aa>/<sha256>`,
//! stored once however many versions have it. A version points to a file id, never to a path, so
//! a rename or move only changes the `files` row.
//!
//! Two app processes may use the store at once, so nothing about it is cached in memory:
//! * A blob is written before the row that names it. A leftover blob is harmless.
//! * A blob is unlinked only inside an IMMEDIATE transaction that has seen no version naming it,
//!   and a row is inserted only inside an IMMEDIATE transaction that has seen the blob is there
//!   (writing it again if not). SQLite runs those one at a time, so pruning in one process
//!   cannot leave a row in another without its content.
//! * The age margin on unreferenced blobs spares ones that are about to get their row.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, UNIX_EPOCH};

use notedeck_types::{Config, HistoryVersion};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};

use crate::fsutil;
use crate::remote::{self, RemoteSpec};
use crate::state::Loc;

/// Ordinary snapshots of one file are at least this far apart within a session.
const EVERY_SECS: i64 = 5 * 60;
/// How often saving may start a background prune.
const PRUNE_EVERY_SECS: i64 = 10 * 60;
/// An unreferenced blob younger than this may still be waiting for its row.
const ORPHAN_SECS: i64 = 60 * 60;
const BUSY_TIMEOUT: Duration = Duration::from_secs(3);
const SCHEMA_VERSION: i64 = 1;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// Versions older than this are removed. 0: no age limit.
    pub days: u32,
    /// Largest total size of the stored content. 0: no size limit.
    pub max_bytes: u64,
}

impl Limits {
    pub fn of(config: &Config) -> Limits {
        Limits { days: config.history_days, max_bytes: u64::from(config.history_max_mb) * 1024 * 1024 }
    }

    fn too_big(&self, len: usize) -> bool {
        self.max_bytes > 0 && len as u64 > self.max_bytes
    }
}

/// What an ordinary snapshot did.
#[derive(Debug, Default)]
pub struct Ordinary {
    /// The version that now holds the content: a new one, or the newest one if it already did
    /// (its time is then brought up to now). `None` if nothing was done.
    pub taken: Option<i64>,
    /// Something to tell the user: history failed, for the first time this session.
    pub notice: Option<String>,
}

#[derive(Default)]
struct Session {
    /// File id -> when this session last added a version of it.
    taken: HashMap<i64, i64>,
    told: bool,
    pruned: Option<i64>,
}

pub struct History {
    dir: PathBuf,
    session: Mutex<Session>,
}

/// What a library is called in the store: the same after it is removed and added again.
pub fn library_key(root: &str) -> Result<String, String> {
    if remote::is_remote(root) {
        return RemoteSpec::parse(root).map(|s| s.url()).ok_or_else(|| "Invalid SSH library address".into());
    }
    let dir = Path::new(root).canonicalize().map_err(|_| "Invalid library root".to_string())?;
    Ok(dir.to_string_lossy().into_owned())
}

/// The one spelling of a library-relative path used in the store.
fn rel_key(rel: &str) -> Result<String, String> {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.is_empty() || parts.contains(&"..") {
        return Err("Invalid path".into());
    }
    Ok(parts.join("/"))
}

fn hash_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn db_err(e: rusqlite::Error) -> String {
    format!("History index: {e}")
}

/// History holds private notes: close it to other users.
fn restrict(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

fn private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
    restrict(path, 0o700)
}

fn immediate(conn: &mut Connection) -> Result<Transaction<'_>, String> {
    conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)
}

fn live_file(conn: &Connection, library: &str, path: &str) -> Result<Option<i64>, String> {
    conn.query_row("SELECT id FROM files WHERE library = ?1 AND path = ?2 AND trashed IS NULL", params![library, path], |r| r.get(0))
        .optional()
        .map_err(db_err)
}

impl History {
    /// Nothing is touched on disk until the store is used, so this cannot fail.
    pub fn new(dir: PathBuf) -> History {
        History { dir, session: Mutex::new(Session::default()) }
    }

    fn session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn blob_path(&self, hash: &str) -> PathBuf {
        self.dir.join("blobs").join(hash.get(..2).unwrap_or("00")).join(hash)
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("index.db")
    }

    /// Open the index, creating the store if need be.
    fn open(&self) -> Result<Connection, String> {
        private_dir(&self.dir)?;
        let db = self.index_path();
        // Created here so that it, and the WAL files SQLite copies its mode to, are private.
        let mut options = fs::OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&db).map_err(|e| format!("{}: {e}", db.display()))?;
        restrict(&db, 0o600)?;
        let mut conn = Connection::open(&db).map_err(db_err)?;
        conn.busy_timeout(BUSY_TIMEOUT).map_err(db_err)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;").map_err(db_err)?;
        let user_version = |c: &Connection| c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map_err(db_err);
        match user_version(&conn)? {
            SCHEMA_VERSION => {}
            0 => {
                let tx = immediate(&mut conn)?;
                if user_version(&tx)? == 0 {
                    // AUTOINCREMENT: an id is never used again after its row is pruned.
                    // `trashed` is when the file left (NULL: it is there); `mtime` and `size`
                    // are to recognise it when it comes back.
                    tx.execute_batch(
                        "CREATE TABLE files(
                             id INTEGER PRIMARY KEY AUTOINCREMENT,
                             library TEXT NOT NULL,
                             path TEXT NOT NULL,
                             trashed INTEGER,
                             mtime INTEGER,
                             size INTEGER);
                         CREATE UNIQUE INDEX files_live ON files(library, path) WHERE trashed IS NULL;
                         CREATE TABLE versions(
                             id INTEGER PRIMARY KEY AUTOINCREMENT,
                             file INTEGER NOT NULL REFERENCES files(id),
                             time INTEGER NOT NULL,
                             hash TEXT NOT NULL,
                             size INTEGER NOT NULL,
                             reason TEXT NOT NULL);
                         CREATE INDEX versions_file ON versions(file, time);
                         CREATE INDEX versions_hash ON versions(hash);
                         PRAGMA user_version = 1;",
                    )
                    .map_err(db_err)?;
                }
                tx.commit().map_err(db_err)?;
            }
            v => return Err(format!("The history was made by a newer version of NoteDeck (format {v})")),
        }
        Ok(conn)
    }

    /// Make sure the blob for `hash` is there and holds `bytes`.
    fn write_blob(&self, hash: &str, bytes: &[u8]) -> Result<(), String> {
        let path = self.blob_path(hash);
        if fs::read(&path).is_ok_and(|cur| hash_of(&cur) == hash) {
            // Young again, so a prune elsewhere leaves it alone until it has its row.
            if let Ok(f) = fs::File::options().write(true).open(&path) {
                let _ = f.set_modified(std::time::SystemTime::now());
            }
            return Ok(());
        }
        let dir = path.parent().ok_or("Invalid path")?;
        private_dir(&self.dir.join("blobs"))?;
        private_dir(dir)?;
        fsutil::atomic_write(&path, bytes).map_err(|e| format!("Cannot write history: {e}"))?;
        restrict(&path, 0o600)
    }

    fn add(&self, library: &str, rel: &str, bytes: &[u8], reason: &str, now: i64, ordinary: bool) -> Result<Option<i64>, String> {
        let rel = rel_key(rel)?;
        let mut conn = self.open()?;
        if ordinary {
            if let Some(file) = live_file(&conn, library, &rel)? {
                let last = self.session().taken.get(&file).copied();
                if last.is_some_and(|t| (0..EVERY_SECS).contains(&(now - t))) {
                    return Ok(None);
                }
            }
        }
        let hash = hash_of(bytes);
        self.write_blob(&hash, bytes)?;
        let tx = immediate(&mut conn)?;
        let file = match live_file(&tx, library, &rel)? {
            Some(id) => id,
            None => {
                tx.execute("INSERT INTO files(library, path) VALUES (?1, ?2)", params![library, rel]).map_err(db_err)?;
                tx.last_insert_rowid()
            }
        };
        if !self.blob_path(&hash).is_file() {
            self.write_blob(&hash, bytes)?; // pruned since it was written above
        }
        if ordinary {
            // By id, not time: a version made while the clock was wrong must not mislead.
            let newest: Option<(i64, String)> = tx
                .query_row("SELECT id, hash FROM versions WHERE file = ?1 ORDER BY id DESC LIMIT 1", [file], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
                .map_err(db_err)?;
            if let Some((id, _)) = newest.filter(|(_, h)| *h == hash) {
                // This content was current until now: its age counts from here.
                tx.execute("UPDATE versions SET time = MAX(time, ?2) WHERE id = ?1", params![id, now]).map_err(db_err)?;
                tx.commit().map_err(db_err)?;
                self.session().taken.insert(file, now);
                return Ok(Some(id));
            }
        }
        tx.execute(
            "INSERT INTO versions(file, time, hash, size, reason) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![file, now, hash, bytes.len() as i64, reason],
        )
        .map_err(db_err)?;
        let id = tx.last_insert_rowid();
        tx.commit().map_err(db_err)?;
        self.session().taken.insert(file, now);
        Ok(Some(id))
    }

    /// Log a failure; the first one of a session also comes back as a message for the user.
    fn failed(&self, what: &str, err: &str) -> Option<String> {
        eprintln!("history: {what}: {err}");
        let mut session = self.session();
        if std::mem::replace(&mut session.told, true) {
            return None;
        }
        Some(format!(
            "Your file was saved, but NoteDeck could not keep its previous version in the history.\n\n{what}: {err}"
        ))
    }

    /// Keep `bytes` as the earlier content of a file, unless this session did so in the last
    /// five minutes. If the newest version already holds them, no version is added. Never fails: the save it goes
    /// with must not depend on it.
    pub fn snapshot(&self, library: &str, rel: &str, bytes: &[u8], now: i64, limits: Limits) -> Ordinary {
        if limits.too_big(bytes.len()) {
            eprintln!("history: {rel}: larger than the whole size limit, not kept");
            return Ordinary::default();
        }
        match self.add(library, rel, bytes, "save", now, true) {
            Ok(taken) => Ordinary { taken, notice: None },
            Err(e) => Ordinary { taken: None, notice: self.failed(rel, &e) },
        }
    }

    /// Keep `bytes` now, whatever was kept before. `Err` when that isn't possible, so that the
    /// caller can stop instead of destroying the only copy.
    #[allow(dead_code)] // B2: before a restore, "Keep mine", git pull/discard and bulk changes.
    pub fn snapshot_forced(&self, library: &str, rel: &str, bytes: &[u8], reason: &str, now: i64, limits: Limits) -> Result<i64, String> {
        if limits.too_big(bytes.len()) {
            return Err(format!("{rel} is larger than the whole history size limit"));
        }
        self.add(library, rel, bytes, reason, now, false)?.ok_or_else(|| "No version was added".into())
    }

    /// The versions of a file, newest first (in the order they were made, whatever the clock said).
    pub fn list(&self, library: &str, rel: &str) -> Result<Vec<HistoryVersion>, String> {
        let rel = rel_key(rel)?;
        if !self.index_path().try_exists().map_err(|e| e.to_string())? {
            return Ok(Vec::new());
        }
        let conn = self.open()?;
        let mut stmt = conn
            .prepare(
                "SELECT v.id, v.time, v.size, v.reason FROM versions v JOIN files f ON f.id = v.file
                 WHERE f.library = ?1 AND f.path = ?2 AND f.trashed IS NULL
                 ORDER BY v.id DESC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![library, rel], |r| {
                Ok(HistoryVersion { id: r.get(0)?, time: r.get(1)?, size: r.get::<_, i64>(2)? as u64, reason: r.get(3)? })
            })
            .map_err(db_err)?;
        rows.collect::<Result<_, _>>().map_err(db_err)
    }

    /// The content of a version, checked against its hash: never wrong bytes.
    #[allow(dead_code)] // B4: preview, diff, restore and "Save as a copy".
    pub fn read(&self, version: i64) -> Result<Vec<u8>, String> {
        let hash: String = self
            .open()?
            .query_row("SELECT hash FROM versions WHERE id = ?1", [version], |r| r.get(0))
            .optional()
            .map_err(db_err)?
            .ok_or("This version is no longer in the history")?;
        let bytes = fs::read(self.blob_path(&hash)).map_err(|e| format!("The content of this version can't be read: {e}"))?;
        if hash_of(&bytes) != hash {
            return Err("The content of this version is damaged".into());
        }
        Ok(bytes)
    }

    /// Move the history of a file, or of everything in a folder, to its new path. Call it only
    /// after the rename itself succeeded: whatever was at the destination is then gone, so its
    /// history (for a folder, everything under it) is set aside as trashed, also when the
    /// source has none.
    #[allow(dead_code)] // B3: renames and moves.
    pub fn rename(&self, library: &str, old: &str, new: &str, now: i64) -> Result<(), String> {
        let (old, new) = (rel_key(old)?, rel_key(new)?);
        if old == new || !self.index_path().try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        let mut conn = self.open()?;
        let tx = immediate(&mut conn)?;
        // `substr`, not LIKE, so `_` and `%` in names mean only themselves. It counts characters.
        let under = |path: &str| -> Result<Vec<i64>, String> {
            let prefix = format!("{path}/");
            let mut stmt = tx
                .prepare("SELECT id FROM files WHERE library = ?1 AND trashed IS NULL AND (path = ?2 OR substr(path, 1, ?3) = ?4)")
                .map_err(db_err)?;
            let rows = stmt.query_map(params![library, path, prefix.chars().count() as i64, prefix], |r| r.get(0)).map_err(db_err)?;
            rows.collect::<Result<_, _>>().map_err(db_err)
        };
        let moving = under(&old)?;
        for id in under(&new)?.into_iter().filter(|id| !moving.contains(id)) {
            tx.execute("UPDATE files SET trashed = ?2 WHERE id = ?1", params![id, now]).map_err(db_err)?;
        }
        for id in moving {
            tx.execute("UPDATE files SET path = ?2 || substr(path, ?3) WHERE id = ?1", params![id, new, old.chars().count() as i64 + 1])
                .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    /// Apply the limits, then delete content that no version uses. `keep` is a version that
    /// must stay (the one just taken).
    pub fn prune(&self, now: i64, limits: Limits, keep: Option<i64>) -> Result<(), String> {
        if !self.index_path().try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        let mut conn = self.open()?;
        let keep = keep.unwrap_or(-1);
        let mut freed = HashSet::new();
        let tx = immediate(&mut conn)?;
        {
            // Oldest first, with what the size limit needs to know about each.
            let versions: Vec<(i64, i64, String, u64)> = {
                let mut stmt = tx.prepare("SELECT id, time, hash, size FROM versions ORDER BY time, id").map_err(db_err)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? as u64)))
                    .map_err(db_err)?;
                rows.collect::<Result<_, _>>().map_err(db_err)?
            };
            let mut uses: HashMap<&str, usize> = HashMap::new();
            let mut total = 0;
            for (_, _, hash, size) in &versions {
                let n = uses.entry(hash).or_default();
                if *n == 0 {
                    total += size;
                }
                *n += 1;
            }
            let oldest = (limits.days > 0).then(|| now - i64::from(limits.days) * 86_400);
            for (id, time, hash, size) in &versions {
                let expired = oldest.is_some_and(|o| *time < o);
                let over = limits.max_bytes > 0 && total > limits.max_bytes;
                if *id == keep || !(expired || over) {
                    continue;
                }
                tx.execute("DELETE FROM versions WHERE id = ?1", [id]).map_err(db_err)?;
                let n = uses.entry(hash).or_default();
                *n -= 1;
                if *n == 0 {
                    total -= size;
                    freed.insert(hash.clone());
                }
            }
        }
        tx.execute("DELETE FROM files WHERE NOT EXISTS (SELECT 1 FROM versions WHERE file = files.id)", []).map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        self.sweep(&mut conn, &freed, now)
    }

    /// Unlink what was just freed, and old leftovers, if still no version names them.
    fn sweep(&self, conn: &mut Connection, freed: &HashSet<String>, now: i64) -> Result<(), String> {
        let old = |entry: &fs::DirEntry| {
            let modified = entry.metadata().and_then(|m| m.modified()).ok();
            modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).is_some_and(|t| now - t.as_secs() as i64 > ORPHAN_SECS)
        };
        let Ok(folders) = fs::read_dir(self.dir.join("blobs")) else { return Ok(()) };
        let mut doomed = Vec::new();
        for folder in folders.flatten() {
            let Ok(files) = fs::read_dir(folder.path()) else { continue };
            for entry in files.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(".nd-") {
                    if old(&entry) {
                        let _ = fs::remove_file(entry.path()); // a write that was cut off
                    }
                } else if name.len() == 64 && (freed.contains(&name) || old(&entry)) {
                    doomed.push((name, entry.path()));
                }
            }
        }
        // In batches, so that a save never waits long for the write lock.
        for batch in doomed.chunks(64) {
            let tx = immediate(conn)?;
            for (hash, path) in batch {
                let used: bool =
                    tx.query_row("SELECT EXISTS(SELECT 1 FROM versions WHERE hash = ?1)", [hash], |r| r.get(0)).map_err(db_err)?;
                if !used {
                    let _ = fs::remove_file(path);
                }
            }
            tx.commit().map_err(db_err)?;
        }
        Ok(())
    }

    /// `prune` on its own thread.
    pub fn prune_in_background(self: &Arc<Self>, now: i64, limits: Limits, keep: Option<i64>) {
        self.session().pruned = Some(now);
        let history = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = history.prune(now, limits, keep) {
                eprintln!("history: cannot apply the limits: {e}");
            }
        });
    }

    fn prune_due(&self, now: i64) -> bool {
        self.session().pruned.is_none_or(|t| !(0..PRUNE_EVERY_SECS).contains(&(now - t)))
    }
}

/// Save the text of an editor, keeping what it replaces. Returns the new version of the file and,
/// if the history failed, a message for the user. `root` is the library's configured path.
#[allow(clippy::too_many_arguments)]
pub fn save_text(
    history: &Arc<History>,
    loc: &Loc,
    root: &str,
    rel: &str,
    text: &str,
    expected: Option<&str>,
    now: i64,
    limits: Limits,
) -> Result<(String, Option<String>), String> {
    // A refused save returns here: nothing is kept and the five minutes are not used up.
    let (version, old) = loc.save_text_replacing(rel, text, expected)?;
    let Some(old) = old.filter(|o| o != text.as_bytes()) else { return Ok((version, None)) };
    if !was_replaced(&old, expected) {
        eprintln!("history: {rel}: changed while it was being saved, earlier version not kept");
        return Ok((version, None));
    }
    let kept = match library_key(root) {
        Ok(library) => history.snapshot(&library, rel, &old, now, limits),
        Err(e) => Ordinary { taken: None, notice: history.failed(rel, &e) },
    };
    if kept.taken.is_some() && history.prune_due(now) {
        history.prune_in_background(now, limits, kept.taken);
    }
    Ok((version, kept.notice))
}

/// After a save went through, the file had `expected` when it was replaced. If what was read
/// before is something else, the file changed in between and `old` is not what was replaced.
fn was_replaced(old: &[u8], expected: Option<&str>) -> bool {
    expected.is_none_or(|e| fsutil::version(old) == e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;

    const NOW: i64 = 1_700_000_000;
    const DAY: i64 = 86_400;
    const NONE: Limits = Limits { days: 0, max_bytes: 0 };
    const LIB: &str = "/notes";

    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn store(tag: &str) -> (Tmp, Arc<History>) {
        let dir = temp_dir(&format!("history-{tag}"));
        let history = Arc::new(History::new(dir.join("history")));
        (Tmp(dir), history)
    }

    fn keep(h: &History, rel: &str, text: &str, now: i64) -> i64 {
        h.snapshot_forced(LIB, rel, text.as_bytes(), "test", now, NONE).unwrap()
    }

    fn contents(h: &History, library: &str, rel: &str) -> Vec<String> {
        h.list(library, rel).unwrap().iter().map(|v| String::from_utf8(h.read(v.id).unwrap()).unwrap()).collect()
    }

    fn blobs(h: &History) -> usize {
        let Ok(folders) = fs::read_dir(h.dir.join("blobs")) else { return 0 };
        folders.flatten().map(|f| fs::read_dir(f.path()).unwrap().count()).sum()
    }

    #[test]
    fn the_same_content_is_stored_once() {
        let (_tmp, h) = store("dedup");
        keep(&h, "a.md", "same", NOW);
        keep(&h, "a.md", "same", NOW + 1);
        keep(&h, "b.md", "same", NOW + 2);
        assert_eq!(h.list(LIB, "a.md").unwrap().len(), 2);
        assert_eq!(h.list(LIB, "b.md").unwrap().len(), 1);
        assert_eq!(blobs(&h), 1);
        // An ordinary snapshot doesn't add a row for what the newest version holds.
        let fresh = History::new(h.dir.clone());
        fresh.snapshot(LIB, "a.md", b"same", NOW + 1000, NONE);
        assert_eq!(h.list(LIB, "a.md").unwrap().len(), 2);
    }

    #[test]
    fn ordinary_snapshots_are_five_minutes_apart_and_forced_ones_are_not() {
        let (_tmp, h) = store("interval");
        let take = |h: &History, text: &str, at: i64| h.snapshot(LIB, "a.md", text.as_bytes(), at, NONE).taken.is_some();
        assert!(take(&h, "1", NOW), "the first save of a session");
        assert!(!take(&h, "2", NOW + EVERY_SECS - 1));
        keep(&h, "a.md", "3", NOW + 10);
        assert!(!take(&h, "4", NOW + 10 + EVERY_SECS - 1), "counted from the forced one");
        assert!(take(&h, "5", NOW + 10 + EVERY_SECS));
        assert_eq!(contents(&h, LIB, "a.md"), ["5", "3", "1"]);
        let reasons: Vec<String> = h.list(LIB, "a.md").unwrap().into_iter().map(|v| v.reason).collect();
        assert_eq!(reasons, ["save", "test", "save"]);
        // A new session takes one again at once.
        let next = History::new(h.dir.clone());
        assert!(take(&next, "6", NOW + 10 + EVERY_SECS + 1));
    }

    #[test]
    fn saving_keeps_the_replaced_text_and_a_refused_save_keeps_nothing() {
        let (tmp, h) = store("save");
        let lib = tmp.0.join("lib");
        fs::create_dir_all(&lib).unwrap();
        let (loc, root) = (Loc::Local(lib.clone()), lib.to_string_lossy().into_owned());
        let key = library_key(&root).unwrap();
        let save = |text: &str, expected: &str, at: i64| save_text(&h, &loc, &root, "a.md", text, Some(expected), at, NONE);
        let version = |text: &str| fsutil::version(text.as_bytes());

        save("new", &version(""), NOW).unwrap();
        assert!(h.list(&key, "a.md").unwrap().is_empty(), "a new file has nothing to keep");
        fs::write(lib.join("a.md"), "outside").unwrap();
        assert!(save("mine", &version("new"), NOW + 1).unwrap_err().starts_with(notedeck_types::CONFLICT_PREFIX));
        assert!(h.list(&key, "a.md").unwrap().is_empty(), "a refused save");
        save("mine", &version("outside"), NOW + 2).unwrap();
        assert_eq!(contents(&h, &key, "a.md"), ["outside"]);
        assert_eq!(fs::read_to_string(lib.join("a.md")).unwrap(), "mine");
    }

    #[test]
    fn pruning_by_age() {
        let (_tmp, h) = store("age");
        keep(&h, "a.md", "old", NOW - 31 * DAY);
        keep(&h, "a.md", "recent", NOW - 29 * DAY);
        keep(&h, "b.md", "only old", NOW - 40 * DAY);
        let just_taken = keep(&h, "c.md", "kept anyway", NOW - 50 * DAY);
        h.prune(NOW, Limits { days: 30, max_bytes: 0 }, Some(just_taken)).unwrap();
        assert_eq!(contents(&h, LIB, "a.md"), ["recent"]);
        assert!(h.list(LIB, "b.md").unwrap().is_empty());
        assert_eq!(contents(&h, LIB, "c.md"), ["kept anyway"]);
        assert_eq!(blobs(&h), 2);
        let files: i64 = h.open().unwrap().query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0)).unwrap();
        assert_eq!(files, 2, "an empty file row is removed");
    }

    #[test]
    fn pruning_by_size_takes_the_oldest_and_keeps_shared_content() {
        let (_tmp, h) = store("size");
        keep(&h, "a.md", "shared----", NOW);
        keep(&h, "a.md", "middle----", NOW + 1);
        keep(&h, "a.md", "shared----", NOW + 2);
        keep(&h, "a.md", "newest----", NOW + 3);
        // 30 distinct bytes. Dropping the oldest frees nothing, so the next one goes too.
        h.prune(NOW + 10, Limits { days: 0, max_bytes: 20 }, None).unwrap();
        assert_eq!(contents(&h, LIB, "a.md"), ["newest----", "shared----"]);
        assert_eq!(blobs(&h), 2);
        // The version just taken stays even if it alone is over the limit.
        let last = h.list(LIB, "a.md").unwrap()[0].id;
        h.prune(NOW + 10, Limits { days: 0, max_bytes: 5 }, Some(last)).unwrap();
        assert_eq!(contents(&h, LIB, "a.md"), ["newest----"]);
        assert_eq!(blobs(&h), 1);
    }

    #[test]
    fn leftover_blobs_go_only_when_old() {
        let (_tmp, h) = store("orphan");
        keep(&h, "a.md", "used", NOW);
        h.write_blob(&hash_of(b"orphan"), b"orphan").unwrap();
        let real = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        h.prune(real, NONE, None).unwrap();
        assert_eq!(blobs(&h), 2, "it may be about to get its row");
        h.prune(real + ORPHAN_SECS + 60, NONE, None).unwrap();
        assert_eq!(blobs(&h), 1);
        assert_eq!(contents(&h, LIB, "a.md"), ["used"]);
    }

    #[test]
    fn a_file_larger_than_the_limit_is_not_kept() {
        let (_tmp, h) = store("big");
        let limits = Limits { days: 0, max_bytes: 3 };
        let got = h.snapshot(LIB, "a.md", b"four", NOW, limits);
        assert!(got.taken.is_none() && got.notice.is_none());
        assert!(h.snapshot_forced(LIB, "a.md", b"four", "test", NOW, limits).is_err());
        assert!(h.list(LIB, "a.md").unwrap().is_empty());
    }

    #[test]
    fn renames_keep_the_versions() {
        let (_tmp, h) = store("rename");
        keep(&h, "a_b%/é.md", "inside", NOW);
        keep(&h, "a_b%/deep/two.md", "deeper", NOW);
        // What LIKE would also match.
        keep(&h, "aXbY/é.md", "look-alike", NOW);
        keep(&h, "a_b%c.md", "sibling", NOW);
        h.snapshot_forced("/other", "a_b%/é.md", b"other library", "test", NOW, NONE).unwrap();
        // Left behind by a file that was deleted outside the app.
        keep(&h, "new_%/é.md", "stale", NOW);

        h.rename(LIB, "a_b%", "new_%", NOW + 1).unwrap();
        assert_eq!(contents(&h, LIB, "new_%/é.md"), ["inside"]);
        assert_eq!(contents(&h, LIB, "new_%/deep/two.md"), ["deeper"]);
        assert!(h.list(LIB, "a_b%/é.md").unwrap().is_empty());
        assert_eq!(contents(&h, LIB, "aXbY/é.md"), ["look-alike"]);
        assert_eq!(contents(&h, LIB, "a_b%c.md"), ["sibling"]);
        assert_eq!(contents(&h, "/other", "a_b%/é.md"), ["other library"]);

        h.rename(LIB, "a_b%c.md", "100%_done.md", NOW + 2).unwrap();
        assert_eq!(contents(&h, LIB, "100%_done.md"), ["sibling"]);
        h.rename(LIB, "100%_done.md", "100%_Done.md", NOW + 3).unwrap();
        assert_eq!(contents(&h, LIB, "100%_Done.md"), ["sibling"]);
        // The same path to itself changes nothing.
        h.rename(LIB, "100%_Done.md", "./100%_Done.md", NOW + 4).unwrap();
        assert_eq!(contents(&h, LIB, "100%_Done.md"), ["sibling"]);
    }

    fn set_aside(h: &History, path: &str) -> Vec<String> {
        let conn = h.open().unwrap();
        let mut stmt = conn
            .prepare("SELECT v.id FROM versions v JOIN files f ON f.id = v.file WHERE f.path = ?1 AND f.trashed IS NOT NULL ORDER BY v.id")
            .unwrap();
        let ids: Vec<i64> = stmt.query_map([path], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        ids.into_iter().map(|id| String::from_utf8(h.read(id).unwrap()).unwrap()).collect()
    }

    #[test]
    fn a_rename_onto_history_sets_it_aside_even_from_a_file_without_any() {
        let (_tmp, h) = store("rename-aside");
        keep(&h, "a.md", "gone file", NOW);
        keep(&h, "dir/x.md", "gone x", NOW);
        keep(&h, "dir/deep/y.md", "gone y", NOW);
        keep(&h, "dirt.md", "neighbour", NOW);
        h.rename(LIB, "fresh.md", "a.md", NOW + 1).unwrap();
        h.rename(LIB, "other-dir", "dir", NOW + 1).unwrap();
        for path in ["a.md", "dir/x.md", "dir/deep/y.md"] {
            assert!(h.list(LIB, path).unwrap().is_empty(), "{path}");
        }
        assert_eq!(set_aside(&h, "a.md"), ["gone file"]);
        assert_eq!(set_aside(&h, "dir/x.md"), ["gone x"]);
        assert_eq!(set_aside(&h, "dir/deep/y.md"), ["gone y"]);
        assert_eq!(contents(&h, LIB, "dirt.md"), ["neighbour"]);
        // A new file of that name starts its own history, and pruning keeps the old one.
        keep(&h, "a.md", "new file", NOW + 2);
        h.prune(NOW + 3, NONE, None).unwrap();
        assert_eq!(contents(&h, LIB, "a.md"), ["new file"]);
        assert_eq!(set_aside(&h, "a.md"), ["gone file"]);
    }

    #[test]
    fn unchanged_content_seen_again_counts_as_taken_now() {
        let (_tmp, h) = store("refresh");
        let id = keep(&h, "a.md", "still current", NOW - 29 * DAY);
        let fresh = History::new(h.dir.clone());
        assert_eq!(fresh.snapshot(LIB, "a.md", b"still current", NOW, NONE).taken, Some(id));
        assert_eq!(h.list(LIB, "a.md").unwrap()[0].time, NOW);
        assert!(fresh.snapshot(LIB, "a.md", b"next", NOW + EVERY_SECS - 1, NONE).taken.is_none(), "five minutes used");
        h.prune(NOW + 2 * DAY, Limits { days: 30, max_bytes: 0 }, None).unwrap();
        assert_eq!(contents(&h, LIB, "a.md"), ["still current"]);
    }

    #[test]
    fn a_clock_that_went_back_never_ages_or_reorders_versions() {
        let (_tmp, h) = store("clock");
        keep(&h, "a.md", "first", NOW);
        let second = keep(&h, "a.md", "second", NOW - 100 * DAY);
        // The newest is the one made last, not the one with the latest time.
        assert_eq!(contents(&h, LIB, "a.md"), ["second", "first"]);
        let take = |text: &str, at: i64| History::new(h.dir.clone()).snapshot(LIB, "a.md", text.as_bytes(), at, NONE).taken;
        assert_eq!(take("second", NOW - 200 * DAY), Some(second));
        assert_eq!(h.list(LIB, "a.md").unwrap()[0].time, NOW - 100 * DAY, "not moved back");
        assert!(take("first", NOW).is_some_and(|id| id > second), "older content again is a new version");
        assert_eq!(contents(&h, LIB, "a.md"), ["first", "second", "first"]);
    }

    #[test]
    fn content_that_was_not_replaced_is_not_kept() {
        let read_before = fsutil::version(b"read");
        assert!(was_replaced(b"read", Some(&read_before)));
        assert!(was_replaced(b"anything", None));
        assert!(!was_replaced(b"changed since", Some(&read_before)));
    }

    #[test]
    fn a_damaged_index_never_fails_a_save_or_loses_content() {
        let (tmp, h) = store("garbage");
        keep(&h, "a.md", "kept", NOW);
        h.write_blob(&hash_of(b"orphan"), b"orphan").unwrap();
        for wal in ["index.db-wal", "index.db-shm"] {
            let _ = fs::remove_file(h.dir.join(wal));
        }
        fs::write(h.index_path(), [0x5a; 4096]).unwrap();

        assert!(h.snapshot_forced(LIB, "a.md", b"x", "test", NOW, NONE).is_err());
        let lib = tmp.0.join("lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("a.md"), "one").unwrap();
        let (loc, root) = (Loc::Local(lib.clone()), lib.to_string_lossy().into_owned());
        let (_, notice) = save_text(&h, &loc, &root, "a.md", "two", Some(&fsutil::version(b"one")), NOW, NONE).unwrap();
        assert!(notice.is_some());
        assert_eq!(fs::read_to_string(lib.join("a.md")).unwrap(), "two");

        let before = blobs(&h);
        assert!(h.prune(i64::MAX / 2, Limits { days: 1, max_bytes: 1 }, None).is_err());
        assert_eq!(blobs(&h), before);
    }

    #[test]
    fn a_reopened_store_has_the_versions() {
        let (_tmp, h) = store("reopen");
        keep(&h, "a.md", "kept", NOW);
        let again = History::new(h.dir.clone());
        assert_eq!(contents(&again, LIB, "./a.md"), ["kept"]);
        again.open().unwrap().execute_batch("PRAGMA user_version = 2").unwrap();
        assert!(again.list(LIB, "a.md").unwrap_err().contains("newer version"));
    }

    #[test]
    fn missing_and_damaged_content_is_an_error_until_kept_again() {
        let (_tmp, h) = store("damaged");
        let id = keep(&h, "a.md", "good", NOW);
        let blob = h.blob_path(&hash_of(b"good"));

        fs::write(&blob, "bad!").unwrap();
        assert!(h.read(id).unwrap_err().contains("damaged"));
        keep(&h, "a.md", "good", NOW + 1);
        assert_eq!(h.read(id).unwrap(), b"good");

        fs::remove_file(&blob).unwrap();
        assert!(h.read(id).is_err());
        // Ordinary too, even though no row is added for the same content.
        let fresh = History::new(h.dir.clone());
        let newest = h.list(LIB, "a.md").unwrap()[0].id;
        assert_eq!(fresh.snapshot(LIB, "a.md", b"good", NOW + 2, NONE).taken, Some(newest));
        assert_eq!(h.read(id).unwrap(), b"good");
        fs::write(&blob, "bad!").unwrap();
        History::new(h.dir.clone()).snapshot(LIB, "a.md", b"good", NOW + 3, NONE);
        assert_eq!(h.read(id).unwrap(), b"good");
    }

    #[test]
    fn a_broken_history_folder_never_fails_a_save() {
        let (tmp, h) = store("broken");
        fs::write(&h.dir, "a file where the folder should be").unwrap();
        assert!(h.snapshot_forced(LIB, "a.md", b"x", "test", NOW, NONE).is_err());

        let lib = tmp.0.join("lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("a.md"), "one").unwrap();
        let (loc, root) = (Loc::Local(lib.clone()), lib.to_string_lossy().into_owned());
        let save = |text: &str, old: &str| save_text(&h, &loc, &root, "a.md", text, Some(&fsutil::version(old.as_bytes())), NOW, NONE);
        let (version, notice) = save("two", "one").unwrap();
        assert_eq!(version, fsutil::version(b"two"));
        assert!(notice.unwrap().contains("saved"));
        assert!(save("three", "two").unwrap().1.is_none(), "told once");
        assert_eq!(fs::read_to_string(lib.join("a.md")).unwrap(), "three");
    }

    #[cfg(unix)]
    #[test]
    fn the_store_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, h) = store("private");
        keep(&h, "a.md", "secret", NOW);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let blob = h.blob_path(&hash_of(b"secret"));
        let conn = h.open().unwrap(); // keeps the WAL files there to look at
        conn.execute("UPDATE versions SET time = time", []).unwrap();
        for dir in [h.dir.as_path(), &h.dir.join("blobs"), blob.parent().unwrap()] {
            assert_eq!(mode(dir), 0o700, "{}", dir.display());
        }
        for file in [blob.clone(), h.index_path(), h.dir.join("index.db-wal"), h.dir.join("index.db-shm")] {
            assert_eq!(mode(&file), 0o600, "{}", file.display());
        }
    }

    #[test]
    fn library_keys() {
        let (tmp, _h) = store("keys");
        let dir = tmp.0.to_string_lossy().into_owned();
        assert_eq!(library_key(&dir).unwrap(), library_key(&format!("{dir}/")).unwrap());
        assert_eq!(library_key("ssh://me@host/~/notes/").unwrap(), "ssh://me@host/~/notes");
        assert!(rel_key("a/../b").is_err() && rel_key("").is_err());
    }
}
