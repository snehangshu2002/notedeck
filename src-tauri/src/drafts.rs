//! Crash recovery: unsaved editor content, kept in `<app data dir>/drafts/` until it is saved
//! or discarded. Drafts are never logged and never put into a library.
//!
//! Each app process writes into a folder of its own, `<session>/`, and holds a lock on
//! `<session>.lock` for as long as it lives. The drafts of a session are offered only by a
//! process that could take that lock, so never those of a running app; it then keeps the lock.
//! Within a session there is one draft per window, library, path and part. A draft that must
//! not be overwritten by later typing is "sealed" under a name of its own.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use notedeck_types::{DiffLine, DraftContent, DraftInfo, DraftOutcome, Root, CONFLICT_PREFIX};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, State, WebviewWindow};

use crate::commands::{self, blocking};
use crate::history::{library_key, private_dir, restrict, Keeper};
use crate::sheets::{self, SheetCache};
use crate::state::{AppState, Loc};
use crate::{db, fsutil, notebook};

/// Drafts older than this are removed at start, once they have been offered.
const KEEP_SECS: i64 = 30 * 24 * 60 * 60;
pub const NOTE: &str = "note";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Draft {
    /// The library's configured path, and its `library_key` (the same for a moved symlink).
    pub root: String,
    pub library: String,
    pub path: String,
    /// The window that wrote it.
    #[serde(default)]
    pub window: String,
    /// "file", or "note" for the file's companion note.
    pub part: String,
    pub time: i64,
    /// Rises with every write of a window, so that a late write can't undo a clear.
    pub rev: u64,
    pub kind: String,
    /// The version of the file (or note) the content is based on.
    pub base: String,
    pub content: DraftContent,
    /// Of a file that was opened on its own: `root` is its folder.
    #[serde(default)]
    pub loose: bool,
}

impl Draft {
    pub fn is_of_library(&self, root: &str) -> bool {
        self.root == root || library_key(root).is_ok_and(|k| k == self.library)
    }
}

pub struct Listed {
    pub id: String,
    pub file: PathBuf,
    /// `None`: the file can't be read.
    pub draft: Option<Draft>,
}

#[derive(Default)]
struct Held {
    own: Option<String>,
    /// Session -> its lock: our own and the dead ones we took over.
    locks: HashMap<String, fs::File>,
    /// Draft name -> the newest revision that was cleared.
    cleared: HashMap<String, u64>,
}

pub struct Drafts {
    dir: PathBuf,
    held: Mutex<Held>,
}

fn nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
}

/// The file name of a window's draft of one file, without extension.
fn name_of(label: &str, library: &str, path: &str, part: &str) -> String {
    let key = [label, library, path, part].join("\0");
    Sha256::digest(key.as_bytes()).iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn read_draft(file: &Path) -> Option<Draft> {
    serde_json::from_slice(&fs::read(file).ok()?).ok()
}

fn put(file: &Path, draft: &Draft) -> Result<(), String> {
    let bytes = serde_json::to_vec(draft).map_err(|_| "Cannot store the draft".to_string())?;
    fsutil::atomic_write(file, &bytes).map_err(|e| format!("Cannot store the draft: {e}"))?;
    restrict(file, 0o600)
}

fn remove_draft(file: &Path) -> Result<(), String> {
    let _ = fs::remove_file(file.with_extension("offered"));
    match fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

/// The draft files of a session folder (not the temporary files of a write that was cut off).
fn files_in(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else { return Vec::new() };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .collect();
    files.sort();
    files
}

impl Drafts {
    /// Nothing is touched on disk until it is used.
    pub fn new(dir: PathBuf) -> Drafts {
        Drafts { dir, held: Mutex::default() }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_path(&self, session: &str) -> PathBuf {
        self.dir.join(format!("{session}.lock"))
    }

    /// Take the lock of `session`; `None` when a running process has it.
    fn lock_session(&self, session: &str) -> Option<fs::File> {
        let path = self.lock_path(session);
        let file = fs::File::options().create(true).truncate(false).write(true).open(&path).ok()?;
        file.try_lock().ok()?;
        restrict(&path, 0o600).ok()?;
        // Removed by another process between opening and locking: this lock guards nothing.
        path.exists().then_some(file)
    }

    /// Our own session's folder, made on the first write.
    fn own(&self, held: &mut Held) -> Result<PathBuf, String> {
        private_dir(&self.dir)?;
        if held.own.is_none() {
            for n in 0..10 {
                let session = format!("{}-{:x}-{n}", std::process::id(), nanos());
                if let Some(lock) = self.lock_session(&session) {
                    held.locks.insert(session.clone(), lock);
                    held.own = Some(session);
                    break;
                }
            }
        }
        let folder = self.dir.join(held.own.as_deref().ok_or("Cannot lock the drafts folder")?);
        private_dir(&folder)?;
        Ok(folder)
    }

    /// The base of the draft a window has for a file.
    pub fn base_of(&self, label: &str, library: &str, path: &str, part: &str) -> Option<String> {
        let own = self.held().own.clone()?;
        let file = self.dir.join(own).join(format!("{}.json", name_of(label, library, path, part)));
        read_draft(&file).map(|d| d.base)
    }

    /// Store a window's draft, replacing its earlier one of the same file. `seal`: keep it under
    /// a name of its own, which later writes and clears leave alone.
    pub fn write(&self, draft: &Draft, seal: bool) -> Result<(), String> {
        let mut held = self.held();
        let name = name_of(&draft.window, &draft.library, &draft.path, &draft.part);
        if !seal && held.cleared.get(&name).is_some_and(|c| draft.rev <= *c) {
            return Ok(());
        }
        let folder = self.own(&mut held)?;
        let live = folder.join(format!("{name}.json"));
        if !seal {
            return put(&live, draft);
        }
        put(&folder.join(format!("{name}-{:x}.json", nanos())), draft)?;
        remove_draft(&live)
    }

    /// The content up to revision `rev` is saved or given up: the window's draft of the file
    /// goes, and its sealed copies.
    pub fn clear(&self, label: &str, library: &str, path: &str, part: &str, rev: u64) -> Result<(), String> {
        let mut held = self.held();
        let name = name_of(label, library, path, part);
        let cleared = held.cleared.entry(name.clone()).or_default();
        *cleared = rev.max(*cleared);
        let Some(own) = held.own.clone() else { return Ok(()) };
        let mut result = Ok(());
        for file in files_in(&self.dir.join(own)) {
            let of_name = file.file_stem().is_some_and(|s| {
                let s = s.to_string_lossy();
                s == name.as_str() || s.strip_prefix(&name).is_some_and(|r| r.starts_with('-'))
            });
            if of_name && !read_draft(&file).is_some_and(|d| d.rev > rev) {
                result = remove_draft(&file).and(result);
            }
        }
        result
    }

    /// The editor no longer has the text of a window's drafts of `path` (or of what is in that
    /// folder): from now on no clear of that window removes them. `part`: only of that part.
    pub fn detach(&self, label: &str, root: &str, path: &str, part: Option<&str>) -> Result<(), String> {
        let held = self.held();
        let Some(own) = &held.own else { return Ok(()) };
        let mut result = Ok(());
        for file in files_in(&self.dir.join(own)) {
            let Some(draft) = read_draft(&file).filter(|d| d.window == label && d.is_of_library(root) && part.is_none_or(|p| d.part == p)) else { continue };
            if !draft.path.strip_prefix(path).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) {
                continue;
            }
            // Named for no window, so for no clear.
            let target = file.with_file_name(format!("{}-{:x}.json", name_of("", &draft.library, &draft.path, &draft.part), nanos()));
            result = fs::rename(&file, target).map_err(|e| e.to_string()).and(result);
        }
        result
    }

    /// Take over the sessions of processes that are gone.
    fn adopt(&self, held: &mut Held) {
        let Ok(entries) = fs::read_dir(&self.dir) else { return };
        let sessions: HashSet<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                match name.strip_suffix(".lock") {
                    Some(s) => Some(s.to_string()),
                    None => e.path().is_dir().then_some(name),
                }
            })
            .collect();
        for session in sessions {
            if !held.locks.contains_key(&session) {
                if let Some(lock) = self.lock_session(&session) {
                    held.locks.insert(session, lock);
                }
            }
        }
    }

    /// Forget a dead session that has no drafts left.
    fn drop_if_empty(&self, held: &mut Held, session: &str) {
        let folder = self.dir.join(session);
        if held.own.as_deref() == Some(session) || !files_in(&folder).is_empty() {
            return;
        }
        let _ = fs::remove_dir_all(&folder);
        let _ = fs::remove_file(self.lock_path(session)); // while still locked
        held.locks.remove(session);
    }

    /// The drafts of earlier runs, newest first. Removes those older than 30 days that were
    /// listed before, and marks the others as offered.
    pub fn list(&self, now: i64) -> Vec<Listed> {
        let mut held = self.held();
        self.adopt(&mut held);
        let sessions: Vec<String> = held.locks.keys().filter(|s| held.own.as_ref() != Some(s)).cloned().collect();
        let mut out = Vec::new();
        for session in sessions {
            for file in files_in(&self.dir.join(&session)) {
                let Some(stem) = file.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
                let draft = read_draft(&file);
                let marker = file.with_extension("offered");
                if draft.as_ref().is_some_and(|d| now - d.time > KEEP_SECS) && marker.exists() {
                    let _ = remove_draft(&file);
                    continue;
                }
                if fs::write(&marker, b"").is_ok() {
                    let _ = restrict(&marker, 0o600);
                }
                out.push(Listed { id: format!("{session}/{stem}"), file, draft });
            }
            self.drop_if_empty(&mut held, &session);
        }
        out.sort_by_key(|l| std::cmp::Reverse(l.draft.as_ref().map_or(0, |d| d.time)));
        out
    }

    /// The file of a listed draft. Only of sessions we hold, so never of a running app.
    fn file_of(&self, held: &Held, id: &str) -> Result<(String, PathBuf), String> {
        let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        id.split_once('/')
            .filter(|(s, n)| plain(s) && plain(n) && held.locks.contains_key(*s) && held.own.as_deref() != Some(*s))
            .map(|(s, n)| (s.to_string(), self.dir.join(s).join(format!("{n}.json"))))
            .ok_or_else(|| "No such draft".to_string())
    }

    pub fn get(&self, id: &str) -> Result<Draft, String> {
        let held = self.held();
        read_draft(&self.file_of(&held, id)?.1).ok_or_else(|| "The draft can't be read".to_string())
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        let mut held = self.held();
        let (session, file) = self.file_of(&held, id)?;
        remove_draft(&file)?;
        self.drop_if_empty(&mut held, &session);
        Ok(())
    }

    /// A file or folder of library `from` was renamed or moved: its drafts (ours and those of
    /// earlier runs) name the new place. Ours keep a name their window clears them by (a live
    /// one its live name); those of earlier runs are sealed.
    pub fn moved(&self, from: &str, old: &str, to: &str, new: &str) -> Result<(), String> {
        let held = self.held();
        let library = library_key(to).unwrap_or_else(|_| to.to_string());
        let mut result = Ok(());
        for session in held.locks.keys() {
            for file in files_in(&self.dir.join(session)) {
                let Some(mut draft) = read_draft(&file).filter(|d| d.is_of_library(from)) else { continue };
                let rest = match draft.path.strip_prefix(old) {
                    Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.to_string(),
                    _ => continue,
                };
                let ours = held.own.as_ref() == Some(session);
                let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let old_name = name_of(&draft.window, &draft.library, &draft.path, &draft.part);
                // Detached and earlier ones have another name, and stay out of reach of clears.
                let (live, sealed) = (ours && stem == old_name, ours && stem.starts_with(&format!("{old_name}-")));
                draft.path = format!("{new}{rest}");
                draft.root = to.to_string();
                draft.library = library.clone();
                let window = if live || sealed { draft.window.as_str() } else { "" };
                let name = name_of(window, &library, &draft.path, &draft.part);
                let mut target = file.with_file_name(format!("{name}.json"));
                if !live || target.exists() {
                    target = file.with_file_name(format!("{name}-{:x}.json", nanos()));
                }
                if target == file {
                    continue;
                }
                // The old one goes only once the new one is stored.
                if let Err(e) = put(&target, &draft).and_then(|()| remove_draft(&file)) {
                    result = Err(e);
                }
            }
        }
        result
    }
}

// ------------------------------------------------------------------ restore

/// Where companion notes live.
pub struct Notes<'a> {
    pub db: &'a Mutex<Connection>,
    pub meta_root: &'a Path,
    pub adjacent: bool,
}

impl Notes<'_> {
    fn get(&self, path: &str) -> Result<String, String> {
        db::get_file_note(&self.db.lock().unwrap_or_else(|e| e.into_inner()), path).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// Only onto the version the draft is based on.
    Restore,
    /// Over whatever is there now, which the history keeps.
    Anyway,
    /// Into a new file next to it.
    Copy,
}

fn kept(why: impl Into<String>) -> Result<DraftOutcome, String> {
    Ok(DraftOutcome::Kept { why: why.into(), copy: false })
}

/// What the draft would store, over the content `current`.
fn bytes_of(draft: &Draft, current: Option<&[u8]>) -> Result<Vec<u8>, String> {
    match &draft.content {
        DraftContent::Text { text } => Ok(text.clone().into_bytes()),
        DraftContent::Notebook { notebook } => Ok(notebook::to_text(notebook)?.into_bytes()),
        DraftContent::Sheet { edits } => {
            let current = current.ok_or("The spreadsheet is gone, so the cell changes can't be applied.")?;
            sheets::apply_edits(Path::new(&draft.path), current, edits)
        }
    }
}

/// True when the draft has nothing that isn't stored.
pub fn is_stored(loc: &Loc, notes: &Notes, draft: &Draft) -> bool {
    if draft.part == NOTE {
        let DraftContent::Text { text } = &draft.content else { return false };
        return notes.get(&draft.path).is_ok_and(|n| &n == text || (n.trim().is_empty() && text.trim().is_empty()));
    }
    let Ok(Some(current)) = loc.read_opt(&draft.path) else { return false };
    bytes_of(draft, Some(&current)).is_ok_and(|b| b == current)
}

/// Put a draft back. Whatever it replaces is kept in the history first, or nothing is written.
/// The draft itself is not touched.
pub fn restore(loc: &Loc, keeper: &Keeper, notes: &Notes, root: u32, draft: &Draft, mode: Mode) -> Result<DraftOutcome, String> {
    let done = |path: &str| Ok(DraftOutcome::Done { root, path: path.to_string() });
    if let Loc::Local(folder) = loc {
        if !folder.is_dir() {
            return kept("The folder is not available.");
        }
    }
    // Nothing can be made beside a file that is open on its own.
    let can_copy = !matches!(loc, Loc::One(..));
    let path = draft.path.as_str();
    let current = match loc.read_opt(path) {
        Ok(c) => c,
        Err(e) => return kept(format!("The file can't be reached: {e}")),
    };
    if draft.part == NOTE {
        let DraftContent::Text { text } = &draft.content else { return kept("This draft is not a note.") };
        if current.is_none() {
            return kept("The file this note belongs to is gone. Compare shows the note's text.");
        }
        let old = notes.get(path)?;
        if mode == Mode::Restore && fsutil::version(old.as_bytes()) != draft.base && &old != text {
            return Ok(DraftOutcome::Changed { overwrite: true, copy: false });
        }
        if !old.is_empty() {
            if let Err(e) = keeper.force_note(path, old.as_bytes(), "recovery") {
                return kept(format!("The current note could not be kept in the history. {}", e.reason()));
            }
        }
        commands::save_note_sync(notes.db, keeper, notes.meta_root, path, text, notes.adjacent)?;
        return done(path);
    }
    let sheet = matches!(draft.content, DraftContent::Sheet { .. });
    if mode == Mode::Copy {
        let bytes = match bytes_of(draft, current.as_deref()) {
            Ok(b) => b,
            Err(e) => return kept(e),
        };
        let copy = commands::free_name(loc, path, "my copy")?;
        return match loc.save(&copy, &bytes, Some("")) {
            Ok(_) => done(&copy),
            Err(e) => kept(e),
        };
    }
    let Some(current) = current else {
        // Gone: create it again. "" is no file's version, so nothing gets replaced.
        let bytes = match bytes_of(draft, None) {
            Ok(b) => b,
            Err(e) => return kept(e),
        };
        return match loc.save(path, &bytes, Some("")) {
            Ok(_) => done(path),
            Err(e) => kept(e),
        };
    };
    let now = fsutil::version(&current);
    let changed = now != draft.base;
    // Cell changes belong to the version they were made in: over another one, only as a copy.
    if changed && (sheet || (mode == Mode::Restore && bytes_of(draft, None).map_or(true, |b| b != current))) {
        return Ok(DraftOutcome::Changed { overwrite: !sheet, copy: can_copy });
    }
    if let Err(e) = keeper.force(path, &current, "recovery") {
        let why = format!("The current file could not be kept in the history, so it was not replaced. {}", e.reason());
        return Ok(DraftOutcome::Kept { why, copy: can_copy });
    }
    let saved = match &draft.content {
        DraftContent::Sheet { edits } => commands::write_sheet_sync(loc, keeper, path, edits, &now, None),
        DraftContent::Notebook { notebook } => commands::nb_write_sync(loc, keeper, path, notebook, &now),
        DraftContent::Text { text } => keeper.save(loc, path, text.as_bytes(), Some(&now)),
    };
    match saved {
        Ok(_) => done(path),
        Err(e) if e.starts_with(CONFLICT_PREFIX) => Ok(DraftOutcome::Changed { overwrite: !sheet, copy: can_copy }),
        Err(e) => kept(e),
    }
}

/// How the draft differs from what is stored.
pub fn diff(loc: &Loc, notes: &Notes, draft: &Draft) -> Result<Vec<DiffLine>, String> {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    if draft.part == NOTE {
        let DraftContent::Text { text: mine } = &draft.content else { return Err("This draft is not a note".into()) };
        return Ok(fsutil::diff_lines(&notes.get(&draft.path)?, mine));
    }
    let current = loc.read_opt(&draft.path)?;
    if let DraftContent::Sheet { edits } = &draft.content {
        let delimited = [".csv", ".tsv"].iter().any(|x| draft.path.to_lowercase().ends_with(x));
        if let (true, Some(current)) = (delimited, &current) {
            return Ok(fsutil::diff_lines(&text(current), &text(&bytes_of(draft, Some(current))?)));
        }
        // A workbook is not text: list the changed cells.
        let cell = |mut c: usize| {
            let mut s = String::new();
            loop {
                s.insert(0, (b'A' + (c % 26) as u8) as char);
                if c < 26 {
                    return s;
                }
                c = c / 26 - 1;
            }
        };
        let line = |e: &notedeck_types::SheetEdit| DiffLine { tag: '+', text: format!("{}!{}{}: {}", e.sheet, cell(e.c), e.r + 1, e.value) };
        return Ok(edits.iter().map(line).collect());
    }
    Ok(fsutil::diff_lines(&current.map(|c| text(&c)).unwrap_or_default(), &text(&bytes_of(draft, None)?)))
}

// ------------------------------------------------------------------ commands

/// The library of a draft. A single file is opened again for it, as long as its folder is there.
fn root_of(state: &AppState, draft: &Draft) -> Option<Root> {
    let library = state.roots().into_iter().find(|r| draft.is_of_library(&r.path));
    library.or_else(|| {
        let mut parts = Path::new(&draft.path).components();
        let plain = matches!((parts.next(), parts.next()), (Some(Component::Normal(n)), None) if n == draft.path.as_str());
        let dir = Path::new(&draft.root).canonicalize().ok().filter(|_| draft.loose && plain)?;
        Some(state.add_loose(&dir, &draft.path))
    })
}

/// Run `f` with what a draft's library is made of.
fn with_library<T>(state: &AppState, id: u32, f: impl FnOnce(&Loc, &Notes) -> Result<T, String>) -> Result<T, String> {
    let loc = state.loc(id)?;
    if let Loc::Local(folder) = &loc {
        if !folder.is_dir() {
            return Err("The folder is not available.".into());
        }
    }
    let (db, meta_root) = (state.db(id)?, state.meta_root(id)?);
    let notes = Notes { db: &db, meta_root: &meta_root, adjacent: state.adjacent_for(id) };
    f(&loc, &notes)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn draft_write(
    window: WebviewWindow,
    state: State<'_, AppState>,
    root: u32,
    path: String,
    part: String,
    kind: String,
    base: String,
    rev: u64,
    content: DraftContent,
    seal: bool,
) -> Result<(), String> {
    let root_path = state.root_string(root)?;
    let loose = state.is_loose(root);
    let drafts = state.drafts.clone();
    let db = if part == NOTE { Some(state.db(root)?) } else { None };
    let label = window.label().to_string();
    blocking(move || {
        let library = library_key(&root_path).unwrap_or_else(|_| root_path.clone());
        // A note has no version of its own: what was stored when its draft began.
        let base = match &db {
            Some(db) => match drafts.base_of(&label, &library, &path, &part) {
                Some(b) => b,
                None => {
                    let conn = db.lock().unwrap_or_else(|e| e.into_inner());
                    fsutil::version(db::get_file_note(&conn, &path).unwrap_or_default().as_bytes())
                }
            },
            None => base,
        };
        let draft = Draft { window: label, root: root_path, library, path, part, time: db::now(), rev, kind, base, content, loose };
        drafts.write(&draft, seal)
    })
    .await
}

#[tauri::command]
pub async fn draft_clear(window: WebviewWindow, state: State<'_, AppState>, root: u32, path: String, part: String, rev: u64) -> Result<(), String> {
    let root_path = state.root_string(root)?;
    let drafts = state.drafts.clone();
    let label = window.label().to_string();
    blocking(move || {
        let library = library_key(&root_path).unwrap_or_else(|_| root_path.clone());
        drafts.clear(&label, &library, &path, &part, rev)
    })
    .await
}

#[tauri::command]
pub async fn draft_detach(window: WebviewWindow, state: State<'_, AppState>, root: u32, path: String, part: Option<String>) -> Result<(), String> {
    let root_path = state.root_string(root)?;
    let drafts = state.drafts.clone();
    let label = window.label().to_string();
    blocking(move || drafts.detach(&label, &root_path, &path, part.as_deref())).await
}

#[tauri::command]
pub async fn draft_moved(state: State<'_, AppState>, root: u32, path: String, dest_root: u32, new_path: String) -> Result<(), String> {
    let (from, to) = (state.root_string(root)?, state.root_string(dest_root)?);
    let drafts = state.drafts.clone();
    blocking(move || drafts.moved(&from, &path, &to, &new_path)).await
}

/// The drafts of earlier runs. Those equal to what is stored are removed without asking.
#[tauri::command]
pub async fn draft_list(app: AppHandle) -> Result<Vec<DraftInfo>, String> {
    blocking(move || {
        let state = tauri::Manager::state::<AppState>(&app);
        let mut out = Vec::new();
        for Listed { id, file, draft } in state.drafts.list(db::now()) {
            let Some(draft) = draft else {
                let path = file.to_string_lossy().into_owned();
                out.push(DraftInfo { id, library: String::new(), path, note: false, time: 0, damaged: true });
                continue;
            };
            let root = root_of(&state, &draft);
            // Nothing is fetched over SSH just to find that out.
            let reachable = |r: &Root| state.remote(r.id).is_none_or(|l| l.connected());
            if let Some(r) = root.as_ref().filter(|r| reachable(r)) {
                if with_library(&state, r.id, |loc, notes| Ok(is_stored(loc, notes, &draft))).unwrap_or(false) {
                    let _ = state.drafts.remove(&id);
                    continue;
                }
            }
            let library = root.map_or_else(|| draft.root.clone(), |r| r.name);
            out.push(DraftInfo { id, library, note: draft.part == NOTE, path: draft.path, time: draft.time, damaged: false });
        }
        Ok(out)
    })
    .await
}

#[tauri::command]
pub async fn draft_diff(app: AppHandle, id: String) -> Result<Vec<DiffLine>, String> {
    blocking(move || {
        let state = tauri::Manager::state::<AppState>(&app);
        let draft = state.drafts.get(&id)?;
        match root_of(&state, &draft) {
            Some(r) => with_library(&state, r.id, |loc, notes| diff(loc, notes, &draft)),
            None => Err("Its folder is no longer open in NoteDeck.".into()),
        }
    })
    .await
}

/// `mode`: "restore", "anyway" or "copy".
#[tauri::command]
pub async fn draft_restore(app: AppHandle, cache: State<'_, Arc<SheetCache>>, id: String, mode: String) -> Result<DraftOutcome, String> {
    let cache = cache.inner().clone();
    let mode = match mode.as_str() {
        "restore" => Mode::Restore,
        "anyway" => Mode::Anyway,
        "copy" => Mode::Copy,
        _ => return Err("Unknown way to restore".into()),
    };
    blocking(move || {
        let state = tauri::Manager::state::<AppState>(&app);
        let draft = state.drafts.get(&id)?;
        let Some(r) = root_of(&state, &draft) else { return kept("Its folder is no longer open in NoteDeck.") };
        let keeper = commands::keeper(&state, r.id)?;
        let outcome = with_library(&state, r.id, |loc, notes| {
            let outcome = restore(loc, &keeper, notes, r.id, &draft, mode);
            if !matches!(loc, Loc::Remote(_)) {
                if let Ok(abs) = loc.local_file(&draft.path) {
                    cache.invalidate(&abs);
                }
            }
            outcome
        });
        commands::tell_history(&app, &keeper);
        outcome.or_else(|e| kept(e))
    })
    .await
}

/// Discarded, or restored and shown.
#[tauri::command]
pub async fn draft_remove(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let drafts = state.drafts.clone();
    blocking(move || drafts.remove(&id)).await
}

#[cfg(test)]
mod tests;
