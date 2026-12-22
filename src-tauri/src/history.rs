//! Version history: snapshots of files as they were before NoteDeck changed them. One store for
//! all libraries, in `<app data dir>/history/`, so nothing is added to the libraries themselves.
//!
//! `index.db` says which file had which content when; the content is in `blobs/<aa>/<sha256>`,
//! stored once however many versions have it. A version points to a file id, never to a path, so
//! a rename or move only changes the `files` row. A companion note is not a file, but its history
//! is kept the same way: under its file's path, in another `part`.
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

use notedeck_types::{Config, HistoryVersion, CONFLICT_PREFIX};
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
/// `files.part`: the file itself, or its companion note.
const FILE: &str = "";
const NOTE: &str = "note";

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

/// When a snapshot adds a version.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Not within five minutes of the last one, nor when the newest version has the content.
    Ordinary,
    /// Always.
    Forced,
    /// Unless the newest version has the content for the same reason: for a capture that is
    /// retried on a timer.
    Repeatable,
    /// Unless any version has the content for the same reason: for a second content of one file
    /// (what is staged), captured before the file itself by something retried on a timer.
    Staged,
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
    /// Version id -> how many running operations made it: not to be pruned.
    held: HashMap<i64, usize>,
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

fn live_file(conn: &Connection, library: &str, path: &str, part: &str) -> Result<Option<i64>, String> {
    conn.query_row(
        "SELECT id FROM files WHERE library = ?1 AND path = ?2 AND part = ?3 AND trashed IS NULL",
        params![library, path, part],
        |r| r.get(0),
    )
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
                             part TEXT NOT NULL DEFAULT '',
                             trashed INTEGER,
                             mtime INTEGER,
                             size INTEGER);
                         CREATE UNIQUE INDEX files_live ON files(library, path, part) WHERE trashed IS NULL;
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

    #[allow(clippy::too_many_arguments)]
    fn add(&self, library: &str, rel: &str, part: &str, bytes: &[u8], reason: &str, now: i64, kind: Kind) -> Result<Option<i64>, String> {
        let rel = rel_key(rel)?;
        let mut conn = self.open()?;
        if kind == Kind::Ordinary {
            if let Some(file) = live_file(&conn, library, &rel, part)? {
                let last = self.session().taken.get(&file).copied();
                if last.is_some_and(|t| (0..EVERY_SECS).contains(&(now - t))) {
                    return Ok(None);
                }
            }
        }
        let hash = hash_of(bytes);
        self.write_blob(&hash, bytes)?;
        let tx = immediate(&mut conn)?;
        let file = match live_file(&tx, library, &rel, part)? {
            Some(id) => id,
            None => {
                tx.execute("INSERT INTO files(library, path, part) VALUES (?1, ?2, ?3)", params![library, rel, part]).map_err(db_err)?;
                tx.last_insert_rowid()
            }
        };
        if !self.blob_path(&hash).is_file() {
            self.write_blob(&hash, bytes)?; // pruned since it was written above
        }
        // By id, not time: a version made while the clock was wrong must not mislead.
        let newest: Option<(i64, String, String)> = tx
            .query_row("SELECT id, hash, reason FROM versions WHERE file = ?1 ORDER BY id DESC LIMIT 1", [file], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()
            .map_err(db_err)?;
        let reusable = |r: &str| match kind {
            Kind::Ordinary => true,
            Kind::Repeatable | Kind::Staged => r == reason,
            Kind::Forced => false,
        };
        let same = match newest.filter(|(_, h, r)| *h == hash && reusable(r)) {
            Some((id, ..)) => Some(id),
            None if kind == Kind::Staged => tx
                .query_row(
                    "SELECT id FROM versions WHERE file = ?1 AND hash = ?2 AND reason = ?3 ORDER BY id DESC LIMIT 1",
                    params![file, hash, reason],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db_err)?,
            None => None,
        };
        if let Some(id) = same {
            // This content was current until now: its age counts from here.
            tx.execute("UPDATE versions SET time = MAX(time, ?2) WHERE id = ?1", params![id, now]).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            self.session().taken.insert(file, now);
            return Ok(Some(id));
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
        Some(format!("Your file was saved, but NoteDeck could not keep its previous version in the history.\n\n{what}: {err}"))
    }

    #[cfg(test)]
    pub fn snapshot(&self, library: &str, rel: &str, bytes: &[u8], now: i64, limits: Limits) -> Ordinary {
        self.snapshot_part(library, rel, FILE, bytes, now, limits)
    }

    /// Keep `bytes` as the earlier content of a file, unless this session did so in the last
    /// five minutes. If the newest version already holds them, no version is added. Never fails: the save it goes
    /// with must not depend on it.
    fn snapshot_part(&self, library: &str, rel: &str, part: &str, bytes: &[u8], now: i64, limits: Limits) -> Ordinary {
        if limits.too_big(bytes.len()) {
            eprintln!("history: {rel}: larger than the whole size limit, not kept");
            return Ordinary::default();
        }
        match self.add(library, rel, part, bytes, "save", now, Kind::Ordinary) {
            Ok(taken) => Ordinary { taken, notice: None },
            Err(e) => Ordinary { taken: None, notice: self.failed(rel, &e) },
        }
    }

    /// Keep `bytes` now, however recently the file was kept, as a new version. `Err` when that
    /// isn't possible, so that the caller can stop instead of destroying the only copy.
    #[cfg(test)]
    pub fn snapshot_forced(&self, library: &str, rel: &str, bytes: &[u8], reason: &str, now: i64, limits: Limits) -> Result<i64, String> {
        self.forced(library, rel, bytes, reason, now, limits, Kind::Forced)
    }

    #[allow(clippy::too_many_arguments)]
    fn forced(&self, library: &str, rel: &str, bytes: &[u8], reason: &str, now: i64, limits: Limits, kind: Kind) -> Result<i64, String> {
        if limits.too_big(bytes.len()) {
            return Err(format!("{rel} is larger than the whole history size limit"));
        }
        self.add(library, rel, FILE, bytes, reason, now, kind)?.ok_or_else(|| "No version was added".into())
    }

    /// The versions of a file, newest first (in the order they were made, whatever the clock said).
    pub fn list(&self, library: &str, rel: &str) -> Result<Vec<HistoryVersion>, String> {
        self.list_part(library, rel, FILE)
    }

    /// The versions of a file's companion note, newest first.
    #[allow(dead_code)] // B4: the history of companion notes.
    pub fn list_note(&self, library: &str, rel: &str) -> Result<Vec<HistoryVersion>, String> {
        self.list_part(library, rel, NOTE)
    }

    fn list_part(&self, library: &str, rel: &str, part: &str) -> Result<Vec<HistoryVersion>, String> {
        let rel = rel_key(rel)?;
        if !self.index_path().try_exists().map_err(|e| e.to_string())? {
            return Ok(Vec::new());
        }
        let conn = self.open()?;
        let mut stmt = conn
            .prepare(
                "SELECT v.id, v.time, v.size, v.reason FROM versions v JOIN files f ON f.id = v.file
                 WHERE f.library = ?1 AND f.path = ?2 AND f.part = ?3 AND f.trashed IS NULL
                 ORDER BY v.id DESC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![library, rel, part], |r| {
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

    /// Move the history of a file, or of everything in a folder, to its new path, companion notes
    /// included. Call it only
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
        self.prune_keeping(now, limits, keep.into_iter().collect())
    }

    /// `prune` that leaves `keep`, and what running operations made, whatever the limits say.
    fn prune_keeping(&self, now: i64, limits: Limits, mut keep: HashSet<i64>) -> Result<(), String> {
        if !self.index_path().try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        let mut conn = self.open()?;
        keep.extend(self.session().held.keys());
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
                if keep.contains(id) || !(expired || over) {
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

/// Why `Keeper::force` could not keep a file.
#[derive(Debug)]
pub enum Unkept {
    /// This file alone is over the size limit; others can still be kept.
    TooLarge(String),
    /// The store can't be used, so there is no point in trying the next file.
    Store(String),
}

impl Unkept {
    pub fn reason(self) -> String {
        match self {
            Unkept::TooLarge(e) | Unkept::Store(e) => e,
        }
    }
}

/// The files a rename or move left without their new links, in one message.
fn unlinked_message(skipped: &[(String, String)]) -> Option<String> {
    const NAMES: usize = 3;
    if skipped.is_empty() {
        return None;
    }
    let names: Vec<&str> = skipped.iter().take(NAMES).map(|(rel, _)| rel.as_str()).collect();
    let more = match skipped.len().saturating_sub(NAMES) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    let mut reasons: Vec<&str> = Vec::new();
    for (_, reason) in skipped {
        if reasons.len() < NAMES && !reasons.contains(&reason.as_str()) {
            reasons.push(reason);
        }
    }
    let files = if skipped.len() == 1 { "1 file was".to_string() } else { format!("{} files were", skipped.len()) };
    Some(format!(
        "Links in {files} not updated: {}{more}. The content was left as it was.\n\n{}",
        names.join(", "),
        reasons.join("\n")
    ))
}

/// What one operation has kept by force, shared by the clones of its `Keeper`. Together it has
/// to fit the size limit, and none of it is pruned until the operation is over; then the limits
/// are applied, once.
struct Batch {
    history: Arc<History>,
    limits: Limits,
    now: i64,
    made: Mutex<Made>,
}

#[derive(Default)]
struct Made {
    /// The content counted so far (identical content is stored once) and its size.
    hashes: HashSet<String>,
    bytes: u64,
    versions: HashSet<i64>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        let made = std::mem::take(&mut *self.made.lock().unwrap_or_else(|e| e.into_inner()));
        if made.versions.is_empty() {
            return;
        }
        let (history, limits, now) = (self.history.clone(), self.limits, self.now);
        let release = |history: &History, versions: &HashSet<i64>| {
            let mut session = history.session();
            for id in versions {
                if let Some(n) = session.held.get_mut(id) {
                    *n -= 1;
                    if *n == 0 {
                        session.held.remove(id);
                    }
                }
            }
        };
        if !history.prune_due(now) {
            return release(&history, &made.versions);
        }
        history.session().pruned = Some(now);
        std::thread::spawn(move || {
            release(&history, &made.versions);
            if let Err(e) = history.prune_keeping(now, limits, made.versions) {
                eprintln!("history: cannot apply the limits: {e}");
            }
        });
    }
}

/// The history as a writer of one library's files sees it: a command makes one and hands it to
/// whatever writes. Clones share the message for the user, which the command shows afterwards.
/// `rel` is always the library-relative path of the file that is written.
#[derive(Clone)]
pub struct Keeper {
    history: Arc<History>,
    library: Result<String, String>,
    limits: Limits,
    now: i64,
    notice: Arc<Mutex<Option<String>>>,
    /// (file, why) for each file whose links were not updated.
    unlinked: Arc<Mutex<Vec<(String, String)>>>,
    /// Other messages from the writer itself.
    warnings: Arc<Mutex<Vec<String>>>,
    batch: Arc<Batch>,
}

impl Keeper {
    /// `root` is the library's configured path, not an SSH library's local folder.
    pub fn new(history: &Arc<History>, root: &str, limits: Limits, now: i64) -> Keeper {
        Keeper {
            history: history.clone(),
            library: library_key(root),
            limits,
            now,
            notice: Arc::default(),
            unlinked: Arc::default(),
            warnings: Arc::default(),
            batch: Arc::new(Batch { history: history.clone(), limits, now, made: Mutex::default() }),
        }
    }

    /// Something to tell the user once the command is done: history failed, for the first time
    /// this session, links were not updated (every time), and whatever was passed to `warn`.
    pub fn take_notice(&self) -> Option<String> {
        let history = self.notice.lock().unwrap_or_else(|e| e.into_inner()).take();
        let links = unlinked_message(&std::mem::take(&mut *self.unlinked.lock().unwrap_or_else(|e| e.into_inner())));
        let warnings = std::mem::take(&mut *self.warnings.lock().unwrap_or_else(|e| e.into_inner()));
        let all: Vec<String> = history.into_iter().chain(links).chain(warnings).collect();
        (!all.is_empty()).then(|| all.join("\n\n"))
    }

    /// Something to tell the user once the command is done.
    pub fn warn(&self, message: String) {
        eprintln!("history: {message}");
        self.warnings.lock().unwrap_or_else(|e| e.into_inner()).push(message);
    }

    fn tell(&self, message: Option<String>) {
        if let Some(message) = message {
            *self.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
        }
    }

    /// After a save that went through with `expected`: keep what it replaced (an ordinary
    /// snapshot). Never fails.
    pub fn replaced(&self, rel: &str, old: &[u8], new: &[u8], expected: Option<&str>) {
        if old == new {
            return;
        }
        if !was_replaced(old, expected) {
            eprintln!("history: {rel}: changed while it was being saved, earlier version not kept");
            return;
        }
        self.ordinary(rel, FILE, old);
    }

    /// After a companion note was saved: keep the text it had.
    pub fn note_replaced(&self, rel: &str, old: &str, new: &str) {
        if !old.is_empty() && old != new {
            self.ordinary(rel, NOTE, old.as_bytes());
        }
    }

    fn ordinary(&self, rel: &str, part: &str, old: &[u8]) {
        let kept = match &self.library {
            Ok(library) => self.history.snapshot_part(library, rel, part, old, self.now, self.limits),
            Err(e) => Ordinary { taken: None, notice: self.history.failed(rel, e) },
        };
        self.prune_after(kept.taken);
        self.tell(kept.notice);
    }

    fn prune_after(&self, taken: Option<i64>) {
        if taken.is_some() && self.history.prune_due(self.now) {
            self.history.prune_in_background(self.now, self.limits, taken);
        }
    }

    /// Keep `bytes` now, before something that must not happen if this fails.
    pub fn force(&self, rel: &str, bytes: &[u8], reason: &str) -> Result<(), Unkept> {
        self.force_as(rel, bytes, reason, Kind::Forced)
    }

    /// `force` for something that is retried on a timer (auto-sync's pull): the same content
    /// for the same reason does not add a version each time.
    pub fn force_repeatable(&self, rel: &str, bytes: &[u8], reason: &str) -> Result<(), Unkept> {
        self.force_as(rel, bytes, reason, Kind::Repeatable)
    }

    /// `force` for content of a file other than what is in it (what is staged), before the file
    /// itself: retried captures do not add it again.
    pub fn force_staged(&self, rel: &str, bytes: &[u8], reason: &str) -> Result<(), Unkept> {
        self.force_as(rel, bytes, reason, Kind::Staged)
    }

    fn force_as(&self, rel: &str, bytes: &[u8], reason: &str, kind: Kind) -> Result<(), Unkept> {
        let library = self.library.as_ref().map_err(|e| Unkept::Store(e.clone()))?;
        let hash = hash_of(bytes);
        let mut made = self.batch.made.lock().unwrap_or_else(|e| e.into_inner());
        let total = made.bytes + if made.hashes.contains(&hash) { 0 } else { bytes.len() as u64 };
        if !self.limits.too_big(bytes.len()) && self.limits.max_bytes > 0 && total > self.limits.max_bytes {
            return Err(Unkept::TooLarge(format!(
                "{rel}: together with the other files of this operation it is larger than the history size limit"
            )));
        }
        let taken = self.history.forced(library, rel, bytes, reason, self.now, self.limits, kind).map_err(|e| {
            if self.limits.too_big(bytes.len()) {
                Unkept::TooLarge(e)
            } else {
                Unkept::Store(e)
            }
        })?;
        made.bytes = total;
        made.hashes.insert(hash);
        if made.versions.insert(taken) {
            *self.history.session().held.entry(taken).or_default() += 1;
        }
        Ok(())
    }

    /// A file that should have got new links was left as it is.
    pub fn links_not_updated(&self, rel: &str, reason: &str) {
        eprintln!("links: {rel}: not updated: {reason}");
        self.unlinked.lock().unwrap_or_else(|e| e.into_inner()).push((rel.to_string(), reason.to_string()));
    }

    /// Before the user's text replaces a version of the file they were asked about ("Keep
    /// mine"). `Err` means: don't save. `CONFLICT_PREFIX` if the disk has another version by now.
    pub fn keep_disk(&self, loc: &Loc, rel: &str, version: &str) -> Result<(), String> {
        let Some(current) = loc.read_opt(rel)? else { return Ok(()) };
        let now = fsutil::version(&current);
        if now != version {
            return Err(format!("{CONFLICT_PREFIX}{now}"));
        }
        self.force(rel, &current, "keep-mine")
            .map_err(|e| format!("NoteDeck could not keep the version on disk in the history. {}", e.reason()))
    }

    /// `Loc::save`, keeping what it replaces.
    pub fn save(&self, loc: &Loc, rel: &str, data: &[u8], expected: Option<&str>) -> Result<String, String> {
        // A refused save returns here: nothing is kept and the five minutes are not used up.
        let (version, old) = loc.save_replacing(rel, data, expected)?;
        if let Some(old) = old {
            self.replaced(rel, &old, data, expected);
        }
        Ok(version)
    }

    /// Save the text of an editor, keeping what it replaces.
    pub fn save_text(&self, loc: &Loc, rel: &str, text: &str, expected: Option<&str>) -> Result<String, String> {
        let (version, old) = loc.save_text_replacing(rel, text, expected)?;
        if let Some(old) = old {
            self.replaced(rel, &old, text.as_bytes(), expected);
        }
        Ok(version)
    }
}

/// After a save went through, the file had `expected` when it was replaced. If what was read
/// before is something else, the file changed in between and `old` is not what was replaced.
fn was_replaced(old: &[u8], expected: Option<&str>) -> bool {
    expected.is_none_or(|e| fsutil::version(old) == e)
}

/// For the tests of the writers: a keeper on a store of its own for the library `lib`, and what
/// that store holds for one of its files (or its companion note), newest first.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    pub struct Kept {
        pub history: Arc<History>,
        pub keeper: Keeper,
        dir: PathBuf,
        root: String,
        key: String,
    }

    impl Kept {
        pub fn new(lib: &Path) -> Kept {
            let dir = fsutil::tests::temp_dir("kept");
            let history = Arc::new(History::new(dir.join("history")));
            let root = lib.to_string_lossy().into_owned();
            let keeper = Keeper::new(&history, &root, Limits { days: 0, max_bytes: 0 }, 1_700_000_000);
            Kept { key: library_key(&root).unwrap(), history, keeper, dir, root }
        }

        /// A keeper on the same store that cannot keep anything longer than `max_bytes`.
        pub fn limited(&self, max_bytes: u64) -> Keeper {
            Keeper::new(&self.history, &self.root, Limits { days: 0, max_bytes }, 1_700_000_000)
        }

        /// From now on the store can't be used.
        pub fn broken(lib: &Path) -> Kept {
            let kept = Kept::new(lib);
            fs::write(&kept.history.dir, "a file where the folder should be").unwrap();
            kept
        }

        /// The keeper of another command in the same session.
        pub fn next_command(&self) -> Keeper {
            Keeper::new(&self.history, &self.root, Limits { days: 0, max_bytes: 0 }, 1_700_000_000)
        }

        /// Make the store fail for `bytes` alone: a file where their blob's folder should be.
        pub fn refuse(&self, bytes: &[u8]) {
            let folder = self.history.blob_path(&hash_of(bytes));
            let folder = folder.parent().unwrap();
            fs::create_dir_all(folder.parent().unwrap()).unwrap();
            fs::write(folder, "in the way").unwrap();
        }

        fn read(&self, versions: Vec<HistoryVersion>) -> Vec<Vec<u8>> {
            versions.iter().map(|v| self.history.read(v.id).unwrap()).collect()
        }

        /// Every path the store has a version of.
        pub fn files(&self) -> Vec<String> {
            let conn = self.history.open().unwrap();
            let mut stmt = conn.prepare("SELECT path FROM files ORDER BY path").unwrap();
            let rows = stmt.query_map([], |r| r.get(0)).unwrap();
            rows.map(Result::unwrap).collect()
        }

        pub fn of(&self, rel: &str) -> Vec<Vec<u8>> {
            self.read(self.history.list(&self.key, rel).unwrap())
        }

        pub fn note_of(&self, rel: &str) -> Vec<Vec<u8>> {
            self.read(self.history.list_note(&self.key, rel).unwrap())
        }

        pub fn reasons(&self, rel: &str) -> Vec<String> {
            self.history.list(&self.key, rel).unwrap().into_iter().map(|v| v.reason).collect()
        }
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;

    const NOW: i64 = 1_700_000_000;
    const DAY: i64 = 86_400;
    const NONE: Limits = Limits { days: 0, max_bytes: 0 };
    const LIB: &str = "/notes";

    /// An editor's save as `write_text` does it: the new version and the message for the user.
    #[allow(clippy::too_many_arguments)]
    fn save_text(
        history: &Arc<History>,
        loc: &Loc,
        root: &str,
        rel: &str,
        text: &str,
        expected: Option<&str>,
        now: i64,
        limits: Limits,
    ) -> Result<(String, Option<String>), String> {
        let keeper = Keeper::new(history, root, limits, now);
        let version = keeper.save_text(loc, rel, text, expected)?;
        Ok((version, keeper.take_notice()))
    }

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

    /// A library with `a.md` holding "disk", and a keeper for it.
    fn library(tag: &str) -> (Tmp, Arc<History>, Loc, Keeper, String) {
        let (tmp, h) = store(tag);
        let lib = tmp.0.join("lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("a.md"), "disk").unwrap();
        let root = lib.to_string_lossy().into_owned();
        let keeper = Keeper::new(&h, &root, NONE, NOW);
        let key = library_key(&root).unwrap();
        (tmp, h, Loc::Local(lib), keeper, key)
    }

    #[test]
    fn saving_bytes_keeps_the_old_ones_and_a_refused_save_keeps_nothing() {
        let (_tmp, h, loc, keeper, key) = library("keeper-save");
        let stale = fsutil::version(b"stale");
        assert!(keeper.save(&loc, "a.md", b"mine", Some(&stale)).unwrap_err().starts_with(CONFLICT_PREFIX));
        keeper.save(&loc, "new.md", b"new", Some("")).unwrap();
        keeper.save(&loc, "a.md", b"disk", Some(&fsutil::version(b"disk"))).unwrap(); // unchanged
        assert!(h.list(&key, "a.md").unwrap().is_empty() && h.list(&key, "new.md").unwrap().is_empty());
        keeper.save(&loc, "a.md", &[0, 159, 146, 150], Some(&fsutil::version(b"disk"))).unwrap();
        assert_eq!(contents(&h, &key, "a.md"), ["disk"]);
        assert!(keeper.take_notice().is_none());
    }

    #[test]
    fn keep_mine_takes_a_forced_snapshot_of_the_version_asked_about() {
        let (_tmp, h, loc, keeper, key) = library("keep-disk");
        keeper.replaced("a.md", b"earlier", b"disk", None); // uses up the five minutes
        let err = keeper.keep_disk(&loc, "a.md", &fsutil::version(b"other")).unwrap_err();
        assert_eq!(err, format!("{CONFLICT_PREFIX}{}", fsutil::version(b"disk")));
        assert_eq!(contents(&h, &key, "a.md"), ["earlier"], "a changed version keeps nothing");
        keeper.keep_disk(&loc, "a.md", &fsutil::version(b"disk")).unwrap();
        assert_eq!(contents(&h, &key, "a.md"), ["disk", "earlier"]);
        assert_eq!(h.list(&key, "a.md").unwrap()[0].reason, "keep-mine");
        keeper.keep_disk(&loc, "gone.md", &fsutil::version(b"disk")).unwrap();
        assert!(h.list(&key, "gone.md").unwrap().is_empty());
    }

    #[test]
    fn keep_mine_fails_when_the_history_is_broken() {
        let (_tmp, h, loc, keeper, _key) = library("keep-disk-broken");
        fs::write(&h.dir, "a file where the folder should be").unwrap();
        let err = keeper.keep_disk(&loc, "a.md", &fsutil::version(b"disk")).unwrap_err();
        assert!(err.contains("could not keep") && !err.starts_with(CONFLICT_PREFIX), "{err}");
        keeper.keep_disk(&loc, "gone.md", "x").unwrap();
    }

    #[test]
    fn a_companion_note_has_its_own_history_and_moves_with_its_file() {
        let (_tmp, h, _loc, keeper, key) = library("note-part");
        keeper.note_replaced("a.md", "", "first note");
        keeper.note_replaced("a.md", "same", "same");
        assert!(h.list_note(&key, "a.md").unwrap().is_empty());
        keeper.replaced("a.md", b"file text", b"disk", None);
        keeper.note_replaced("a.md", "note text", ""); // not held back by the file's snapshot
        let notes = |rel: &str| -> Vec<String> {
            h.list_note(&key, rel).unwrap().iter().map(|v| String::from_utf8(h.read(v.id).unwrap()).unwrap()).collect()
        };
        assert_eq!(contents(&h, &key, "a.md"), ["file text"]);
        assert_eq!(notes("a.md"), ["note text"]);
        h.rename(&key, "a.md", "b.md", NOW + 1).unwrap();
        assert_eq!(contents(&h, &key, "b.md"), ["file text"]);
        assert_eq!(notes("b.md"), ["note text"]);
        assert!(h.list(&key, "a.md").unwrap().is_empty() && notes("a.md").is_empty());
    }
}
