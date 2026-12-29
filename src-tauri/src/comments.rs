//! Comments on Markdown notes. They are kept in the library's data and never in the note:
//! table `note_comments` of `index.db`, mirrored in `.notedeck/meta.json` (`meta_sync`).
//!
//! Two computers that share a folder can change the same comments. They are merged one by one
//! (`merge`): each part of a comment (its text, resolved or not, its anchor, the note it is on)
//! carries the time it was last changed, and the newer one wins. A deleted comment stays as a
//! mark without text, and nothing brings it back.

use std::path::Path;

use notedeck_types::comments::{CommentAnchor, CommentMove, NoteComment, MAX_BODY, MAX_CONTEXT, MAX_QUOTE};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

use crate::commands::{blocking, check_rel};
use crate::state::{AppState, Db};
use crate::{fsutil, library, meta_sync};

type R<T> = Result<T, String>;

/// Most comments, replies included, on one note.
const MAX_PER_NOTE: usize = 2000;
/// The `kv` row that says which `meta.json` the database has last seen.
const SEEN: &str = "meta_json_seen";

/// One comment as stored, in the database and in `meta.json`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Row {
    pub id: String,
    pub path: String,
    pub thread: String,
    pub body: String,
    pub created: i64,
    /// When the text was last changed.
    pub edited: i64,
    /// When the thread was resolved (0: open), and when that was last changed.
    pub resolved: i64,
    pub resolved_at: i64,
    /// The first comment of a thread has one, and when it was last changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<CommentAnchor>,
    pub anchored: i64,
    /// When the note was last renamed or moved.
    pub moved: i64,
    /// When it was deleted (0: not). The text and anchor are gone then.
    pub deleted: i64,
}

fn e(err: rusqlite::Error) -> String {
    err.to_string()
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// A time for a change made now: later than what was there, also when another computer's clock
/// runs ahead.
fn stamp(old: i64) -> i64 {
    now_ms().max(old + 1)
}

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS note_comments(
             id TEXT PRIMARY KEY,
             path TEXT NOT NULL,
             thread TEXT NOT NULL,
             body TEXT NOT NULL,
             created INTEGER NOT NULL,
             edited INTEGER NOT NULL,
             resolved INTEGER NOT NULL DEFAULT 0,
             resolved_at INTEGER NOT NULL DEFAULT 0,
             anchor TEXT,
             anchored INTEGER NOT NULL DEFAULT 0,
             moved INTEGER NOT NULL DEFAULT 0,
             deleted INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS note_comments_path ON note_comments(path);
         CREATE TABLE IF NOT EXISTS kv(key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
}

const COLUMNS: &str = "id, path, thread, body, created, edited, resolved, resolved_at, anchor, anchored, moved, deleted";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let anchor: Option<String> = r.get(8)?;
    Ok(Row {
        id: r.get(0)?,
        path: r.get(1)?,
        thread: r.get(2)?,
        body: r.get(3)?,
        created: r.get(4)?,
        edited: r.get(5)?,
        resolved: r.get(6)?,
        resolved_at: r.get(7)?,
        anchor: anchor.and_then(|a| serde_json::from_str(&a).ok()),
        anchored: r.get(9)?,
        moved: r.get(10)?,
        deleted: r.get(11)?,
    })
}

fn query(conn: &Connection, rest: &str, args: impl rusqlite::Params) -> R<Vec<Row>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM note_comments {rest}")).map_err(e)?;
    let rows = stmt.query_map(args, row).map_err(e)?;
    rows.collect::<rusqlite::Result<_>>().map_err(e)
}

/// Every comment and deletion mark of the library, in a fixed order.
pub fn all(conn: &Connection) -> R<Vec<Row>> {
    query(conn, "ORDER BY path, id", [])
}

/// Every comment and deletion mark of the note `path`.
pub fn of_path(conn: &Connection, path: &str) -> R<Vec<Row>> {
    query(conn, "WHERE path = ?1 ORDER BY created, id", [path])
}

fn get(conn: &Connection, id: &str) -> R<Option<Row>> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM note_comments WHERE id = ?1"), [id], row).optional().map_err(e)
}

fn store(conn: &Connection, r: &Row) -> R<()> {
    let anchor = r.anchor.as_ref().map(|a| serde_json::to_string(a).unwrap_or_default());
    conn.execute(
        &format!("INSERT OR REPLACE INTO note_comments({COLUMNS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)"),
        params![r.id, r.path, r.thread, r.body, r.created, r.edited, r.resolved, r.resolved_at, anchor, r.anchored, r.moved, r.deleted],
    )
    .map(|_| ())
    .map_err(e)
}

/// Two states of one comment made into one. The order of the two does not matter.
pub fn merge(a: &Row, b: &Row) -> Row {
    let text = |r: &Row| (r.edited, r.body.clone());
    let state = |r: &Row| (r.resolved_at, r.resolved);
    let place = |r: &Row| (r.anchored, serde_json::to_string(&r.anchor).unwrap_or_default());
    let file = |r: &Row| (r.moved, r.path.clone());
    let (t, s, p, f) = (
        if text(a) >= text(b) { a } else { b },
        if state(a) >= state(b) { a } else { b },
        if place(a) >= place(b) { a } else { b },
        if file(a) >= file(b) { a } else { b },
    );
    let mut out = Row {
        id: a.id.clone(),
        path: f.path.clone(),
        thread: if a.thread >= b.thread { a.thread.clone() } else { b.thread.clone() },
        body: t.body.clone(),
        created: match (a.created, b.created) {
            (0, x) | (x, 0) => x,
            (x, y) => x.min(y),
        },
        edited: t.edited,
        resolved: s.resolved,
        resolved_at: s.resolved_at,
        anchor: p.anchor.clone(),
        anchored: p.anchored,
        moved: f.moved,
        deleted: a.deleted.max(b.deleted),
    };
    if out.deleted > 0 {
        out.body.clear();
        out.anchor = None;
    }
    out
}

/// Whether a row read from a file or handed over by another library may be stored.
fn sound(r: &Row) -> bool {
    let id = |s: &str| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    id(&r.id)
        && id(&r.thread)
        && meta_sync::validate_rel(&r.path).is_ok_and(|p| p == r.path)
        && r.body.chars().count() <= MAX_BODY
        && r.anchor.as_ref().is_none_or(|a| check_anchor(a).is_ok())
}

/// Add `rows` to what is stored, merging those that are there already.
pub fn absorb_rows(conn: &Connection, rows: &[Row]) -> R<()> {
    for r in rows.iter().filter(|r| sound(r)) {
        let next = match get(conn, &r.id)? {
            Some(have) => merge(&have, r),
            None => merge(r, r),
        };
        store(conn, &next)?;
    }
    Ok(())
}

pub fn seen(conn: &Connection, json: &[u8]) -> R<()> {
    conn.execute("INSERT OR REPLACE INTO kv(key, value) VALUES (?1, ?2)", params![SEEN, fsutil::version(json)]).map(|_| ()).map_err(e)
}

/// Take in the comments of a `meta.json` that something else wrote (a `git pull`, a folder
/// that is synced). What this database wrote or has read before is left alone.
pub fn absorb(meta_root: &Path, conn: &Connection) -> R<()> {
    let Ok(bytes) = std::fs::read(meta_sync::meta_json_path(meta_root)) else { return Ok(()) };
    let last: Option<String> = conn.query_row("SELECT value FROM kv WHERE key = ?1", [SEEN], |r| r.get(0)).optional().map_err(e)?;
    if last.as_deref() == Some(fsutil::version(&bytes).as_str()) {
        return Ok(());
    }
    // A file that can't be read (a merge left in it) is tried again after its next change.
    if let Ok(meta) = serde_json::from_slice::<meta_sync::MetaJson>(&bytes) {
        absorb_rows(conn, &meta.comments)?;
        seen(conn, &bytes)?;
    }
    Ok(())
}

/// The comments shown for a note: not the deleted ones, nor replies of a deleted thread.
pub fn view(conn: &Connection, path: &str) -> R<Vec<NoteComment>> {
    let rows = of_path(conn, path)?;
    let roots: std::collections::HashSet<&str> = rows.iter().filter(|r| r.deleted == 0 && r.id == r.thread).map(|r| r.id.as_str()).collect();
    Ok(rows
        .iter()
        .filter(|r| r.deleted == 0 && roots.contains(r.thread.as_str()))
        .map(|r| NoteComment {
            id: r.id.clone(),
            thread: r.thread.clone(),
            body: r.body.clone(),
            created: r.created,
            edited: r.edited,
            resolved: r.resolved,
            anchor: r.anchor.clone(),
        })
        .collect())
}

fn check_body(body: &str) -> R<String> {
    let body = body.replace("\r\n", "\n").trim_matches(['\n', ' ', '\t']).to_string();
    if body.is_empty() {
        Err("Write something first".into())
    } else if body.chars().count() > MAX_BODY {
        Err(format!("A comment can be at most {MAX_BODY} characters long"))
    } else if body.contains('\0') {
        Err("That is not text".into())
    } else {
        Ok(body)
    }
}

fn check_anchor(a: &CommentAnchor) -> R<()> {
    let long = |s: &str, max: usize| s.chars().count() > max;
    let ok = matches!(a.kind.as_str(), "text" | "block" | "page")
        && !long(&a.quote, MAX_QUOTE)
        && ![&a.before, &a.after, &a.tail].into_iter().any(|s| long(s, MAX_CONTEXT))
        && (a.block.is_empty() || notedeck_types::page::is_block_id(&a.block))
        && (a.kind != "text" || !a.quote.is_empty());
    ok.then_some(()).ok_or_else(|| "That is not a place a comment can be put".into())
}

fn new_row(path: &str, thread: Option<&str>, body: String) -> Row {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let now = now_ms();
    Row { thread: thread.map_or_else(|| id.clone(), str::to_string), id, path: path.into(), body, created: now, edited: now, moved: now, ..Default::default() }
}

fn live(conn: &Connection, id: &str) -> R<Row> {
    get(conn, id)?.filter(|r| r.deleted == 0).ok_or_else(|| "That comment is not there any more".into())
}

fn room(conn: &Connection, path: &str) -> R<()> {
    if of_path(conn, path)?.iter().filter(|r| r.deleted == 0).count() >= MAX_PER_NOTE {
        return Err(format!("This note has {MAX_PER_NOTE} comments already"));
    }
    Ok(())
}

pub fn add(conn: &Connection, path: &str, anchor: CommentAnchor, body: &str) -> R<String> {
    check_anchor(&anchor)?;
    let body = check_body(body)?;
    room(conn, path)?;
    let mut r = new_row(path, None, body);
    r.anchored = r.created;
    r.anchor = Some(anchor);
    store(conn, &r)?;
    Ok(r.id)
}

pub fn reply(conn: &Connection, path: &str, thread: &str, body: &str) -> R<String> {
    let body = check_body(body)?;
    let root = live(conn, thread)?;
    if root.path != path || root.id != root.thread {
        return Err("That comment is not there any more".into());
    }
    room(conn, path)?;
    let r = new_row(path, Some(thread), body);
    store(conn, &r)?;
    Ok(r.id)
}

/// The change of one comment; returns the note it is on.
pub fn edit(conn: &Connection, id: &str, body: &str) -> R<String> {
    let body = check_body(body)?;
    let mut r = live(conn, id)?;
    if r.body != body {
        r.body = body;
        r.edited = stamp(r.edited);
        store(conn, &r)?;
    }
    Ok(r.path)
}

pub fn resolve(conn: &Connection, id: &str, on: bool) -> R<String> {
    let mut r = live(conn, id)?;
    if r.id != r.thread {
        return Err("Only a whole thread can be resolved".into());
    }
    if (r.resolved > 0) != on {
        r.resolved_at = stamp(r.resolved_at);
        r.resolved = if on { r.resolved_at } else { 0 };
        store(conn, &r)?;
    }
    Ok(r.path)
}

/// Delete a reply, or with the first comment the whole thread.
pub fn delete(conn: &Connection, id: &str) -> R<String> {
    let r = live(conn, id)?;
    let gone = if r.id == r.thread { query(conn, "WHERE thread = ?1", [id])? } else { vec![r.clone()] };
    for mut c in gone.into_iter().filter(|c| c.deleted == 0) {
        c.deleted = now_ms();
        c.body.clear();
        c.anchor = None;
        store(conn, &c)?;
    }
    Ok(r.path)
}

/// New anchors, after the note was saved with its text changed around them. True if any differ.
pub fn move_anchors(conn: &Connection, path: &str, moves: &[CommentMove]) -> R<bool> {
    let mut any = false;
    for m in moves.iter().take(MAX_PER_NOTE) {
        check_anchor(&m.anchor)?;
        let Some(mut r) = get(conn, &m.id)? else { continue };
        if r.deleted == 0 && r.path == path && r.id == r.thread && r.anchor.as_ref() != Some(&m.anchor) {
            r.anchor = Some(m.anchor.clone());
            r.anchored = stamp(r.anchored);
            store(conn, &r)?;
            any = true;
        }
    }
    Ok(any)
}

/// Threads of one library whose words hold all of `words`, for the app's search (never for
/// AI clients): the note and a snippet.
pub fn search(conn: &Connection, words: &[String], fits: &dyn Fn(&str, &str) -> bool, limit: usize) -> R<Vec<(String, String)>> {
    let mut out = Vec::new();
    for r in query(conn, "WHERE deleted = 0 ORDER BY edited DESC, id", [])? {
        if out.len() >= limit {
            break;
        }
        let quote = r.anchor.as_ref().map_or("", |a| a.quote.as_str());
        let text = if quote.is_empty() { r.body.clone() } else { format!("{quote} \u{2014} {}", r.body) };
        if !words.is_empty() && words.iter().all(|w| fits(&text, w)) {
            out.push((r.path, crate::db::highlight_terms(&text.replace('\n', " "), words)));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ commands

/// The library's data, ready for the comments of the note `path`.
fn open(state: &AppState, root: u32, path: &str) -> R<(std::path::PathBuf, Db)> {
    check_rel(state, root, path)?;
    if library::kind_of(Path::new(path)) != "markdown" {
        return Err("Only Markdown notes have comments".into());
    }
    Ok((state.meta_root(root)?, state.db(root)?))
}

/// Run a change on the note that `target` names, mirror it and tell every window.
async fn change(app: AppHandle, root: u32, target: Target, f: impl FnOnce(&Connection, &str) -> R<String> + Send + 'static) -> R<String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let db = state.db(root)?;
        let path = match target {
            Target::Path(path) => path,
            Target::Comment(id) => get(&db.lock().unwrap_or_else(|e| e.into_inner()), &id)?.ok_or("That comment is not there any more")?.path,
        };
        let (meta_root, db) = open(&state, root, &path)?;
        let done = {
            let conn = db.lock().unwrap_or_else(|e| e.into_inner());
            absorb(&meta_root, &conn)?;
            let done = f(&conn, &path)?;
            meta_sync::sync_meta_json(&meta_root, &conn)?;
            done
        };
        let _ = app.emit("comments-changed", json!({ "root": root, "path": path }));
        Ok(done)
    })
    .await
}

enum Target {
    Path(String),
    Comment(String),
}

#[tauri::command]
pub async fn comment_list(app: AppHandle, root: u32, path: String) -> R<Vec<NoteComment>> {
    blocking(move || {
        let (meta_root, db) = open(&app.state::<AppState>(), root, &path)?;
        let conn = db.lock().unwrap_or_else(|e| e.into_inner());
        absorb(&meta_root, &conn)?;
        view(&conn, &path)
    })
    .await
}

#[tauri::command]
pub async fn comment_add(app: AppHandle, root: u32, path: String, anchor: CommentAnchor, body: String) -> R<String> {
    change(app, root, Target::Path(path), move |conn, path| add(conn, path, anchor, &body)).await
}

#[tauri::command]
pub async fn comment_reply(app: AppHandle, root: u32, path: String, thread: String, body: String) -> R<String> {
    change(app, root, Target::Path(path), move |conn, path| reply(conn, path, &thread, &body)).await
}

#[tauri::command]
pub async fn comment_edit(app: AppHandle, root: u32, id: String, body: String) -> R<()> {
    change(app, root, Target::Comment(id.clone()), move |conn, _| edit(conn, &id, &body)).await.map(|_| ())
}

#[tauri::command]
pub async fn comment_resolve(app: AppHandle, root: u32, id: String, resolved: bool) -> R<()> {
    change(app, root, Target::Comment(id.clone()), move |conn, _| resolve(conn, &id, resolved)).await.map(|_| ())
}

#[tauri::command]
pub async fn comment_delete(app: AppHandle, root: u32, id: String) -> R<()> {
    change(app, root, Target::Comment(id.clone()), move |conn, _| delete(conn, &id)).await.map(|_| ())
}

#[tauri::command]
pub async fn comment_anchors(app: AppHandle, root: u32, path: String, moves: Vec<CommentMove>) -> R<()> {
    change(app, root, Target::Path(path), move |conn, path| move_anchors(conn, path, &moves).map(|_| String::new())).await.map(|_| ())
}

#[cfg(test)]
mod tests;
