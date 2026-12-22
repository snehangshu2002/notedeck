//! The tables of the Tasks sync in `sync.db` (schema version 2). Every row has the `sub` of the
//! account it belongs to.

use rusqlite::{params, OptionalExtension, Row};

use super::store::{err, Store};
use super::tasks_api::{GList, GTask};
use crate::history::library_key;
use crate::keep::{self, Stamped};
use crate::state::{safe_join, AppState};

pub(super) const SCHEMA: &str = "
    -- The account's Google task lists: which are shown, and which gets sent tasks.
    CREATE TABLE lists (
        sub TEXT NOT NULL, id TEXT NOT NULL, title TEXT NOT NULL, shown INTEGER NOT NULL DEFAULT 1,
        target INTEGER NOT NULL DEFAULT 0, full_at INTEGER NOT NULL DEFAULT 0,
        cursor TEXT NOT NULL DEFAULT '', PRIMARY KEY (sub, id));
    -- A copy of the Google tasks. Of the notes field only NoteDeck's marker line is kept.
    CREATE TABLE remote (
        sub TEXT NOT NULL, id TEXT NOT NULL, list_id TEXT NOT NULL, title TEXT NOT NULL,
        done INTEGER NOT NULL, due TEXT NOT NULL, marker TEXT NOT NULL, deleted INTEGER NOT NULL,
        updated TEXT NOT NULL, position TEXT NOT NULL, PRIMARY KEY (sub, id));
    -- A task line and its Google task, with the values both agreed on last (NULL: never).
    CREATE TABLE links (
        n INTEGER PRIMARY KEY AUTOINCREMENT, sub TEXT NOT NULL, library TEXT NOT NULL,
        path TEXT NOT NULL, block TEXT NOT NULL, ours INTEGER NOT NULL, task_id TEXT NOT NULL,
        list_id TEXT NOT NULL DEFAULT '',
        state TEXT NOT NULL, title TEXT, done INTEGER, due TEXT, tried INTEGER NOT NULL,
        mark INTEGER NOT NULL, created INTEGER NOT NULL, problem TEXT NOT NULL DEFAULT '');
    CREATE UNIQUE INDEX links_line ON links (sub, library, path, block);
    CREATE UNIQUE INDEX links_task ON links (sub, task_id) WHERE task_id <> '';
    -- Google tasks the user unlinked: they are not paired again.
    CREATE TABLE ignored (sub TEXT NOT NULL, task_id TEXT NOT NULL, PRIMARY KEY (sub, task_id));
    -- Changes to tasks that are only in Google, waiting to be sent.
    CREATE TABLE queue (
        n INTEGER PRIMARY KEY AUTOINCREMENT, sub TEXT NOT NULL, task_id TEXT NOT NULL,
        kind TEXT NOT NULL, value TEXT NOT NULL, base TEXT NOT NULL, list_id TEXT NOT NULL,
        UNIQUE (sub, task_id, kind));
    -- What the user has to decide. `answer` holds the decision until it is carried out.
    CREATE TABLE questions (
        n INTEGER PRIMARY KEY AUTOINCREMENT, sub TEXT NOT NULL, kind TEXT NOT NULL,
        link INTEGER NOT NULL, task_id TEXT NOT NULL, field TEXT NOT NULL, note TEXT NOT NULL,
        google TEXT NOT NULL, detail TEXT NOT NULL, blocked TEXT NOT NULL, answer TEXT NOT NULL DEFAULT '',
        UNIQUE (sub, link, task_id, kind, field));
";

/// What a note line and a Google task have in common, in the one form they are compared in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Values {
    /// Single spaces, no line breaks.
    pub title: String,
    pub done: bool,
    /// `YYYY-MM-DD`, or "" for none.
    pub due: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Agreed {
    pub title: Option<String>,
    pub done: Option<bool>,
    pub due: Option<String>,
}

impl From<&Values> for Agreed {
    fn from(v: &Values) -> Self {
        Agreed { title: Some(v.title.clone()), done: Some(v.done), due: Some(v.due.clone()) }
    }
}

/// The line's Google task is still to be made.
pub const PENDING: &str = "pending";
/// A Google task's line is still to be written into a note.
pub const APPEND: &str = "append";
pub const ACTIVE: &str = "active";
/// The same ID is on two lines: nothing is synced until the user says which.
pub const PAUSED: &str = "paused";

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub n: i64,
    /// `history::library_key` of the library.
    pub library: String,
    pub path: String,
    pub block: String,
    /// NoteDeck added the block ID, so it may remove it.
    pub ours: bool,
    /// "" until the Google task is known.
    pub task_id: String,
    /// The Google list it is in, or was last seen in.
    pub list_id: String,
    pub state: String,
    pub agreed: Agreed,
    /// An insert may have reached Google already: look for the marker first.
    pub tried: bool,
    /// The marker is still to be put into the Google task's notes.
    pub mark: bool,
    pub created: i64,
    pub problem: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    pub id: String,
    pub list_id: String,
    pub title: String,
    pub done: bool,
    pub due: String,
    /// The block ID in the notes' marker line, or "".
    pub marker: String,
    pub deleted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ListRow {
    pub id: String,
    pub title: String,
    pub shown: bool,
    pub target: bool,
    pub full_at: u64,
    pub cursor: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Queued {
    pub n: i64,
    pub task_id: String,
    /// `done`, `due` or `delete`.
    pub kind: String,
    pub value: String,
    /// What Google had when the user made the change.
    pub base: String,
    /// The list the task was in when the change was made.
    pub list_id: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Asked {
    pub n: i64,
    /// `conflict`, `gone`, `duplicate`, `lost` or `changed` (a task to be deleted).
    pub kind: String,
    /// The link's number, or 0 for a task that is only in Google.
    pub link: i64,
    pub task_id: String,
    pub field: String,
    pub note: String,
    pub google: String,
    pub detail: String,
    /// Which side of a conflict can't be written: "", `note`, `google` or `both`.
    pub blocked: String,
    pub answer: String,
}

impl Asked {
    /// What was asked, as one value: an answer only counts for the question it was given to.
    pub fn revision(&self) -> String {
        let shown = [&self.kind, &self.link.to_string(), &self.task_id, &self.field, &self.note, &self.google, &self.detail, &self.blocked];
        crate::fsutil::version(serde_json::json!(shown).to_string().as_bytes())
    }
}

/// The marker line in a Google task's notes: `NoteDeck ^id`.
pub fn marker_of(notes: &str) -> &str {
    notes
        .lines()
        .filter_map(|l| l.trim().strip_prefix("NoteDeck ^"))
        .find(|id| !id.is_empty() && id.len() <= 64 && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
        .unwrap_or("")
}

/// A title as it is compared and written: single spaces.
pub fn canonical(title: &str) -> String {
    // Control characters and the ones that reorder text would hide what a title says.
    let hidden = |c: char| c.is_control() && !c.is_whitespace() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let seen: String = title.chars().filter(|c| !hidden(*c)).collect();
    seen.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The date part of Google's `due`, taken as it is: no time zone conversion.
pub fn due_date(due: &str) -> String {
    due.get(..10).filter(|d| notedeck_types::day_number(d).is_some()).unwrap_or("").to_string()
}

impl From<(&str, &GTask)> for Remote {
    fn from((list, t): (&str, &GTask)) -> Self {
        Remote {
            id: t.id.clone(),
            list_id: list.to_string(),
            title: canonical(&t.title),
            done: t.status == "completed",
            due: due_date(&t.due),
            marker: marker_of(&t.notes).to_string(),
            deleted: t.deleted,
        }
    }
}

impl Remote {
    pub fn values(&self) -> Values {
        Values { title: self.title.clone(), done: self.done, due: self.due.clone() }
    }
}

const LINK: &str = "SELECT n, library, path, block, ours, task_id, state, title, done, due, tried, mark, created, problem, list_id FROM links";
const REMOTE: &str = "SELECT id, list_id, title, done, due, marker, deleted FROM remote";

fn link(r: &Row) -> rusqlite::Result<Link> {
    Ok(Link {
        n: r.get(0)?,
        library: r.get(1)?,
        path: r.get(2)?,
        block: r.get(3)?,
        ours: r.get(4)?,
        task_id: r.get(5)?,
        state: r.get(6)?,
        // Stored before titles were cleaned: brought to today's form, not asked about.
        agreed: Agreed { title: r.get::<_, Option<String>>(7)?.map(|t| canonical(&t)), done: r.get(8)?, due: r.get(9)? },
        tried: r.get(10)?,
        mark: r.get(11)?,
        created: r.get(12)?,
        problem: r.get(13)?,
        list_id: r.get(14)?,
    })
}

fn remote(r: &Row) -> rusqlite::Result<Remote> {
    Ok(Remote { id: r.get(0)?, list_id: r.get(1)?, title: r.get(2)?, done: r.get(3)?, due: r.get(4)?, marker: r.get(5)?, deleted: r.get(6)? })
}

impl Store {
    fn rows<T>(&self, sql: &str, args: impl rusqlite::Params, f: impl FnMut(&Row) -> rusqlite::Result<T>) -> Result<Vec<T>, String> {
        let mut stmt = self.conn.prepare(sql).map_err(err)?;
        let rows = stmt.query_map(args, f).map_err(err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(err)
    }

    fn run(&self, sql: &str, args: impl rusqlite::Params) -> Result<(), String> {
        self.conn.execute(sql, args).map(|_| ()).map_err(err)
    }

    // -------------------------------------------------------------- lists

    pub fn lists(&self, sub: &str) -> Result<Vec<ListRow>, String> {
        self.rows("SELECT id, title, shown, target, full_at, cursor FROM lists WHERE sub = ?1 ORDER BY rowid", [sub], |r| {
            Ok(ListRow {
                id: r.get(0)?,
                title: r.get(1)?,
                shown: r.get(2)?,
                target: r.get(3)?,
                full_at: r.get::<_, i64>(4)? as u64,
                cursor: r.get(5)?,
            })
        })
    }

    /// Take over the account's lists. Lists that are gone are forgotten with their tasks.
    pub fn set_lists(&mut self, sub: &str, lists: &[GList]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        let have: Vec<String> = {
            let mut stmt = tx.prepare("SELECT id FROM lists WHERE sub = ?1").map_err(err)?;
            let rows = stmt.query_map([sub], |r| r.get(0)).map_err(err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(err)?
        };
        for id in have.iter().filter(|id| !lists.iter().any(|l| l.id == **id)) {
            tx.execute("DELETE FROM lists WHERE sub = ?1 AND id = ?2", params![sub, id]).map_err(err)?;
            tx.execute("DELETE FROM remote WHERE sub = ?1 AND list_id = ?2", params![sub, id]).map_err(err)?;
        }
        for l in lists {
            tx.execute(
                "INSERT INTO lists (sub, id, title) VALUES (?1, ?2, ?3) ON CONFLICT (sub, id) DO UPDATE SET title = ?3",
                params![sub, l.id, l.title],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    pub fn choose_lists(&mut self, sub: &str, target: Option<&str>, shown: &[String]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        tx.execute("UPDATE lists SET shown = 0, target = 0 WHERE sub = ?1", [sub]).map_err(err)?;
        for id in shown {
            tx.execute("UPDATE lists SET shown = 1 WHERE sub = ?1 AND id = ?2", params![sub, id]).map_err(err)?;
        }
        if let Some(id) = target {
            if tx.execute("UPDATE lists SET target = 1 WHERE sub = ?1 AND id = ?2", params![sub, id]).map_err(err)? == 0 {
                return Err("That Google list does not exist".into());
            }
        }
        tx.commit().map_err(err)
    }

    /// Store a list's tasks, all pages of them. `full`: they are the whole list, so copies of
    /// others are dropped (which says nothing about whether those were deleted).
    pub fn store_tasks(&mut self, sub: &str, list: &str, tasks: &[GTask], full: bool, now: u64) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        if full {
            tx.execute("DELETE FROM remote WHERE sub = ?1 AND list_id = ?2", params![sub, list]).map_err(err)?;
        }
        let mut latest: String =
            tx.query_row("SELECT cursor FROM lists WHERE sub = ?1 AND id = ?2", params![sub, list], |r| r.get(0)).optional().map_err(err)?.unwrap_or_default();
        for t in tasks {
            let row = Remote::from((list, t));
            // A task moved to another list is deleted in the old one and there in the new one.
            let elsewhere = row.deleted
                && tx
                    .query_row("SELECT 1 FROM remote WHERE sub = ?1 AND id = ?2 AND deleted = 0 AND list_id <> ?3", params![sub, t.id, list], |_| Ok(()))
                    .optional()
                    .map_err(err)?
                    .is_some();
            if !elsewhere {
                put(&tx, sub, &row, t)?;
            }
            if t.updated > latest {
                latest = t.updated.clone();
            }
        }
        tx.execute("UPDATE lists SET cursor = ?3 WHERE sub = ?1 AND id = ?2", params![sub, list, latest]).map_err(err)?;
        if full {
            tx.execute("UPDATE lists SET full_at = ?3 WHERE sub = ?1 AND id = ?2", params![sub, list, now as i64]).map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    // -------------------------------------------------------------- Google tasks

    pub fn put_remote(&self, sub: &str, list: &str, t: &GTask) -> Result<(), String> {
        put(&self.conn, sub, &Remote::from((list, t)), t)
    }

    pub fn remote_deleted(&self, sub: &str, id: &str) -> Result<(), String> {
        self.run("UPDATE remote SET deleted = 1 WHERE sub = ?1 AND id = ?2", [sub, id])
    }

    pub fn remote(&self, sub: &str, id: &str) -> Result<Option<Remote>, String> {
        self.conn.query_row(&format!("{REMOTE} WHERE sub = ?1 AND id = ?2"), [sub, id], remote).optional().map_err(err)
    }

    /// Every task that is not deleted, in the order of the lists and of each list.
    pub fn remotes(&self, sub: &str) -> Result<Vec<Remote>, String> {
        self.rows(&format!("{REMOTE} WHERE sub = ?1 AND deleted = 0 ORDER BY list_id, position, id"), [sub], remote)
    }

    // -------------------------------------------------------------- links

    pub fn links(&self, sub: &str) -> Result<Vec<Link>, String> {
        self.rows(&format!("{LINK} WHERE sub = ?1 ORDER BY n"), [sub], link)
    }

    pub fn link(&self, sub: &str, n: i64) -> Result<Option<Link>, String> {
        self.conn.query_row(&format!("{LINK} WHERE sub = ?1 AND n = ?2"), params![sub, n], link).optional().map_err(err)
    }

    /// Every block ID any account has linked, for collision checks.
    pub fn block_used(&self, block: &str) -> Result<bool, String> {
        Ok(self.conn.query_row("SELECT 1 FROM links WHERE block = ?1", [block], |_| Ok(())).optional().map_err(err)?.is_some())
    }

    /// Returns the new link's number.
    pub fn add_link(&self, sub: &str, l: &Link) -> Result<i64, String> {
        self.run(
            "INSERT INTO links (sub, library, path, block, ours, task_id, state, title, done, due, tried, mark, created, list_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![sub, l.library, l.path, l.block, l.ours, l.task_id, l.state, l.agreed.title, l.agreed.done, l.agreed.due, l.tried, l.mark, l.created, l.list_id],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Everything but where the line is (`relocate`), which a rename may change meanwhile.
    pub fn save_link(&self, sub: &str, l: &Link) -> Result<(), String> {
        self.run(
            "UPDATE links SET task_id = ?3, state = ?4, title = ?5, done = ?6, due = ?7, tried = ?8, mark = ?9,
             problem = ?10, created = ?11, list_id = ?12, block = ?13, ours = ?14 WHERE sub = ?1 AND n = ?2",
            params![sub, l.n, l.task_id, l.state, l.agreed.title, l.agreed.done, l.agreed.due, l.tried, l.mark, l.problem, l.created, l.list_id, l.block, l.ours],
        )
    }

    /// Move one link's line, unless it was moved since it was read.
    pub fn relocate(&self, sub: &str, n: i64, from: (&str, &str), to: (&str, &str)) -> Result<(), String> {
        self.run(
            "UPDATE links SET library = ?5, path = ?6 WHERE sub = ?1 AND n = ?2 AND library = ?3 AND path = ?4",
            params![sub, n, from.0, from.1, to.0, to.1],
        )
    }

    /// A file or folder was moved: every account's links in it go along.
    pub fn moved(&self, from: (&str, &str), to: (&str, &str)) -> Result<(), String> {
        let prefix = format!("{}/", from.1);
        self.run(
            "UPDATE OR IGNORE links SET library = ?3, path = ?4 || substr(path, ?5) WHERE library = ?1 AND (path = ?2 OR substr(path, 1, ?6) = ?7)",
            params![from.0, from.1, to.0, to.1, from.1.chars().count() as i64 + 1, prefix.chars().count() as i64, prefix],
        )
    }

    /// (link number, block ID) of every account's links in one note.
    pub fn links_in(&self, library: &str, path: &str) -> Result<Vec<(String, i64, String)>, String> {
        self.rows("SELECT sub, n, block FROM links WHERE library = ?1 AND path = ?2", [library, path], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    }

    /// The link and what was asked about it.
    pub fn remove_link(&self, sub: &str, n: i64) -> Result<(), String> {
        self.run("DELETE FROM questions WHERE sub = ?1 AND link = ?2", params![sub, n])?;
        self.run("DELETE FROM kv WHERE sub = ?1 AND key = 'seen:' || ?2", params![sub, n])?;
        self.run("DELETE FROM links WHERE sub = ?1 AND n = ?2", params![sub, n])
    }

    pub fn ignore(&self, sub: &str, task_id: &str) -> Result<(), String> {
        self.run("INSERT OR IGNORE INTO ignored VALUES (?1, ?2)", [sub, task_id])
    }

    pub fn ignored(&self, sub: &str, task_id: &str) -> Result<bool, String> {
        let found = self.conn.query_row("SELECT 1 FROM ignored WHERE sub = ?1 AND task_id = ?2", [sub, task_id], |_| Ok(()));
        Ok(found.optional().map_err(err)?.is_some())
    }

    // -------------------------------------------------------------- queued edits

    pub fn queue(&self, sub: &str) -> Result<Vec<Queued>, String> {
        self.rows("SELECT n, task_id, kind, value, base, list_id FROM queue WHERE sub = ?1 ORDER BY n", [sub], |r| {
            Ok(Queued { n: r.get(0)?, task_id: r.get(1)?, kind: r.get(2)?, value: r.get(3)?, base: r.get(4)?, list_id: r.get(5)? })
        })
    }

    /// A newer change of the same thing replaces the waiting one and keeps its base; a newer
    /// deletion is about what the user sees now. A deletion replaces every other change.
    pub fn enqueue(&self, sub: &str, task_id: &str, list_id: &str, kind: &str, value: &str, base: &str) -> Result<(), String> {
        if kind == "delete" {
            self.drop_task_work(sub, task_id)?;
        }
        self.run(
            "INSERT INTO queue (sub, task_id, kind, value, base, list_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (sub, task_id, kind) DO UPDATE SET value = ?4",
            [sub, task_id, kind, value, base, list_id],
        )
    }

    /// What Google has of a task after our own change `value` of `kind` (`done` or `due`)
    /// arrived: that is what later changes of it start from, not a change by somebody else.
    pub fn rebase(&self, sub: &str, task_id: &str, kind: &str, value: &str) -> Result<(), String> {
        for q in self.queue(sub)?.into_iter().filter(|q| q.task_id == task_id) {
            let base = if q.kind == kind {
                value.to_string()
            } else if q.kind == "delete" {
                // The whole task as `summary` puts it: done, due, title.
                let mut parts: Vec<&str> = q.base.splitn(3, '\n').collect();
                let at = usize::from(kind == "due");
                if parts.len() != 3 {
                    continue;
                }
                parts[at] = value;
                parts.join("\n")
            } else {
                continue;
            };
            self.run("UPDATE queue SET base = ?3 WHERE sub = ?1 AND n = ?2", params![sub, q.n, base])?;
        }
        Ok(())
    }

    /// The keys of one account that begin with `prefix`, with their values.
    pub fn values_from(&self, sub: &str, prefix: &str) -> Result<Vec<(String, String)>, String> {
        self.rows(
            "SELECT key, value FROM kv WHERE sub = ?1 AND substr(key, 1, ?3) = ?2 ORDER BY key",
            params![sub, prefix, prefix.chars().count() as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    /// Only the change that was carried out: a newer one of the same thing stays.
    pub fn unqueue(&self, sub: &str, n: i64, value: &str) -> Result<(), String> {
        self.run("DELETE FROM queue WHERE sub = ?1 AND n = ?2 AND value = ?3", params![sub, n, value])
    }

    /// Every waiting change and question of one Google task that has no link.
    pub fn drop_task_work(&self, sub: &str, task_id: &str) -> Result<(), String> {
        self.run("DELETE FROM queue WHERE sub = ?1 AND task_id = ?2", [sub, task_id])?;
        self.run("DELETE FROM questions WHERE sub = ?1 AND link = 0 AND task_id = ?2", [sub, task_id])
    }

    // -------------------------------------------------------------- questions

    pub fn questions(&self, sub: &str) -> Result<Vec<Asked>, String> {
        self.rows("SELECT n, kind, link, task_id, field, note, google, detail, answer, blocked FROM questions WHERE sub = ?1 ORDER BY n", [sub], |r| {
            Ok(Asked {
                n: r.get(0)?,
                kind: r.get(1)?,
                link: r.get(2)?,
                task_id: r.get(3)?,
                field: r.get(4)?,
                note: r.get(5)?,
                google: r.get(6)?,
                detail: r.get(7)?,
                answer: r.get(8)?,
                blocked: r.get(9)?,
            })
        })
    }

    /// Ask, or bring a question up to date. An answer only stays while what it was given to
    /// is unchanged. `q.n` and `q.answer` are ignored.
    pub fn ask(&self, sub: &str, q: &Asked) -> Result<(), String> {
        self.run(
            "INSERT INTO questions (sub, kind, link, task_id, field, note, google, detail, blocked) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (sub, link, task_id, kind, field) DO UPDATE SET
                 answer = CASE WHEN note = ?6 AND google = ?7 AND detail = ?8 AND blocked = ?9 THEN answer ELSE '' END,
                 note = ?6, google = ?7, detail = ?8, blocked = ?9",
            params![sub, q.kind, q.link, q.task_id, q.field, q.note, q.google, q.detail, q.blocked],
        )
    }

    pub fn set_answer(&self, sub: &str, n: i64, answer: &str) -> Result<(), String> {
        self.run("UPDATE questions SET answer = ?3 WHERE sub = ?1 AND n = ?2", params![sub, n, answer])
    }

    pub fn unask(&self, sub: &str, n: i64) -> Result<(), String> {
        self.run("DELETE FROM questions WHERE sub = ?1 AND n = ?2", params![sub, n])
    }
}

fn put(conn: &rusqlite::Connection, sub: &str, row: &Remote, t: &GTask) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO remote (sub, id, list_id, title, done, due, marker, deleted, updated, position)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![sub, row.id, row.list_id, row.title, row.done, row.due, row.marker, row.deleted, t.updated, t.position],
    )
    .map(|_| ())
    .map_err(err)
}

fn stored(state: &AppState) -> Option<Store> {
    Store::existing(state.google_data.get()?).unwrap_or_else(|e| {
        eprintln!("google: {e}");
        None
    })
}

/// The app renamed or moved a file or folder, from the library at `from.0` to the one at `to.0`.
pub fn follow_moved(state: &AppState, from: (&str, &str), to: (&str, &str)) {
    let Some(store) = stored(state) else { return };
    let (Ok(a), Ok(b)) = (library_key(from.0), library_key(to.0)) else { return };
    if let Err(e) = store.moved((&a, from.1), (&b, to.1)) {
        eprintln!("google: {e}");
    }
}

/// Links follow files another program renamed or moved, as `keep` recognises them. Its guess
/// (time and size) only counts when the new file really has the ID.
pub fn follow_outside(state: &AppState, root: u32, gone: &[Stamped], fresh: &[Stamped]) {
    if gone.is_empty() || fresh.is_empty() {
        return;
    }
    let Some(store) = stored(state) else { return };
    let Ok(dir) = state.root_path(root) else { return };
    let Ok(key) = library_key(&dir.to_string_lossy()) else { return };
    for (old, new) in keep::find_moves(gone, fresh) {
        if dir.join(&old).exists() {
            continue;
        }
        let Ok(links) = store.links_in(&key, &old) else { continue };
        let Ok(file) = safe_join(&dir, &new) else { continue };
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        for (sub, n, block) in links {
            if super::tasks_sync::mentions(&text, &block) {
                if let Err(e) = store.relocate(&sub, n, (&key, &old), (&key, &new)) {
                    eprintln!("google: {e}");
                }
            }
        }
    }
}
