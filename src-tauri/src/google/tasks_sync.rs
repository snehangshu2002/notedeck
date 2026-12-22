//! One round of the Tasks sync. The decisions are pure functions (`decide`, `note_values`); the
//! rest carries them out so that stopping anywhere loses nothing and doubles nothing:
//! - a task sent to Google is recorded, then marked in the note, then inserted; after an insert
//!   with no answer its marker is looked for before another one is made;
//! - a value is only agreed on once the side it was written to has it;
//! - every note write goes through `tasks::edit`, and nothing is written for an account that was
//!   disconnected meanwhile.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use notedeck_types::{Task, TaskChange, TaskRef};
use serde_json::json;

use super::http::{ApiError, Request};
use super::store::Store;
use super::sync_store::{canonical, Agreed, Asked, Link, Remote, Values, ACTIVE, APPEND, PAUSED, PENDING};
use super::tasks_api::{Api, GTask, MAX_NOTES, MAX_TITLE};
use super::{Error, Google};
use crate::history::{library_key, Keeper};
use crate::state::{safe_join, AppState, Db};
use crate::{db, fsutil, markdown, tasks};

/// How far before the newest change seen the next round asks again.
const OVERLAP: i64 = 5 * 60;
const FULL_EVERY: u64 = 24 * 60 * 60;
/// How long a half-made link may wait for its note write before it is taken as never made.
pub const GRACE: u64 = 60;
/// Said in the status of a link whose line is nowhere.
const LOST: &str = "The linked line is not found";
const ACTIVE_TITLE: &str = "Google's title contains HTML or an image, which a note would run or load. Use Google only if you trust it.";
const UNREADABLE: &str = "A note can't be read: ";
const MISSING: &str = "The linked line is not found, and a library is not available";
const UNAVAILABLE: &str = "The library of the linked note is not available";
/// So many server errors in a row are not about one task.
const MAX_FAILS: u32 = 3;
/// How long the status says that a change was refused and given up.
const REFUSAL_SHOWN: u64 = 24 * 60 * 60;
/// Longer notes have no tasks (as in `tasks`).
const MAX_BYTES: usize = 10 * 1024 * 1024;

// ------------------------------------------------------------------ decisions

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// Both sides have the same: that is what is agreed on now.
    Agree,
    ToGoogle,
    ToNote,
    /// Both changed, or they differ and nothing was ever agreed: the user decides.
    Conflict,
}

pub fn decide<T: PartialEq>(agreed: Option<&T>, note: &T, google: &T) -> Move {
    if note == google {
        Move::Agree
    } else if agreed == Some(note) {
        Move::ToNote
    } else if agreed == Some(google) {
        Move::ToGoogle
    } else {
        Move::Conflict
    }
}

pub fn note_values(t: &Task) -> Values {
    Values { title: canonical(tasks::text_of(t)), done: t.checked, due: t.due.clone().unwrap_or_default() }
}

/// What was agreed on says nothing about a line that may not be the one it was agreed with:
/// where they differ, it is asked.
pub(super) fn distrust(agreed: &mut Agreed, note: &Values) {
    if agreed.title.as_ref() != Some(&note.title) {
        agreed.title = None;
    }
    if agreed.done != Some(note.done) {
        agreed.done = None;
    }
    if agreed.due.as_ref() != Some(&note.due) {
        agreed.due = None;
    }
}

/// The shape of the IDs NoteDeck makes. Only those are looked for outside their own note.
pub fn ours_shaped(block: &str) -> bool {
    block.strip_prefix("gt-").is_some_and(|r| r.len() == 6 && r.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

/// Why a note's title can't be sent to Google.
pub fn google_title_problem(title: &str) -> Option<&'static str> {
    if title.is_empty() {
        Some("The task has no text")
    } else if title.chars().count() > MAX_TITLE {
        Some("The title is longer than the 1024 characters Google allows")
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Title,
    Due,
    Done,
}

impl Field {
    pub const ALL: [Field; 3] = [Field::Title, Field::Due, Field::Done];

    pub fn name(self) -> &'static str {
        match self {
            Field::Title => "title",
            Field::Due => "due",
            Field::Done => "done",
        }
    }

    pub fn of(self, v: &Values) -> String {
        match self {
            Field::Title => v.title.clone(),
            Field::Due => v.due.clone(),
            Field::Done => v.done.to_string(),
        }
    }

    fn decide(self, agreed: &Agreed, note: &Values, google: &Values) -> Move {
        match self {
            Field::Title => decide(agreed.title.as_ref(), &note.title, &google.title),
            Field::Due => decide(agreed.due.as_ref(), &note.due, &google.due),
            Field::Done => decide(agreed.done.as_ref(), &note.done, &google.done),
        }
    }

    fn agree(self, agreed: &mut Agreed, v: &Values) {
        match self {
            Field::Title => agreed.title = Some(v.title.clone()),
            Field::Due => agreed.due = Some(v.due.clone()),
            Field::Done => agreed.done = Some(v.done),
        }
    }

    fn change(self, v: &Values) -> TaskChange {
        match self {
            Field::Title => TaskChange::Title(v.title.clone()),
            Field::Due => TaskChange::Due(Some(v.due.clone()).filter(|d| !d.is_empty())),
            Field::Done => TaskChange::Checked(v.done),
        }
    }
}

/// The body of a PATCH that sets `fields` to `v`. A date and a completion time are only
/// cleared by saying `null`.
pub fn patch_body(fields: &[Field], v: &Values) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    for f in fields {
        match f {
            Field::Title => {
                body.insert("title".into(), json!(v.title));
            }
            Field::Due => {
                body.insert("due".into(), due_json(&v.due));
            }
            Field::Done if v.done => {
                body.insert("status".into(), json!("completed"));
            }
            Field::Done => {
                body.insert("status".into(), json!("needsAction"));
                body.insert("completed".into(), serde_json::Value::Null);
            }
        }
    }
    body.into()
}

fn due_json(due: &str) -> serde_json::Value {
    if due.is_empty() {
        serde_json::Value::Null
    } else {
        json!(format!("{due}T00:00:00.000Z"))
    }
}

pub fn marker_line(block: &str) -> String {
    format!("NoteDeck ^{block}")
}

/// The time to ask for changes from, or `None` for everything.
fn since(cursor: &str) -> Option<String> {
    let t = chrono::DateTime::parse_from_rfc3339(cursor).ok()?;
    Some((t - chrono::Duration::seconds(OVERLAP)).to_utc().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// Errors that end a round: nothing else would get through either, and everything waits.
/// A 403 about the account or its quota does; one about a single task must not hold up the rest.
pub fn stops_round(e: &Error) -> bool {
    const ACCOUNT: [&str; 6] =
        ["quotaExceeded", "dailyLimitExceeded", "dailyLimitExceededUnreg", "usageLimits", "accessNotConfigured", "insufficientPermissions"];
    match e {
        Error::Api(ApiError::Rejected { status, reason }) => *status == 403 && ACCOUNT.contains(&reason.as_str()),
        Error::Api(ApiError::NotFound | ApiError::Conflict | ApiError::Gone | ApiError::PreconditionFailed) => false,
        _ => true,
    }
}

/// A refused request is not sent again until what it says, or where it goes, changes.
fn refusal(to: &str, body: &serde_json::Value) -> String {
    fsutil::version(format!("{to}\n{body}").as_bytes())
}

/// What a Google task says, to tell whether it changed.
pub fn summary(r: &Remote) -> String {
    format!("{}\n{}\n{}", r.done, r.due, r.title)
}

// ------------------------------------------------------------------ the libraries

pub struct Lib {
    pub root: u32,
    /// `history::library_key`.
    pub key: String,
    /// The folder; empty for an SSH library, whose notes are never read or written here.
    pub dir: PathBuf,
    /// The folder as `unsaved::on_disk` spells it.
    real: PathBuf,
    pub remote: bool,
    pub db: Db,
    /// Its full index has finished in this run.
    pub indexed: bool,
}

/// What the running app gives the sync (tests give their own).
pub struct Env<'a> {
    pub google: &'a Google,
    pub state: &'a AppState,
    pub indexed: &'a dyn Fn(u32) -> bool,
    /// The file has unsaved text in a window.
    pub busy: &'a dyn Fn(&Path) -> bool,
    /// After a note was written, to show what the version history has to say.
    pub told: &'a dyn Fn(&Keeper),
    /// Tests: called at named points; `true` stops there, as if the app had been killed.
    #[cfg(test)]
    pub hook: &'a dyn Fn(&'static str) -> bool,
}

/// The libraries that are there, and whether that is every local one NoteDeck has. While one
/// is missing or can't be opened, a line may be in it.
pub fn libs(env: &Env) -> (Vec<Lib>, bool) {
    let mut complete = true;
    let libs = env
        .state
        .roots()
        .into_iter()
        .filter_map(|root| {
            let local = !env.state.is_remote(root.id);
            let found = (|| {
            let key = library_key(&root.path).ok()?;
            let remote = env.state.is_remote(root.id);
            let dir = if remote { PathBuf::new() } else { PathBuf::from(&root.path) };
            if !remote && !dir.is_dir() {
                return None;
            }
            let db = env.state.db(root.id).ok()?;
            let real = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            Some(Lib { root: root.id, key, dir, real, remote, db, indexed: (env.indexed)(root.id) })
            })();
            complete &= found.is_some() || !local;
            found
        })
        .collect();
    (libs, complete)
}

impl Lib {
    /// The same spelling as the windows' unsaved files: the folder resolved, the path as it is.
    pub fn unsaved_key(&self, path: &str) -> PathBuf {
        self.real.join(path)
    }
}

pub struct Note {
    pub text: String,
    pub version: String,
    pub tasks: Vec<(Task, u32)>,
}

pub enum Read {
    Absent,
    Unreadable,
    Note(Note),
}

pub fn read(lib: &Lib, path: &str) -> Read {
    let Ok(file) = safe_join(&lib.dir, path) else { return Read::Unreadable };
    match std::fs::read(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Read::Absent,
        Err(_) => Read::Unreadable,
        Ok(bytes) if bytes.len() > MAX_BYTES => Read::Unreadable,
        Ok(bytes) => {
            let version = fsutil::version(&bytes);
            match String::from_utf8(bytes) {
                Ok(text) => Read::Note(Note { tasks: tasks::parse(path, &text), text, version }),
                Err(_) => Read::Unreadable,
            }
        }
    }
}

/// A task line with the ID that was looked for.
#[derive(Clone)]
pub struct Found {
    pub lib: usize,
    pub path: String,
    pub task: Task,
    pub twins: u32,
    pub version: String,
}

pub enum Located {
    One(Found),
    Many(Vec<Found>),
    /// Its note was read and it is nowhere.
    Gone,
    /// Something is not there to be looked at yet: nothing is concluded. With the path of a note
    /// that is there and can't be read, when that is why.
    Wait(Option<String>),
    /// Everything was looked at and there is no such line, nor anything to say what became of it.
    Lost,
}

/// Whether `text` has `^block` anywhere, task line or not.
pub fn mentions(text: &str, block: &str) -> bool {
    let id = format!("^{block}");
    // `#^id` is a link to the line, not the line.
    text.match_indices(&id)
        .any(|(i, _)| !text[..i].ends_with('#') && !text[i + id.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-'))
}

/// The notes of a library whose index mentions an ID.
pub fn indexed_with(lib: &Lib, block: &str) -> Vec<String> {
    let conn = lib.db.lock().unwrap_or_else(|e| e.into_inner());
    let phrase = format!("\"{block}\"");
    let mut out = Vec::new();
    for (sql, arg) in [
        ("SELECT DISTINCT path FROM tasks WHERE instr(raw, '^' || ?1) > 0", block),
        ("SELECT f.path FROM fts JOIN files f ON f.id = fts.rowid WHERE fts MATCH ?1", phrase.as_str()),
    ] {
        let Ok(mut stmt) = conn.prepare(sql) else { continue };
        let Ok(rows) = stmt.query_map([arg], |r| r.get::<_, String>(0)) else { continue };
        out.extend(rows.flatten().filter(|p| db::is_markdown(p)));
    }
    out.sort();
    out.dedup();
    out
}

/// Whether the index holds a task line with `block` for a note.
fn indexed_task(lib: &Lib, path: &str, block: &str) -> bool {
    let conn = lib.db.lock().unwrap_or_else(|e| e.into_inner());
    let lines = conn.prepare("SELECT raw FROM tasks WHERE path = ?1").and_then(|mut stmt| {
        stmt.query_map([path], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()
    });
    // An index that can't be asked rules nothing out.
    lines.map_or(true, |lines| lines.iter().any(|raw| tasks::block_of(raw) == Some(block)))
}

/// Find the task line with `block`. `home` is where it was: a library's key and a path. An ID
/// NoteDeck made (`global`) is looked for in every library. `complete`: see `libs`.
pub fn locate(libs: &[Lib], complete: bool, home: Option<(&str, &str)>, block: &str, global: bool) -> Located {
    let indexed = libs.iter().all(|l| l.remote || l.indexed);
    let mut removed = false;
    let home = match home {
        Some((key, path)) => match libs.iter().position(|l| l.key == key) {
            Some(i) if !libs[i].remote => Some((i, path)),
            Some(_) => return Located::Lost,
            // Its library may be the missing one: a copy elsewhere must not be taken for it.
            None if !complete => return Located::Wait(None),
            None if !ours_shaped(block) => return Located::Lost,
            None if !indexed => return Located::Wait(None),
            // NoteDeck does not have that library any more (its folder may have been moved).
            None => {
                removed = true;
                None
            }
        },
        None => None,
    };
    let mut candidates: Vec<(usize, String)> = home.map(|(i, p)| (i, p.to_string())).into_iter().collect();
    let mut over_ssh = false;
    if global || removed {
        for (i, lib) in libs.iter().enumerate() {
            let paths = indexed_with(lib, block);
            if lib.remote {
                over_ssh |= !paths.is_empty();
            } else {
                candidates.extend(paths.into_iter().map(|p| (i, p)));
            }
        }
    }
    // One file can be in two libraries, one inside the other.
    let mut seen = Vec::new();
    let mut found = Vec::new();
    let mut home_read = false;
    let mut mentioned = false;
    let mut skipped = None;
    for (n, (i, path)) in candidates.into_iter().enumerate() {
        let file = libs[i].dir.join(&path);
        let file = file.canonicalize().unwrap_or(file);
        if seen.contains(&file) {
            continue;
        }
        seen.push(file);
        match read(&libs[i], &path) {
            Read::Note(note) => {
                home_read |= n == 0 && home.is_some();
                mentioned |= mentions(&note.text, block);
                for (task, twins) in note.tasks {
                    if tasks::block_of(&task.raw) == Some(block) {
                        found.push(Found { lib: i, path: path.clone(), task, twins, version: note.version.clone() });
                    }
                }
            }
            // The line may be in there: the home note's, and a second one if the index saw a
            // task line with the ID in it. Where it was only mentioned, there is no line.
            Read::Unreadable => {
                if n == 0 && home.is_some() || indexed_task(&libs[i], &path, block) {
                    return Located::Wait(Some(path));
                }
                skipped = Some(path);
            }
            Read::Absent => {}
        }
    }
    match found.len() {
        0 if skipped.is_some() => Located::Wait(skipped),
        0 if removed => Located::Lost,
        0 if !complete || !indexed => Located::Wait(None),
        0 if home_read && !mentioned && !over_ssh => Located::Gone,
        0 => Located::Lost,
        1 => Located::One(found.remove(0)),
        _ => Located::Many(found),
    }
}

// ------------------------------------------------------------------ the round

pub enum Written {
    Ok,
    /// Unsaved text in a window, or the note moved on: try again later.
    Later,
    /// It can't be done to this line.
    Refused(String),
}

/// One account's work on the libraries: a round, or what a command does.
pub struct Round<'a> {
    pub env: &'a Env<'a>,
    pub sub: String,
    epoch: u64,
    generation: String,
    /// The sign-in is usable; otherwise only what needs no Google is done.
    pub online: bool,
    pub libs: Vec<Lib>,
    /// Every local library is in `libs`.
    pub complete: bool,
    /// Deleted tasks that a later read of every list still did not have.
    confirmed: RefCell<HashSet<String>>,
    /// Server errors since the last request that got through.
    fails: Cell<u32>,
}

enum Look {
    There(Remote),
    Deleted,
    Unknown,
}

impl<'a> Round<'a> {
    /// `None` unless an account is signed in that may use Tasks. Reads local files only.
    pub fn new(env: &'a Env<'a>) -> Result<Option<Self>, Error> {
        let epoch = env.google.epoch();
        let Some(account) = env.google.account()? else { return Ok(None) };
        if !super::oauth::granted(&account.scope).tasks {
            return Ok(None);
        }
        let generation = env.google.generation(&account.sub)?;
        let (libs, complete) = libs(env);
        let confirmed = RefCell::default();
        let fails = Cell::new(0);
        Ok(Some(Round { env, sub: account.sub, epoch, generation, online: !account.reconnect, libs, complete, confirmed, fails }))
    }

    /// Use the stored data, only while the account is still the one this began with. Holds off
    /// a disconnect, so nothing is written after one.
    pub fn local<T>(&self, work: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, Error> {
        self.env.google.gated(&self.sub, self.epoch, &self.generation, work)
    }

    fn send(&self, request: Request) -> Result<super::http::Response, Error> {
        if request.method != super::http::Method::GET {
            // Fails after a disconnect or another sign-in, here or in another NoteDeck.
            self.local(|_| Ok(()))?;
        }
        // Asked again after every pause.
        let reply = self.env.google.authorized_while(&self.sub, request, &|| self.local(|_| Ok(())).is_ok());
        match &reply {
            Ok(_) => self.fails.set(0),
            Err(Error::Api(ApiError::Server { .. } | ApiError::BadReply(_))) => self.fails.set(self.fails.get() + 1),
            Err(_) => {}
        }
        reply
    }

    /// Whether an error from one task's work also ends the work on the others: what is about
    /// the account or the connection does, and so do server errors one after another.
    fn ends(&self, e: &Error) -> bool {
        match e {
            Error::Api(ApiError::Server { .. } | ApiError::BadReply(_)) => self.fails.get() >= MAX_FAILS,
            other => stops_round(other),
        }
    }

    pub fn api<T>(&self, call: impl FnOnce(&Api) -> Result<T, Error>) -> Result<T, Error> {
        self.api_retrying(3, call)
    }

    pub fn api_retrying<T>(&self, retries: u32, call: impl FnOnce(&Api) -> Result<T, Error>) -> Result<T, Error> {
        let send = |r: Request| self.send(r);
        call(&Api { base: self.env.google.endpoints().tasks.clone(), send: &send, retries, limits: super::tasks_api::LIMITS })
    }

    pub fn now(&self) -> u64 {
        self.env.google.now()
    }

    pub(super) fn step(&self, _name: &'static str) -> Result<(), Error> {
        #[cfg(test)]
        if (self.env.hook)(_name) {
            return Err(Error::Other(format!("killed at {_name}")));
        }
        Ok(())
    }

    pub fn run(&self) -> Result<(), Error> {
        self.fetch()?;
        self.step("after-fetch")?;
        // What the user already asked for goes first, so that pairing sees its result.
        let changed = self.queued()?;
        self.pair(&changed)?;
        for n in self.local(|s| Ok(s.links(&self.sub)?.iter().map(|l| l.n).collect::<Vec<_>>()))? {
            match self.link(n) {
                Ok(()) => {}
                // One link that can't be handled does not hold up the others.
                Err(Error::Other(e)) if e.starts_with("Google data:") => self.problem(n, &e)?,
                Err(e) if !self.ends(&e) => self.problem(n, &e.to_string())?,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn problem(&self, n: i64, why: &str) -> Result<(), Error> {
        self.local(|s| match s.link(&self.sub, n)? {
            Some(mut l) => {
                l.problem = why.to_string();
                s.save_link(&self.sub, &l)
            }
            None => Ok(()),
        })
    }

    /// Bring the copy of the account's lists and tasks up to date.
    pub fn fetch(&self) -> Result<(), Error> {
        let lost = self.local(|s| Ok(s.links(&self.sub)?.iter().any(|l| l.state == PENDING && l.tried)))?;
        // Before an insert is repeated, its marker is looked for in everything.
        self.fetch_lists(lost)
    }

    fn fetch_lists(&self, everything: bool) -> Result<(), Error> {
        let lists = self.api(|a| a.lists())?;
        self.local(|s| s.set_lists(&self.sub, &lists))?;
        for list in self.local(|s| s.lists(&self.sub))? {
            let full = everything || list.full_at < self.env.google.born() || self.now().saturating_sub(list.full_at) >= FULL_EVERY;
            let min = if full { None } else { since(&list.cursor) };
            let got = self.api(|a| a.tasks(&list.id, min.as_deref()))?;
            let now = self.now();
            self.local(|s| s.store_tasks(&self.sub, &list.id, &got, min.is_none(), now))?;
        }
        Ok(())
    }

    /// Ask for one task by itself: its own list first, then the others.
    fn find(&self, id: &str, list: &str) -> Result<Look, Error> {
        let mut lists = self.local(|s| s.lists(&self.sub))?;
        lists.sort_by_key(|x| x.id != list);
        // A list may answer with something else than "not found" for a task that is not in it:
        // the others are still asked, but nothing is then taken as deleted.
        let mut odd = None;
        for x in &lists {
            match self.api(|a| a.get(&x.id, id)) {
                Ok(t) => {
                    self.local(|s| s.put_remote(&self.sub, &x.id, &t))?;
                    return Ok(match self.local(|s| s.remote(&self.sub, id))? {
                        Some(r) if !r.deleted => Look::There(r),
                        _ => Look::Deleted,
                    });
                }
                Err(Error::Api(ApiError::NotFound)) => {}
                Err(e) if self.ends(&e) => return Err(e),
                Err(e) => odd = Some(e),
            }
        }
        if let Some(e) = odd {
            return Err(e);
        }
        Ok(if lists.is_empty() { Look::Unknown } else { Look::Deleted })
    }

    /// A task moved between lists while they were being read looks deleted. Before that is
    /// believed, every list is read again, once the deletion has been seen.
    fn still_there(&self, id: &str, list: &str) -> Result<Look, Error> {
        if let Some(r) = self.local(|s| s.remote(&self.sub, id))?.filter(|r| !r.deleted) {
            return Ok(Look::There(r));
        }
        if self.was_deleted(id)? {
            return Ok(Look::Deleted);
        }
        if !self.confirmed.borrow().contains(id) {
            let mut seen: Vec<String> = self.local(|s| {
                let mut stmt = s.conn.prepare("SELECT id FROM remote WHERE sub = ?1 AND deleted = 1").map_err(super::store::err)?;
                let rows = stmt.query_map([&self.sub], |r| r.get(0)).map_err(super::store::err)?;
                rows.collect::<rusqlite::Result<_>>().map_err(super::store::err)
            })?;
            seen.push(id.to_string());
            self.fetch_lists(true)?;
            self.confirmed.borrow_mut().extend(seen);
        }
        let look = match self.local(|s| s.remote(&self.sub, id))? {
            Some(r) if !r.deleted => Look::There(r),
            Some(_) => Look::Deleted,
            None => self.find(id, list)?,
        };
        if let Look::Deleted = look {
            self.local(|s| s.set_value(&self.sub, &format!("deleted:{id}"), Some("1")))?;
        }
        Ok(look)
    }

    /// Confirmed before: Google does not bring a deleted task back.
    fn was_deleted(&self, id: &str) -> Result<bool, Error> {
        self.local(|s| Ok(s.value(&self.sub, &format!("deleted:{id}"))?.is_some()))
    }

    /// Link Google tasks that carry the marker of a line here: a second computer, or a new
    /// sign-in.
    /// `changed`: what Google had before the waiting changes this round carried out.
    fn pair(&self, changed: &HashMap<String, Agreed>) -> Result<(), Error> {
        let waiting = self.local(|s| {
            let links = s.links(&self.sub)?;
            let mut out = Vec::new();
            for r in s.remotes(&self.sub)? {
                // Not while a change of it waits, which has to reach Google first.
                let busy = s.queue(&self.sub)?.iter().any(|q| q.task_id == r.id) || s.questions(&self.sub)?.iter().any(|q| q.link == 0 && q.task_id == r.id);
                if !busy && ours_shaped(&r.marker) && !links.iter().any(|l| l.task_id == r.id || l.block == r.marker) && !s.ignored(&self.sub, &r.id)? {
                    out.push(r);
                }
            }
            Ok(out)
        })?;
        let mut taken: Vec<String> = Vec::new();
        for r in waiting {
            if taken.contains(&r.marker) {
                continue;
            }
            let found = match locate(&self.libs, self.complete, None, &r.marker, true) {
                Located::One(f) => vec![f],
                Located::Many(f) => f,
                Located::Gone | Located::Wait(_) | Located::Lost => continue,
            };
            let link = Link {
                n: 0,
                library: self.libs[found[0].lib].key.clone(),
                path: found[0].path.clone(),
                block: r.marker.clone(),
                ours: true,
                task_id: r.id.clone(),
                list_id: r.list_id.clone(),
                state: if found.len() == 1 { ACTIVE } else { PAUSED }.into(),
                // A change made in NoteDeck just now reaches the line, if that still says
                // what Google said before.
                agreed: changed.get(&r.id).cloned().unwrap_or_default(),
                tried: false,
                mark: false,
                created: self.now() as i64,
                problem: String::new(),
            };
            match self.local(|s| s.add_link(&self.sub, &link)) {
                // Another NoteDeck linked it just now.
                Ok(_) | Err(Error::Other(_)) => taken.push(r.marker),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub fn locate(&self, l: &Link) -> Located {
        locate(&self.libs, self.complete, Some((&l.library, &l.path)), &l.block, l.ours && ours_shaped(&l.block))
    }

    fn save(&self, l: &Link) -> Result<(), Error> {
        self.local(|s| s.save_link(&self.sub, l))
    }

    fn remove(&self, l: &Link) -> Result<(), Error> {
        self.local(|s| s.remove_link(&self.sub, l.n))
    }

    fn link(&self, n: i64) -> Result<(), Error> {
        let Some(mut l) = self.local(|s| s.link(&self.sub, n))? else { return Ok(()) };
        match l.state.as_str() {
            PENDING => self.pending(&mut l),
            APPEND => self.appending(&mut l),
            _ => self.linked(&mut l),
        }
    }

    /// The line was found somewhere else than recorded.
    pub(super) fn move_to(&self, l: &mut Link, f: &Found) -> Result<(), Error> {
        let library = self.libs[f.lib].key.clone();
        if l.library != library || l.path != f.path {
            self.local(|s| s.relocate(&self.sub, l.n, (&l.library, &l.path), (&library, &f.path)))?;
            l.library = library;
            l.path = f.path.clone();
        }
        Ok(())
    }

    /// The line was found, or what became of it is known.
    fn found_again(&self, l: &mut Link) -> Result<(), Error> {
        if l.problem == LOST || l.problem == MISSING || l.problem == UNAVAILABLE || l.problem.starts_with(UNREADABLE) {
            l.problem.clear();
        }
        self.unask(l, "lost", None)
    }

    /// Say which note stands in the way.
    fn unreadable(&self, l: &mut Link, path: &str) -> Result<(), Error> {
        l.problem = format!("{UNREADABLE}{path}");
        self.save(l)
    }

    /// Nowhere: the user is told, and may unlink. Nothing else is done to it.
    fn lost(&self, l: &mut Link) -> Result<(), Error> {
        for kind in ["gone", "conflict", "duplicate", "unmarked"] {
            self.unask(l, kind, None)?;
        }
        let q = Asked {
            kind: "lost".into(),
            link: l.n,
            note: l.agreed.title.clone().unwrap_or_default(),
            detail: l.path.clone(),
            ..Asked::default()
        };
        if self.ask(q)?.1 == "unlink" {
            return self.local(|s| {
                if !l.task_id.is_empty() {
                    s.ignore(&self.sub, &l.task_id)?;
                }
                s.remove_link(&self.sub, l.n)
            });
        }
        l.problem = LOST.into();
        self.save(l)
    }

    /// Questions of this link that no longer apply.
    fn unask(&self, l: &Link, kind: &str, field: Option<&str>) -> Result<(), Error> {
        self.local(|s| {
            for q in s.questions(&self.sub)? {
                if q.link == l.n && q.kind == kind && field.is_none_or(|f| f == q.field) {
                    s.unask(&self.sub, q.n)?;
                }
            }
            Ok(())
        })
    }

    /// Ask (or keep asking) and return the answer, if one was given to exactly this.
    fn ask(&self, q: Asked) -> Result<(i64, String), Error> {
        self.local(|s| {
            s.ask(&self.sub, &q)?;
            let found = s.questions(&self.sub)?.into_iter().find(|a| (a.link, &a.task_id, &a.kind, &a.field) == (q.link, &q.task_id, &q.kind, &q.field));
            Ok(found.map(|a| (a.n, a.answer)).unwrap_or_default())
        })
    }

    fn duplicate(&self, l: &mut Link, found: &[Found]) -> Result<(), Error> {
        let lines: Vec<serde_json::Value> = found
            .iter()
            .map(|f| json!({ "root": self.libs[f.lib].root, "path": f.path, "line": f.task.line, "text": f.task.text }))
            .collect();
        let detail = serde_json::Value::from(lines).to_string();
        let spots = found.iter().map(|f| format!("{}:{}:{}", self.libs[f.lib].root, f.path, f.task.line)).collect::<Vec<_>>().join("\n");
        let q = Asked {
            kind: "duplicate".into(),
            link: l.n,
            note: spots,
            google: l.ours.to_string(),
            detail,
            ..Asked::default()
        };
        let (_, answer) = self.ask(q)?;
        if answer == "unlink" {
            self.local(|s| {
                if !l.task_id.is_empty() {
                    s.ignore(&self.sub, &l.task_id)?;
                }
                s.remove_link(&self.sub, l.n)
            })?;
            return Ok(());
        }
        // The chosen line keeps the ID; it is taken off the others.
        if let Some(chosen) = answer.strip_prefix("line:") {
            let is = |f: &Found| format!("{}:{}:{}", self.libs[f.lib].root, f.path, f.task.line) == chosen;
            if l.ours && found.iter().any(is) {
                for f in found.iter().filter(|f| !is(f)) {
                    // Read again: taking the ID off one line changed its note's version.
                    let Read::Note(note) = read(&self.libs[f.lib], &f.path) else { return Ok(()) };
                    let Some((task, twins)) = note.tasks.iter().find(|(t, _)| t.line == f.task.line && t.raw == f.task.raw) else { return Ok(()) };
                    let at = Found { task: task.clone(), twins: *twins, version: note.version.clone(), ..f.clone() };
                    if !matches!(self.write(&at, &TaskChange::Unlink(l.block.clone()))?, Written::Ok) {
                        return Ok(());
                    }
                }
                let kept = found.iter().find(|f| is(f)).expect("checked above");
                self.move_to(l, kept)?;
                l.state = ACTIVE.into();
                self.save(l)?;
                return self.unask(l, "duplicate", None);
            }
        }
        l.state = PAUSED.into();
        self.save(l)
    }

    fn pending(&self, l: &mut Link) -> Result<(), Error> {
        let found = match self.locate(l) {
            Located::One(f) => f,
            Located::Many(f) => return self.duplicate(l, &f),
            Located::Wait(Some(path)) => return self.unreadable(l, &path),
            Located::Wait(None) => return Ok(()),
            Located::Lost => return self.lost(l),
            Located::Gone => {
                self.found_again(l)?;
                if self.now() < l.created as u64 + GRACE {
                    return Ok(());
                }
                // The line went before Google was told, unless the insert did arrive.
                return match self.marked(&l.block, false)? {
                    Some(r) => {
                        (l.task_id, l.list_id) = (r.id, r.list_id);
                        l.state = ACTIVE.into();
                        self.save(l)
                    }
                    None => self.remove(l),
                };
            }
        };
        self.move_to(l, &found)?;
        self.found_again(l)?;
        if l.tried {
            // An ID NoteDeck did not make can repeat elsewhere: its task also has to have the title.
            let title = note_values(&found.task).title;
            let same = |r: &Remote| ours_shaped(&l.block) || r.title == title || l.agreed.title.as_ref() == Some(&r.title);
            let mut live = self.marked(&l.block, false)?.filter(same);
            let mut deleted = false;
            if live.is_none() && ours_shaped(&l.block) {
                if let Some(old) = self.marked(&l.block, true)? {
                    live = match self.still_there(&old.id, &old.list_id)? {
                        Look::There(r) => Some(r),
                        Look::Deleted => None,
                        Look::Unknown => return Ok(()),
                    };
                    if live.is_none() {
                        live = self.marked(&l.block, false)?;
                    }
                    deleted = live.is_none();
                }
            }
            if let Some(r) = live {
                (l.task_id, l.list_id) = (r.id, r.list_id);
                l.state = ACTIVE.into();
                l.problem.clear();
                self.save(l)?;
                return self.linked(l);
            }
            // Made, and deleted in Google since.
            if deleted && l.ours {
                return self.deleted_in_google(l, &Located::One(found));
            }
            // The ID was there before the user sent the line, and its task is deleted.
            if deleted {
                return self.new_id(l, &found);
            }
        }
        let old = std::mem::take(&mut l.problem);
        let v = note_values(&found.task);
        if let Some(problem) = google_title_problem(&v.title) {
            l.problem = problem.into();
            return self.save(l);
        }
        let Some(list) = self.local(|s| Ok(s.lists(&self.sub)?.into_iter().find(|x| x.target)))? else {
            l.problem = "Choose the Google list for sent tasks".into();
            return self.save(l);
        };
        let mut body = json!({ "title": v.title, "notes": marker_line(&l.block), "status": if v.done { "completed" } else { "needsAction" } });
        if !v.due.is_empty() {
            body["due"] = due_json(&v.due);
        }
        let hash = refusal(&list.id, &body);
        if old.starts_with(&hash) {
            l.problem = old;
            return self.save(l);
        }
        l.tried = true;
        l.problem.clear();
        // What is being sent: should the answer be lost, later changes are told apart from it.
        l.agreed = Agreed::from(&v);
        self.save(l)?;
        self.step("before-insert")?;
        match self.api(|a| a.insert(&list.id, body)) {
            Ok(task) => {
                self.step("after-insert")?;
                l.task_id = task.id.clone();
                l.list_id = list.id.clone();
                l.state = ACTIVE.into();
                self.local(|s| {
                    s.put_remote(&self.sub, &list.id, &task)?;
                    s.save_link(&self.sub, l)
                })
            }
            Err(e) if !stops_round(&e) => {
                // Refused: nothing was made.
                l.tried = false;
                l.problem = format!("{hash} {e}");
                self.save(l)
            }
            Err(e) => {
                // Turned away: Google made nothing, so there is no marker to look for.
                let turned_away = matches!(e, Error::Api(ApiError::RateLimited { .. } | ApiError::Rejected { status: 403, .. }));
                if turned_away && l.ours {
                    l.tried = false;
                    self.save(l)?;
                }
                Err(e)
            }
        }
    }

    /// Replace the ID of a line the user sends, whose old ID belongs to a deleted task.
    fn new_id(&self, l: &mut Link, f: &Found) -> Result<(), Error> {
        let block = self.free_block().map_err(Error::Other)?;
        let old = std::mem::replace(&mut l.block, block);
        // Recorded first: stopped in between, the link is for an ID no line has, and is dropped.
        (l.ours, l.tried) = (true, false);
        self.save(l)?;
        if let Written::Ok = self.write(f, &TaskChange::Relink(old.clone(), l.block.clone()))? {
            return self.pending(l);
        }
        l.block = old;
        (l.ours, l.tried) = (false, true);
        self.save(l)
    }

    /// A Google task with this marker that has no other link.
    fn marked(&self, block: &str, deleted: bool) -> Result<Option<Remote>, Error> {
        self.local(|s| {
            let linked: Vec<String> = s.links(&self.sub)?.into_iter().map(|l| l.task_id).collect();
            let mut stmt = s.conn.prepare("SELECT id FROM remote WHERE sub = ?1 AND marker = ?2 AND deleted = ?3").map_err(super::store::err)?;
            let ids: Vec<String> = stmt
                .query_map(rusqlite::params![self.sub, block, deleted], |r| r.get(0))
                .map_err(super::store::err)?
                .collect::<rusqlite::Result<_>>()
                .map_err(super::store::err)?;
            match ids.into_iter().find(|id| !linked.contains(id)) {
                Some(id) => s.remote(&self.sub, &id),
                None => Ok(None),
            }
        })
    }

    /// The Google task as it is now; `None` when Google says it is deleted or not there. The
    /// copy is brought up to date.
    pub fn fresh(&self, id: &str, list: &str) -> Result<Option<GTask>, Error> {
        match self.api(|a| a.get(list, id)) {
            Ok(t) => {
                self.local(|s| s.put_remote(&self.sub, list, &t))?;
                Ok((!t.deleted).then_some(t))
            }
            Err(Error::Api(ApiError::NotFound)) => {
                self.local(|s| s.remote_deleted(&self.sub, id))?;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// The copy of a linked task; a task that is in no list's copy is asked for by itself.
    /// `Ok(None)`: it can't be told now.
    fn remote_of(&self, l: &Link) -> Result<Option<Remote>, Error> {
        if let Some(r) = self.local(|s| s.remote(&self.sub, &l.task_id))? {
            return Ok(Some(r));
        }
        let look = if self.was_deleted(&l.task_id)? { Look::Deleted } else { self.find(&l.task_id, &l.list_id)? };
        Ok(match look {
            Look::There(r) => Some(r),
            Look::Unknown => None,
            Look::Deleted => Some(Remote {
                id: l.task_id.clone(),
                list_id: l.list_id.clone(),
                title: String::new(),
                done: false,
                due: String::new(),
                marker: String::new(),
                deleted: true,
            }),
        })
    }

    fn linked(&self, l: &mut Link) -> Result<(), Error> {
        let located = self.locate(l);
        match &located {
            Located::One(f) => {
                self.move_to(l, f)?;
                self.found_again(l)?;
                // The other line went by itself: this one may be an old copy.
                if l.state == PAUSED {
                    l.state = ACTIVE.into();
                    distrust(&mut l.agreed, &note_values(&f.task));
                    self.unask(l, "duplicate", None)?;
                }
                if l.task_id.is_empty() {
                    l.state = PENDING.into();
                    self.save(l)?;
                    return self.pending(l);
                }
                self.save(l)?;
                self.unask(l, "gone", None)?;
                self.unask(l, "unmarked", None)?;
                // Kept for when the ID goes from the line: what it last said.
                let title = note_values(&f.task).title;
                self.local(|s| {
                    let key = format!("seen:{}", l.n);
                    if s.value(&self.sub, &key)?.as_ref() != Some(&title) {
                        s.set_value(&self.sub, &key, Some(&title))?;
                    }
                    Ok(())
                })?;
            }
            Located::Many(_) | Located::Gone => {
                let before = l.problem.clone();
                self.found_again(l)?;
                if l.problem != before {
                    self.save(l)?;
                }
            }
            Located::Wait(Some(path)) => self.unreadable(l, path)?,
            Located::Wait(None) => {
                if !self.complete {
                    let home = self.libs.iter().any(|x| x.key == l.library);
                    l.problem = if home { MISSING } else { UNAVAILABLE }.into();
                    self.save(l)?;
                }
            }
            Located::Lost => {}
        }
        if l.task_id.is_empty() {
            return match &located {
                Located::Many(f) => self.duplicate(l, f),
                Located::Gone => {
                    l.state = PENDING.into();
                    self.save(l)
                }
                Located::Lost => self.lost(l),
                _ => Ok(()),
            };
        }
        let Some(mut remote) = self.remote_of(l)? else { return Ok(()) };
        if remote.deleted {
            match self.gone_from_google(l, &located, &remote.list_id)? {
                Some(r) => remote = r,
                None => return Ok(()),
            }
        }
        match located {
            Located::One(f) => self.compare(l, f, remote),
            Located::Many(f) => self.duplicate(l, &f),
            Located::Gone => self.line_gone(l, &remote),
            Located::Lost => self.lost(l),
            Located::Wait(_) => Ok(()),
        }
    }

    /// A linked task seems deleted. `Some`: it is not, and the link is to this one now.
    /// Otherwise the link has been dealt with.
    fn gone_from_google(&self, l: &mut Link, located: &Located, list: &str) -> Result<Option<Remote>, Error> {
        let mut there = match self.still_there(&l.task_id, list)? {
            Look::There(r) => Some(r),
            Look::Deleted => None,
            // It can't be told now: the link is left as it is.
            Look::Unknown => return Ok(None),
        };
        // Moved to another list under a new ID: the marker went with it.
        if there.is_none() && ours_shaped(&l.block) {
            there = self.marked(&l.block, false)?;
        }
        match there {
            Some(r) => {
                (l.task_id, l.list_id) = (r.id.clone(), r.list_id.clone());
                self.save(l)?;
                Ok(Some(r))
            }
            None => {
                self.deleted_in_google(l, located)?;
                Ok(None)
            }
        }
    }

    /// Unlink; take the ID off the line only if NoteDeck added it. The text is never touched.
    fn deleted_in_google(&self, l: &mut Link, located: &Located) -> Result<(), Error> {
        match located {
            Located::One(f) if l.ours => {
                if let Written::Later = self.write(f, &TaskChange::Unlink(l.block.clone()))? {
                    return self.save(l);
                }
            }
            // Its note is not there to be tidied: wait for it.
            Located::Wait(_) if l.ours => return Ok(()),
            Located::Lost if l.ours => return self.lost(l),
            _ => {}
        }
        self.remove(l)
    }

    /// Task lines of the link's note that say what the linked line said: (the line, whether it
    /// can be linked again).
    fn without_id(&self, l: &Link) -> Result<Vec<(Found, bool)>, Error> {
        let Some(lib) = self.libs.iter().position(|x| x.key == l.library && !x.remote) else { return Ok(Vec::new()) };
        let Read::Note(note) = read(&self.libs[lib], &l.path) else { return Ok(Vec::new()) };
        let seen = self.local(|s| s.value(&self.sub, &format!("seen:{}", l.n)))?;
        let said: Vec<&String> = [&l.agreed.title, &seen].into_iter().flatten().filter(|t| !t.is_empty()).collect();
        Ok(note
            .tasks
            .into_iter()
            .filter(|(t, _)| said.contains(&&note_values(t).title))
            .map(|(task, twins)| {
                let free = tasks::block_of(&task.raw).is_none();
                (Found { lib, path: l.path.clone(), task, twins, version: note.version.clone() }, free)
            })
            .collect())
    }

    /// The linked line lost its ID, as when somebody else stops syncing it. Nothing is gone,
    /// so nothing offers to delete the task.
    fn id_removed(&self, l: &mut Link, found: &[(Found, bool)]) -> Result<(), Error> {
        self.unask(l, "gone", None)?;
        let choose = matches!(found, [(_, true)]);
        let lines: Vec<serde_json::Value> = found
            .iter()
            .map(|(f, _)| json!({ "root": self.libs[f.lib].root, "path": f.path, "line": f.task.line, "text": f.task.text }))
            .collect();
        let q = Asked {
            kind: "unmarked".into(),
            link: l.n,
            note: l.agreed.title.clone().unwrap_or_default(),
            google: choose.to_string(),
            detail: serde_json::Value::from(lines).to_string(),
            ..Asked::default()
        };
        let (question, answer) = self.ask(q)?;
        if answer == "unlink" {
            return self.local(|s| {
                s.ignore(&self.sub, &l.task_id)?;
                s.remove_link(&self.sub, l.n)
            });
        }
        let [(f, true)] = found else { return Ok(()) };
        if answer != format!("line:{}:{}:{}", self.libs[f.lib].root, f.path, f.task.line) {
            return Ok(());
        }
        match self.write(f, &TaskChange::Link(l.block.clone()))? {
            Written::Ok => {
                distrust(&mut l.agreed, &note_values(&f.task));
                l.problem.clear();
                l.state = ACTIVE.into();
                self.save(l)?;
                self.unask(l, "unmarked", None)
            }
            Written::Later => Ok(()),
            // It never will: said, and asked again.
            Written::Refused(why) => {
                self.local(|s| s.set_answer(&self.sub, question, ""))?;
                l.problem = why;
                self.save(l)
            }
        }
    }

    fn line_gone(&self, l: &mut Link, remote: &Remote) -> Result<(), Error> {
        self.unask(l, "conflict", None)?;
        self.unask(l, "duplicate", None)?;
        let found = self.without_id(l)?;
        if !found.is_empty() {
            return self.id_removed(l, &found);
        }
        self.unask(l, "unmarked", None)?;
        let q = Asked {
            kind: "gone".into(),
            link: l.n,
            note: l.agreed.title.clone().unwrap_or_else(|| remote.title.clone()),
            google: summary(remote),
            detail: l.path.clone(),
            ..Asked::default()
        };
        let (question, answer) = self.ask(q)?;
        match answer.as_str() {
            "delete" => {
                // What the answer was given to has to still be there.
                let Some(now) = self.fresh(&l.task_id, &remote.list_id)? else {
                    // Deleted as wanted, unless it has only moved.
                    self.gone_from_google(l, &Located::Gone, &remote.list_id)?;
                    return Ok(());
                };
                let now = Remote::from((remote.list_id.as_str(), &now));
                if now.values() != remote.values() {
                    return self.local(|s| s.set_answer(&self.sub, question, ""));
                }
                match self.api(|a| a.delete(&remote.list_id, &l.task_id)) {
                    Ok(()) | Err(Error::Api(ApiError::NotFound)) => {}
                    Err(e) if stops_round(&e) => return Err(e),
                    Err(e) => {
                        l.problem = e.to_string();
                        return self.save(l);
                    }
                }
                self.local(|s| {
                    s.remote_deleted(&self.sub, &l.task_id)?;
                    s.remove_link(&self.sub, l.n)
                })
            }
            "unlink" => self.local(|s| {
                s.ignore(&self.sub, &l.task_id)?;
                s.remove_link(&self.sub, l.n)
            }),
            _ => Ok(()),
        }
    }

    /// Change one line. Never over unsaved text, and only the version that was read.
    pub fn write(&self, f: &Found, change: &TaskChange) -> Result<Written, Error> {
        let lib = &self.libs[f.lib];
        if (self.env.busy)(&lib.unsaved_key(&f.path)) {
            return Ok(Written::Later);
        }
        let wanted = TaskRef {
            root: lib.root,
            path: f.path.clone(),
            line: f.task.line,
            raw: f.task.raw.clone(),
            version: f.version.clone(),
            twins: f.twins,
        };
        let loc = self.env.state.loc(lib.root)?;
        let keeper = crate::commands::keeper(self.env.state, lib.root)?;
        // Under the gate: no write after a disconnect.
        let done = self.local(|_| Ok(tasks::edit(&loc, &keeper, &lib.db, &wanted, change)))?;
        (self.env.told)(&keeper);
        Ok(match done {
            Ok(()) => Written::Ok,
            Err(e) => match read(lib, &f.path) {
                Read::Note(n) if n.version == f.version => Written::Refused(e),
                _ => Written::Later,
            },
        })
    }

    /// The line with the link's ID as it is in its note now.
    fn again(&self, f: &Found, block: &str) -> Option<Found> {
        let Read::Note(note) = read(&self.libs[f.lib], &f.path) else { return None };
        let mut hits = note.tasks.into_iter().filter(|(t, _)| tasks::block_of(&t.raw) == Some(block));
        let (task, twins) = hits.next()?;
        hits.next().is_none().then(|| Found { task, twins, version: note.version, ..f.clone() })
    }

    fn compare(&self, l: &mut Link, f: Found, mut remote: Remote) -> Result<(), Error> {
        l.list_id = remote.list_id.clone();
        let note = note_values(&f.task);
        // Said again below if it still holds.
        let old = std::mem::take(&mut l.problem);
        let mut fresh = None;
        // Something is to be written: decide on what Google has now.
        if Field::ALL.iter().any(|x| x.decide(&l.agreed, &note, &remote.values()) != Move::Agree) || l.mark && remote.marker != l.block {
            let Some(t) = self.fresh(&l.task_id, &remote.list_id)? else {
                self.gone_from_google(l, &Located::One(f), &remote.list_id)?;
                return Ok(());
            };
            remote = Remote::from((remote.list_id.as_str(), &t));
            fresh = Some(t);
        }
        let google = remote.values();
        let (mut to_note, mut to_google) = (Vec::new(), Vec::new());
        for field in Field::ALL {
            let mut mv = field.decide(&l.agreed, &note, &google);
            // Why one side can't be written, if it can't.
            let cant = |mv: Move| -> Option<String> {
                match (mv, field) {
                    (Move::ToGoogle, Field::Title) => google_title_problem(&note.title).map(str::to_string),
                    (Move::ToNote, _) => {
                        let Read::Note(n) = read(&self.libs[f.lib], &f.path) else { return None };
                        let wanted = TaskRef {
                            root: self.libs[f.lib].root,
                            path: f.path.clone(),
                            line: f.task.line,
                            raw: f.task.raw.clone(),
                            version: f.version.clone(),
                            twins: f.twins,
                        };
                        // A note that moved on is simply tried again later.
                        (n.version == f.version).then(|| tasks::apply(&n.text, &n.version, &wanted, &field.change(&google)).err()).flatten()
                    }
                    _ => None,
                }
            };
            // A title from Google that the note would run or load is never written unasked.
            let warning = || -> Option<String> {
                if field != Field::Title {
                    return None;
                }
                let Read::Note(n) = read(&self.libs[f.lib], &f.path) else { return None };
                let wanted = TaskRef {
                    root: self.libs[f.lib].root,
                    path: f.path.clone(),
                    line: f.task.line,
                    raw: f.task.raw.clone(),
                    version: f.version.clone(),
                    twins: f.twins,
                };
                let new = tasks::apply(&n.text, &n.version, &wanted, &field.change(&google)).ok()?;
                markdown::adds_active_content(&n.text, &new).then(|| ACTIVE_TITLE.to_string())
            };
            let mut detail = String::new();
            if let Some(why) = cant(mv) {
                (mv, detail) = (Move::Conflict, why);
            }
            if let Some(why) = matches!(mv, Move::ToNote | Move::Conflict).then(warning).flatten() {
                (mv, detail) = (Move::Conflict, why);
            }
            match mv {
                Move::Agree => {
                    field.agree(&mut l.agreed, &note);
                    self.unask(l, "conflict", Some(field.name()))?;
                }
                Move::ToNote => {
                    self.unask(l, "conflict", Some(field.name()))?;
                    to_note.push(field);
                }
                Move::ToGoogle => {
                    self.unask(l, "conflict", Some(field.name()))?;
                    to_google.push(field);
                }
                Move::Conflict => {
                    let (no_note, no_google) = (cant(Move::ToGoogle), cant(Move::ToNote));
                    let blocked = match (&no_note, &no_google) {
                        (Some(_), Some(_)) => "both",
                        (Some(_), None) => "note",
                        (None, Some(_)) => "google",
                        (None, None) => "",
                    };
                    if detail.is_empty() {
                        detail = no_note.or(no_google).unwrap_or_default();
                    }
                    let q = Asked {
                        kind: "conflict".into(),
                        link: l.n,
                        field: field.name().into(),
                        note: field.of(&note),
                        google: field.of(&google),
                        detail,
                        blocked: blocked.into(),
                        ..Asked::default()
                    };
                    let (n, answer) = self.ask(q)?;
                    let chosen = match answer.as_str() {
                        "note" => Move::ToGoogle,
                        "google" => Move::ToNote,
                        _ => continue,
                    };
                    if cant(chosen).is_some() {
                        self.local(|s| s.set_answer(&self.sub, n, ""))?;
                    } else if chosen == Move::ToNote {
                        to_note.push(field);
                    } else {
                        to_google.push(field);
                    }
                }
            }
        }
        if !to_note.is_empty() || !to_google.is_empty() {
            if (self.env.busy)(&self.libs[f.lib].unsaved_key(&f.path)) {
                return self.save(l);
            }
        }
        for field in to_note {
            let Some(at) = self.again(&f, &l.block).filter(|at| field.of(&note_values(&at.task)) == field.of(&note)) else {
                return self.save(l);
            };
            match self.write(&at, &field.change(&google))? {
                Written::Ok => {
                    self.step("after-note-write")?;
                    field.agree(&mut l.agreed, &google);
                    self.save(l)?;
                    self.unask(l, "conflict", Some(field.name()))?;
                }
                Written::Later => return self.save(l),
                Written::Refused(why) => {
                    l.problem = why;
                }
            }
        }
        if !to_google.is_empty() {
            let body = patch_body(&to_google, &note);
            let hash = refusal(&format!("{}/{}", remote.list_id, l.task_id), &body);
            if old.starts_with(&hash) {
                l.problem = old;
            } else {
                self.step("before-patch")?;
                match self.api(|a| a.patch(&remote.list_id, &l.task_id, body)) {
                    Ok(t) => {
                        self.step("after-patch")?;
                        let got = Remote::from((remote.list_id.as_str(), &t)).values();
                        l.problem.clear();
                        for field in &to_google {
                            if field.of(&got) == field.of(&note) {
                                field.agree(&mut l.agreed, &note);
                                self.unask(l, "conflict", Some(field.name()))?;
                            } else {
                                l.problem = format!("{hash} Google did not take the change");
                            }
                        }
                        self.local(|s| s.put_remote(&self.sub, &remote.list_id, &t))?;
                    }
                    Err(e) if !stops_round(&e) => l.problem = format!("{hash} {e}"),
                    Err(e) => return Err(e),
                }
            }
        }
        if l.mark {
            match fresh {
                Some(t) if remote.marker != l.block => {
                    let notes = if t.notes.is_empty() { marker_line(&l.block) } else { format!("{}\n{}", t.notes, marker_line(&l.block)) };
                    if notes.chars().count() <= MAX_NOTES {
                        match self.api(|a| a.patch(&remote.list_id, &l.task_id, json!({ "notes": notes }))) {
                            Ok(t) => self.local(|s| s.put_remote(&self.sub, &remote.list_id, &t))?,
                            Err(e) if stops_round(&e) => return Err(e),
                            Err(_) => {}
                        }
                    }
                    l.mark = false;
                }
                _ => l.mark = remote.marker != l.block,
            }
        }
        self.save(l)
    }

    /// A Google task whose line was being added to a note when the app stopped.
    fn appending(&self, l: &mut Link) -> Result<(), Error> {
        match self.locate(l) {
            Located::One(f) => {
                self.move_to(l, &f)?;
                self.found_again(l)?;
                self.appended(l)?;
                self.linked(l)
            }
            Located::Many(f) => self.duplicate(l, &f),
            // The line was never written: the task stays Google's alone.
            Located::Gone if self.now() >= l.created as u64 + GRACE => self.remove(l),
            Located::Lost => self.lost(l),
            Located::Wait(Some(path)) => self.unreadable(l, &path),
            Located::Gone | Located::Wait(None) => Ok(()),
        }
    }

    /// The line of an added task is in its note: it is linked now. What was agreed on was
    /// recorded when the line was about to be written, and Google may have moved on since.
    pub fn appended(&self, l: &mut Link) -> Result<(), Error> {
        l.state = ACTIVE.into();
        l.mark = true;
        self.local(|s| {
            s.drop_task_work(&self.sub, &l.task_id)?;
            s.save_link(&self.sub, l)
        })
    }

    /// The changes made to tasks while they were only in Google. A task that was linked since
    /// still gets them: they were asked for.
    fn queued(&self) -> Result<HashMap<String, Agreed>, Error> {
        let mut changed: HashMap<String, Agreed> = HashMap::new();
        let queue = self.local(|s| s.queue(&self.sub))?;
        let adding: HashSet<String> =
            self.local(|s| Ok(s.links(&self.sub)?.into_iter().filter(|l| l.state == APPEND).map(|l| l.task_id).collect()))?;
        for q in queue {
            if adding.contains(&q.task_id) {
                continue;
            }
            // An earlier row's work may have changed or removed this one.
            let Some(q) = self.local(|s| Ok(s.queue(&self.sub)?.into_iter().find(|x| x.n == q.n)))? else { continue };
            let r = match self.queued_task(&q) {
                Ok(Some(r)) => r,
                Ok(None) => continue,
                Err(e) if self.ends(&e) => return Err(e),
                // Not knowing where the task is never gives a change up.
                Err(e) => {
                    self.refused(&q.task_id, 0, &format!("{e}. The change is kept"))?;
                    continue;
                }
            };
            match self.queued_one(&q, &r) {
                Ok(()) => {
                    self.not_refused(&q.task_id)?;
                    let before = changed.entry(q.task_id.clone()).or_default();
                    match q.kind.as_str() {
                        "done" => before.done = Some(q.base == "true"),
                        "due" => before.due = Some(q.base.clone()),
                        _ => {}
                    }
                }
                // Only a refusal of this very change gives it up.
                Err(Error::Api(ApiError::Rejected { status: 400, .. })) => {
                    let what = match q.kind.as_str() {
                        "done" => "tick",
                        "due" => "due date",
                        _ => "deletion",
                    };
                    self.refused(&q.task_id, self.now() + REFUSAL_SHOWN, &format!("Google refused the change of a task's {what}"))?;
                    self.local(|s| {
                        s.set_value(&self.sub, &format!("sent:{}:{}", q.task_id, q.kind), None)?;
                        s.unqueue(&self.sub, q.n, &q.value)
                    })?;
                }
                Err(e) if self.ends(&e) => return Err(e),
                Err(e) => self.refused(&q.task_id, 0, &format!("{e}. The change is kept"))?,
            }
        }
        // What was sent only matters while something of that task still waits.
        let waiting: HashSet<String> = self.local(|s| Ok(s.queue(&self.sub)?.into_iter().map(|q| q.task_id).collect()))?;
        for (key, _) in self.local(|s| s.values_from(&self.sub, "sent:"))? {
            let id = key["sent:".len()..].rsplit_once(':').map_or("", |(id, _)| id);
            if !waiting.contains(id) {
                self.local(|s| s.set_value(&self.sub, &key, None))?;
            }
        }
        // A task that is deleted leaves nothing to report.
        for (key, _) in self.local(|s| s.values_from(&self.sub, "refused:"))? {
            let id = &key["refused:".len()..];
            if self.local(|s| s.remote(&self.sub, id))?.is_none_or(|r| r.deleted) {
                self.not_refused(id)?;
            }
        }
        Ok(changed)
    }

    /// Keep a message about one task's change for the status; `until` 0: until the change works.
    fn refused(&self, task_id: &str, until: u64, message: &str) -> Result<(), Error> {
        self.local(|s| s.set_value(&self.sub, &format!("refused:{task_id}"), Some(&format!("{until}\n{message}"))))
    }

    fn not_refused(&self, task_id: &str) -> Result<(), Error> {
        self.local(|s| s.set_value(&self.sub, &format!("refused:{task_id}"), None))
    }

    /// The task a queued change is for, as Google has it now; `None` when nothing is to be done
    /// with it now.
    fn queued_task(&self, q: &super::sync_store::Queued) -> Result<Option<Remote>, Error> {
        // Missing from a list is not deleted: ask for it by itself.
        let look = match self.local(|s| s.remote(&self.sub, &q.task_id))? {
            Some(r) if !r.deleted => Look::There(r),
            Some(r) => self.still_there(&q.task_id, &r.list_id)?,
            None => match self.find(&q.task_id, &q.list_id)? {
                Look::Deleted => self.still_there(&q.task_id, &q.list_id)?,
                other => other,
            },
        };
        Ok(match look {
            Look::There(r) => match self.fresh(&q.task_id, &r.list_id)? {
                Some(t) => Some(Remote::from((r.list_id.as_str(), &t))),
                None => {
                    // The next round sends it where the task is now, or drops it.
                    if let Look::Deleted = self.still_there(&q.task_id, &r.list_id)? {
                        self.local(|s| s.drop_task_work(&self.sub, &q.task_id))?;
                    }
                    None
                }
            },
            Look::Deleted => {
                self.local(|s| s.drop_task_work(&self.sub, &q.task_id))?;
                None
            }
            Look::Unknown => None,
        })
    }

    /// A change that was sent and is seen to have arrived (also after its reply was lost) is
    /// where the waiting changes of that task now start from.
    fn settle_sent(&self, task_id: &str, now: &Remote) -> Result<(), Error> {
        self.local(|s| {
            for (kind, value) in [("done", now.done.to_string()), ("due", now.due.clone())] {
                let key = format!("sent:{task_id}:{kind}");
                if s.value(&self.sub, &key)?.as_ref() == Some(&value) {
                    s.rebase(&self.sub, task_id, kind, &value)?;
                    s.set_value(&self.sub, &key, None)?;
                }
            }
            Ok(())
        })
    }

    fn queued_one(&self, q: &super::sync_store::Queued, now: &Remote) -> Result<(), Error> {
        let now = now.clone();
        self.settle_sent(&q.task_id, &now)?;
        let Some(q) = self.local(|s| Ok(s.queue(&self.sub)?.into_iter().find(|x| x.n == q.n)))? else { return Ok(()) };
        if q.kind == "delete" {
            // Changed since the user chose to delete it: ask.
            if summary(&now) != q.base {
                let ask = Asked {
                    kind: "changed".into(),
                    task_id: q.task_id.clone(),
                    field: q.kind.clone(),
                    note: q.base.clone(),
                    google: summary(&now),
                    detail: now.title.clone(),
                    ..Asked::default()
                };
                let (n, answer) = self.ask(ask)?;
                match answer.as_str() {
                    "delete" => {}
                    "google" => {
                        return self.local(|s| {
                            s.unask(&self.sub, n)?;
                            s.unqueue(&self.sub, q.n, &q.value)
                        })
                    }
                    _ => return Ok(()),
                }
            }
            match self.api(|a| a.delete(&now.list_id, &q.task_id)) {
                Ok(()) | Err(Error::Api(ApiError::NotFound)) => {}
                Err(e) => return Err(e),
            }
            return self.local(|s| {
                s.remote_deleted(&self.sub, &q.task_id)?;
                s.drop_task_work(&self.sub, &q.task_id)
            });
        }
        let mut wanted = now.values();
        let field = if q.kind == "done" {
            wanted.done = q.value == "true";
            Field::Done
        } else {
            wanted.due = q.value.clone();
            Field::Due
        };
        let answered = |s: &mut Store, n: Option<i64>| {
            if let Some(n) = n {
                s.unask(&self.sub, n)?;
            }
            s.unqueue(&self.sub, q.n, &q.value)
        };
        let old = self.local(|s| Ok(s.questions(&self.sub)?.into_iter().find(|a| a.link == 0 && a.task_id == q.task_id && a.field == q.kind)))?;
        if field.of(&wanted) == field.of(&now.values()) {
            return self.local(|s| answered(s, old.map(|a| a.n)));
        }
        // A date changed on both sides: ask.
        if field == Field::Due && now.due != q.base {
            let ask = Asked {
                kind: "conflict".into(),
                task_id: q.task_id.clone(),
                field: q.kind.clone(),
                note: q.value.clone(),
                google: now.due.clone(),
                detail: now.title.clone(),
                ..Asked::default()
            };
            let (n, answer) = self.ask(ask)?;
            match answer.as_str() {
                "note" => {}
                "google" => return self.local(|s| answered(s, Some(n))),
                _ => return Ok(()),
            }
        }
        // Remembered apart from the row, which a newer change may rewrite or remove.
        self.local(|s| s.set_value(&self.sub, &format!("sent:{}:{}", q.task_id, q.kind), Some(&q.value)))?;
        self.step("queued-patch")?;
        let t = self.api(|a| a.patch(&now.list_id, &q.task_id, patch_body(&[field], &wanted)))?;
        self.local(|s| {
            s.put_remote(&self.sub, &now.list_id, &t)?;
            answered(s, old.map(|a| a.n))
        })?;
        self.settle_sent(&q.task_id, &Remote::from((now.list_id.as_str(), &t)))
    }
}
