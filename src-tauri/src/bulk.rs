//! Bulk changes across libraries: preview, apply the ticked places, undo.
//!
//! The rules that keep files safe:
//! * the preview reads the real files, and gives each one's version and the byte ranges found;
//! * applying reads the file again and changes it only if it still has that version, only at
//!   ticked places that are still found there, only after the old content is in the version
//!   history, and saves with the version (temporary file and rename: old or new, never half);
//! * a file with unsaved text in any window is left alone;
//! * Undo puts back the exact earlier bytes, only over exactly what the operation wrote.
//!
//! Undo is kept in memory: until NoteDeck is closed or the next bulk change. The version
//! history keeps the earlier contents after that.
//!
//! Libraries opened over SSH are left out: their files may be in a live editing session.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use rusqlite::OptionalExtension;
use notedeck_types::{BulkDone, BulkFile, BulkMatch, BulkOp, BulkPick, BulkPreview, BulkReport, BulkSkip};
use tauri::{AppHandle, Manager};
use walkdir::WalkDir;

use crate::history::{Keeper, Unkept};
use crate::library::{is_skipped, kind_of};
use crate::state::{safe_join, to_rel, AppState, Db};
use crate::textmatch::Find;
use crate::{commands, fsutil, indexer, meta_sync, remote, tags, unsaved};

/// Larger files are not searched: they are reported.
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Matches listed in one preview, and per file. What is not listed is not changed.
const MAX_SHOWN: usize = 3000;
const MAX_SHOWN_PER_FILE: usize = 500;
const MAX_FIND_CHARS: usize = 1000;
/// Earlier contents held in memory for Undo, together.
const MAX_UNDO_BYTES: usize = 256 * 1024 * 1024;
const CONTEXT_CHARS: usize = 60;

const UNSAVED: &str = "it has unsaved changes in a window: save them and run this again";

/// One local library as a bulk change sees it.
pub struct Lib {
    pub root: u32,
    pub dir: PathBuf,
    pub keeper: Keeper,
    pub db: Option<Db>,
}

struct UndoFile {
    before: Vec<u8>,
    /// Version the operation wrote.
    after: String,
    count: u32,
}

/// A stored tag that was renamed.
struct UndoTag {
    old: String,
    new: String,
    /// Where the file had `new` from already ("manual" or "inline"); `None`: the rename added it.
    had_new: Option<String>,
}

struct UndoEntry {
    root: u32,
    path: String,
    file: Option<UndoFile>,
    tags: Vec<UndoTag>,
}

/// Everything the last operation changed.
#[derive(Default)]
pub struct Record {
    entries: Vec<UndoEntry>,
    /// What the operation was, for the Undo button.
    label: String,
    /// Name under which the history keeps what Undo replaces.
    why: &'static str,
}

impl Record {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Default)]
pub struct BulkState {
    /// Also held while an operation runs, so that two never overlap.
    undo: Mutex<Record>,
}

impl BulkState {
    /// For a bulk change that leaves the Undo record alone (an AI client's), so that it does
    /// not overlap with the app's own.
    pub(crate) fn hold(&self) -> MutexGuard<'_, Record> {
        lock(&self.undo)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn skip(root: u32, path: &str, reason: impl Into<String>) -> BulkSkip {
    BulkSkip { root, path: path.to_string(), reason: reason.into() }
}

fn check(op: &BulkOp) -> Result<(), String> {
    match op {
        BulkOp::Replace { find, with, .. } => {
            if find.is_empty() {
                return Err("Type the text to find".into());
            }
            if find.chars().count() > MAX_FIND_CHARS || with.chars().count() > MAX_FIND_CHARS {
                return Err(format!("The text to find and the replacement can be {MAX_FIND_CHARS} characters at most"));
            }
            Ok(())
        }
        BulkOp::Tag { old, new } => {
            if old.is_empty() {
                return Err("Choose the tag to rename".into());
            }
            tags::valid_name(new)?;
            if old == new {
                return Err("The new name is the same as the old one".into());
            }
            Ok(())
        }
    }
}

/// The operation with its tag names as they are compared and written.
fn normalised(op: &BulkOp) -> BulkOp {
    match op {
        BulkOp::Tag { old, new } => BulkOp::Tag {
            old: old.trim().trim_start_matches('#').to_lowercase(),
            new: new.trim().trim_start_matches('#').to_string(),
        },
        other => other.clone(),
    }
}

/// Name under which the history keeps what the operation replaces.
fn reason(op: &BulkOp) -> &'static str {
    match op {
        BulkOp::Replace { .. } => "replace",
        BulkOp::Tag { .. } => "tag-rename",
    }
}

fn undo_reason(op: &BulkOp) -> &'static str {
    match op {
        BulkOp::Replace { .. } => "replace-undo",
        BulkOp::Tag { .. } => "tag-undo",
    }
}

/// The operation in words.
fn describe(op: &BulkOp) -> String {
    let short = |s: &str| {
        let cut: String = s.chars().take(30).collect();
        if cut.len() < s.len() { format!("{cut}\u{2026}") } else { cut }
    };
    match op {
        BulkOp::Replace { find, with, .. } => format!("replace “{}” with “{}”", short(find), short(with)),
        BulkOp::Tag { old, new } => format!("rename tag #{} to #{}", short(old), short(new)),
    }
}

/// Whether bulk changes touch this kind of file at all.
fn eligible(op: &BulkOp, path: &Path) -> bool {
    match op {
        BulkOp::Replace { .. } => matches!(kind_of(path), "markdown" | "html" | "latex" | "text"),
        BulkOp::Tag { .. } => kind_of(path) == "markdown",
    }
}

/// A place in a file, and what goes there.
struct Place {
    start: usize,
    end: usize,
    result: String,
}

/// The places in `text` the operation would change, and how many look alike but are left alone.
fn places(op: &BulkOp, text: &str) -> Result<(Vec<Place>, usize), String> {
    match op {
        BulkOp::Replace { find, with, match_case, whole_word } => {
            let ranges = Find::new(*match_case, *whole_word).ranges(text, find);
            Ok((ranges.into_iter().map(|(start, end)| Place { start, end, result: with.clone() }).collect(), 0))
        }
        BulkOp::Tag { old, new } => {
            let found = tags::find(text, old, new)?;
            let places = found.occurrences.into_iter().map(|o| Place { start: o.range.start, end: o.range.end, result: o.result });
            Ok((places.collect(), found.left_alone))
        }
    }
}

/// `text` with the ticked places changed. Ticks that are not found in it are refused.
fn changed_text(op: &BulkOp, text: &str, ticked: &[(usize, usize)]) -> Result<String, String> {
    const STALE: &str = "the file no longer matches the preview";
    match op {
        BulkOp::Replace { with, .. } => {
            let (all, _) = places(op, text)?;
            let all: HashSet<(usize, usize)> = all.iter().map(|p| (p.start, p.end)).collect();
            let mut ticked = ticked.to_vec();
            ticked.sort_unstable();
            ticked.dedup();
            if !ticked.iter().all(|t| all.contains(t)) {
                return Err(STALE.into());
            }
            let mut out = String::with_capacity(text.len());
            let mut at = 0;
            for (start, end) in ticked {
                out.push_str(&text[at..start]);
                out.push_str(with);
                at = end;
            }
            out.push_str(&text[at..]);
            Ok(out)
        }
        BulkOp::Tag { old, new } => tags::rewrite(text, old, new, ticked),
    }
}

fn shown(text: &str, place: &Place, line: u32) -> BulkMatch {
    let line_start = text[..place.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[place.end..].find('\n').map_or(text.len(), |i| place.end + i);
    let before: Vec<char> = text[line_start..place.start].chars().rev().take(CONTEXT_CHARS).collect();
    BulkMatch {
        start: place.start as u64,
        end: place.end as u64,
        line,
        before: before.into_iter().rev().collect::<String>().trim_start_matches('\u{feff}').to_string(),
        text: text[place.start..place.end].to_string(),
        after: text[place.end..line_end].trim_end_matches('\r').chars().take(CONTEXT_CHARS).collect(),
        result: place.result.clone(),
    }
}

/// What a preview looks at and how much of it it lists.
pub(crate) struct Scope<'a> {
    /// Files (library, path) that may be looked at. Of the others nothing is said.
    pub allowed: &'a dyn Fn(u32, &str) -> bool,
    pub max_shown: usize,
    pub max_per_file: usize,
}

/// The files of a library the operation may change, and what it can't look into.
fn files(op: &BulkOp, lib: &Lib, scope: &Scope, skipped: &mut Vec<BulkSkip>) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let walker = WalkDir::new(&lib.dir).follow_links(false).sort_by_file_name().into_iter().filter_entry(|e| {
        e.depth() == 0 || !is_skipped(e.path(), &e.file_name().to_string_lossy())
    });
    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                let path = e.path().and_then(|p| to_rel(&lib.dir, p)).unwrap_or_default();
                if (scope.allowed)(lib.root, &path) {
                    skipped.push(skip(lib.root, &path, format!("not searched: {e}")));
                }
                continue;
            }
        };
        let linked_folder = entry.path_is_symlink() && entry.path().is_dir();
        if !linked_folder && (!eligible(op, entry.path()) || entry.file_type().is_dir()) {
            continue;
        }
        // The name as listed, not where a link leads.
        let Ok(rel) = entry.path().strip_prefix(&lib.dir) else { continue };
        if !(scope.allowed)(lib.root, &rel.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/")) {
            continue;
        }
        let Some(rel) = rel.to_str().map(|r| r.replace(std::path::MAIN_SEPARATOR, "/")) else {
            skipped.push(skip(lib.root, &rel.to_string_lossy(), "not searched: its name is not valid text"));
            continue;
        };
        if entry.path_is_symlink() {
            skipped.push(skip(lib.root, &rel, "not searched: it is a link to another place"));
        } else if entry.file_type().is_file() && !meta_sync::is_adjacent_sidecar(entry.path()) {
            out.push((rel, entry.into_path()));
        }
    }
    out
}

/// The file's text, or why it can't be searched.
fn read_whole(abs: &Path) -> Result<(String, String), String> {
    let size = fs::metadata(abs).map_err(|e| format!("can't be read: {e}"))?.len();
    if size > MAX_FILE_BYTES {
        return Err(format!("larger than {} MB", MAX_FILE_BYTES / 1024 / 1024));
    }
    let bytes = fs::read(abs).map_err(|e| format!("can't be read: {e}"))?;
    let version = fsutil::version(&bytes);
    let text = String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_string())?;
    Ok((text, version))
}

/// Stored tags (added in the app, not written in the file) that the rename would change.
fn stored_tags(op: &BulkOp, lib: &Lib) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let (BulkOp::Tag { old, new }, Some(db)) = (op, &lib.db) else { return Ok(out) };
    for (path, list) in crate::db::all_manual_tags(&lock(db)).map_err(|e| e.to_string())? {
        for tag in list {
            if tags::renamed(&tag, old, new).is_some_and(|to| to.to_lowercase() != tag) {
                out.entry(path.clone()).or_default().push(tag);
            }
        }
    }
    Ok(out)
}

/// Whether the library already has a tag of the new name.
fn exists(op: &BulkOp, lib: &Lib) -> bool {
    let (BulkOp::Tag { old, new }, Some(db)) = (op, &lib.db) else { return false };
    let new = new.to_lowercase();
    new != *old && crate::db::tag_counts(&lock(db)).is_ok_and(|t| t.iter().any(|(tag, _)| *tag == new))
}

pub fn preview(op: &BulkOp, libs: &[Lib]) -> Result<BulkPreview, String> {
    let all = Scope { allowed: &|_, _| true, max_shown: MAX_SHOWN, max_per_file: MAX_SHOWN_PER_FILE };
    let (mut out, _) = preview_within(op, libs, &all)?;
    if let BulkOp::Tag { new, .. } = &normalised(op) {
        if libs.iter().any(|l| exists(&normalised(op), l)) {
            out.notes.insert(0, format!("“{new}” is already a tag: the two will be merged."));
        }
    }
    Ok(out)
}

/// `preview` of the files in `scope`; also says how many places are not listed.
pub(crate) fn preview_within(op: &BulkOp, libs: &[Lib], scope: &Scope) -> Result<(BulkPreview, usize), String> {
    let op = &normalised(op);
    check(op)?;
    let mut out = BulkPreview::default();
    let mut listed = 0usize;
    let (mut unlisted, mut unlisted_files, mut left_alone) = (0usize, 0usize, 0usize);
    // A library inside another one: each file's text is listed once. Where it can't be changed,
    // the other library's stored tags stay too.
    let (mut seen, mut unchanged) = (HashSet::new(), HashSet::new());
    for lib in libs {
        let mut stored = stored_tags(op, lib)?;
        stored.retain(|path, _| (scope.allowed)(lib.root, path));
        stored.retain(|path, _| {
            let there = present(lib, path);
            if !there {
                out.skipped.push(skip(lib.root, path, "it is no longer there: its stored tags keep the old name"));
            }
            there
        });
        let before = out.skipped.len();
        let listing = files(op, lib, scope, &mut out.skipped);
        for s in &out.skipped[before..] {
            stored.retain(|path, _| !Path::new(path).starts_with(&s.path) || s.path.is_empty());
        }
        for (rel, abs) in listing {
            if !seen.insert(abs.clone()) {
                if unchanged.contains(&abs) {
                    stored.remove(&rel);
                }
                continue;
            }
            let found = read_whole(&abs).and_then(|(text, version)| places(op, &text).map(|(p, alone)| (text, version, p, alone)));
            let (text, version, places, alone) = match found {
                Ok(f) => f,
                Err(reason) => {
                    // Its stored tags stay too, so that the file and they keep agreeing.
                    stored.remove(&rel);
                    unchanged.insert(abs);
                    out.skipped.push(skip(lib.root, &rel, format!("left alone: {reason}")));
                    continue;
                }
            };
            left_alone += alone;
            if places.is_empty() {
                continue;
            }
            let room = scope.max_per_file.min(scope.max_shown - listed);
            let hidden = places.len().saturating_sub(room);
            unlisted += hidden;
            if room == 0 {
                stored.remove(&rel);
                unchanged.insert(abs);
                unlisted_files += 1;
                continue;
            }
            let mut line = 1u32;
            let mut counted = 0;
            let matches: Vec<BulkMatch> = places
                .iter()
                .take(room)
                .map(|p| {
                    line += text[counted..p.start].matches('\n').count() as u32;
                    counted = p.start;
                    shown(&text, p, line)
                })
                .collect();
            listed += matches.len();
            let stored = stored.remove(&rel).unwrap_or_default();
            out.files.push(BulkFile { root: lib.root, path: rel, version, matches, hidden: hidden as u32, stored });
        }
        out.files.extend(stored.into_iter().map(|(path, stored)| BulkFile { root: lib.root, path, stored, ..Default::default() }));
    }
    if unlisted > 0 {
        let more = if unlisted_files > 0 { format!(", among them everything in {unlisted_files} more files") } else { String::new() };
        out.notes.push(format!(
            "The list is cut off: {unlisted} more matches are not shown{more}. Only what is listed can be changed; run it again for the rest."
        ));
    }
    if left_alone > 0 {
        out.notes.push(format!("{left_alone} places in code, links, headings, HTML or math, or written as a YAML alias, are left as they are."));
    }
    Ok((out, unlisted))
}

/// Whether the file can be replaced in one step. Without that a failed write could leave half a
/// file, so it is not touched.
fn writable(abs: &Path) -> Result<(), String> {
    let meta = fs::metadata(abs).map_err(|e| e.to_string())?;
    if meta.permissions().readonly() {
        return Err("the file is read-only".into());
    }
    let probe = abs.with_file_name(format!(".nd-probe-{}.tmp", std::process::id()));
    fs::File::options().write(true).create_new(true).open(&probe).map_err(|e| format!("its folder can't be written: {e}"))?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

/// The path of a previewed file, if it is still a plain file of the library.
fn target(lib: &Lib, rel: &str) -> Result<PathBuf, String> {
    let abs = safe_join(&lib.dir, rel)?;
    let listed = lib.dir.join(rel);
    if fs::symlink_metadata(&listed).is_ok_and(|m| m.is_file()) {
        Ok(abs)
    } else {
        Err("it is no longer there".into())
    }
}

/// The index, and with it tags and links, learns the new content at once: the watcher can't
/// tell a change of the same size within the same second.
fn reindex(lib: &Lib, abs: &Path, rel: &str) {
    let Some(db) = &lib.db else { return };
    let _ = lock(db).execute("DELETE FROM file_meta WHERE path = ?1", [rel]);
    indexer::index_file_unresolved(&lib.dir, db, abs);
}

/// `fsutil::save` over `old`, and if that fails, an account of what is in the file now.
fn write(abs: &Path, old: &[u8], new: &[u8], version: &str) -> Result<String, String> {
    let Err(e) = fsutil::save(abs, new, Some(version)) else { return Ok(fsutil::version(new)) };
    if e.starts_with(notedeck_types::CONFLICT_PREFIX) {
        return Err("it changed while it was being written".into());
    }
    // Where the system refuses the rename, the file is written in place, which can stop halfway.
    match fs::read(abs) {
        Ok(now) if now == new => Ok(fsutil::version(new)),
        // Only the start of the new text is what half a write looks like; anything else is
        // somebody else's and stays.
        Ok(now) if now != old && now.len() < new.len() && new.starts_with(&now) && fsutil::save(abs, old, None).is_err() => {
            Err(format!("{e}. THE FILE MAY BE INCOMPLETE: restore it from the version history"))
        }
        _ => Err(e),
    }
}

/// Change one file. `Err((reason, stop))`: nothing was written; `stop` if the history can't be
/// used at all.
fn apply_file(
    op: &BulkOp,
    lib: &Lib,
    pick: &BulkPick,
    undo_room: usize,
) -> Result<UndoFile, (String, bool)> {
    let left = |reason: String| (reason, false);
    let abs = target(lib, &pick.path).map_err(left)?;
    if !eligible(op, &abs) {
        return Err(left("this kind of file is not changed".into()));
    }
    let before = fs::read(&abs).map_err(|e| left(format!("can't be read: {e}")))?;
    if fsutil::version(&before) != pick.version {
        return Err(left("it changed since the preview".into()));
    }
    let text = std::str::from_utf8(&before).map_err(|_| left("not UTF-8 text".into()))?;
    let ticked: Vec<(usize, usize)> = pick.ranges.iter().map(|&(a, b)| (a as usize, b as usize)).collect();
    let new = changed_text(op, text, &ticked).map_err(left)?;
    if new.as_bytes() == before {
        return Err(left("the replacement is the same as the text".into()));
    }
    writable(&abs).map_err(left)?;
    if before.len() > undo_room {
        return Err(left("too much for one operation: run it again for the rest".into()));
    }
    lib.keeper.force(&pick.path, &before, reason(op)).map_err(|unkept| {
        let stop = matches!(unkept, Unkept::Store(_));
        (format!("the version history can't keep its content: {}", unkept.reason()), stop)
    })?;
    let after = write(&abs, &before, new.as_bytes(), &pick.version).map_err(left)?;
    Ok(UndoFile { before, after, count: ticked.len() as u32 })
}

/// Say which of the previewed files have text that is only in a window: it was not searched.
fn note_unsaved(op: &BulkOp, libs: &[Lib], unsaved: &HashSet<PathBuf>, notes: &mut Vec<String>) {
    let mut names: Vec<String> = unsaved
        .iter()
        .filter(|p| eligible(op, p))
        .filter_map(|p| libs.iter().find_map(|l| to_rel(&l.dir, p.strip_prefix(&l.dir).ok().map(|_| p)?)))
        .collect();
    names.sort();
    for name in names {
        notes.push(format!(
            "“{name}” has unsaved text in a window. What is typed there was not searched, and the file will be skipped until it is saved."
        ));
    }
}

/// Whether the file or folder that stored tags belong to is still there.
fn present(lib: &Lib, rel: &str) -> bool {
    safe_join(&lib.dir, rel).is_ok() && fs::symlink_metadata(lib.dir.join(rel)).is_ok()
}

/// Rename the ticked stored tags of one file, all of them or none.
fn rename_stored(op: &BulkOp, lib: &Lib, pick: &BulkPick) -> Result<Vec<UndoTag>, String> {
    let BulkOp::Tag { old, new } = op else { return Ok(Vec::new()) };
    if pick.stored.is_empty() {
        return Ok(Vec::new());
    }
    if !present(lib, &pick.path) {
        return Err("it is no longer there: its stored tags keep the old name".into());
    }
    let renames: Vec<(&String, String)> = pick
        .stored
        .iter()
        .filter_map(|tag| Some((tag, tags::renamed(tag, old, new)?.to_lowercase())).filter(|(tag, to)| *tag != to))
        .collect();
    let db = lib.db.as_ref().ok_or("the library's index can't be opened")?;
    move_tags(&mut lock(db), &pick.path, &renames).map_err(|e| format!("its stored tags were not renamed: {e}"))
}

/// Where a file has `tag` from, if it has it.
fn source_of(conn: &rusqlite::Connection, path: &str, tag: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT source FROM tags WHERE path = ?1 AND tag = ?2", [path, tag], |r| r.get(0)).optional()
}

/// All the old rows go before any new one comes: a new name can be another old one (`work`
/// to `work/old`).
fn move_tags(conn: &mut rusqlite::Connection, path: &str, renames: &[(&String, String)]) -> rusqlite::Result<Vec<UndoTag>> {
    let tx = conn.transaction()?;
    let mut moved = Vec::new();
    for (from, to) in renames {
        if tx.execute("DELETE FROM tags WHERE path = ?1 AND tag = ?2 AND source = 'manual'", [path, from.as_str()])? > 0 {
            moved.push(UndoTag { old: from.to_string(), new: to.clone(), had_new: None });
        }
    }
    for t in &mut moved {
        t.had_new = source_of(&tx, path, &t.new)?;
    }
    for t in &moved {
        tx.execute("INSERT OR IGNORE INTO tags(path, tag, source) VALUES (?1, ?2, 'manual')", [path, &t.new])?;
    }
    tx.commit()?;
    Ok(moved)
}

/// Whether what the rename wrote, or merged into, is still there.
fn still_renamed(lib: &Lib, path: &str, t: &UndoTag) -> bool {
    let Some(db) = &lib.db else { return false };
    let source = source_of(&lock(db), path, &t.new).ok().flatten();
    match t.had_new.as_deref() {
        Some("inline") => source.is_some(),
        _ => source.as_deref() == Some("manual"),
    }
}

/// Put renamed stored tags back. Tags the user has added since are not touched.
fn restore_stored(lib: &Lib, path: &str, renamed: &[UndoTag]) -> Result<(), String> {
    if renamed.is_empty() {
        return Ok(());
    }
    let db = lib.db.as_ref().ok_or("the library's index can't be opened")?;
    let mut conn = lock(db);
    let put = |conn: &mut rusqlite::Connection| -> rusqlite::Result<()> {
        let tx = conn.transaction()?;
        for t in renamed.iter().filter(|t| t.had_new.is_none()) {
            tx.execute("DELETE FROM tags WHERE path = ?1 AND tag = ?2 AND source = 'manual'", [path, &t.new])?;
        }
        for t in renamed {
            // It was a stored tag, so it is one again, also where the text has it too.
            tx.execute("INSERT OR REPLACE INTO tags(path, tag, source) VALUES (?1, ?2, 'manual')", [path, &t.old])?;
        }
        tx.commit()
    };
    put(&mut conn).map_err(|e| format!("its stored tags were not put back: {e}"))
}

/// Bring a file's index up to date: always after writing it, and for Markdown after its stored
/// tags changed (a stored tag hides the same one from the text).
fn refresh(lib: &Lib, path: &str, written: bool) {
    if let Ok(abs) = target(lib, path) {
        if written || kind_of(&abs) == "markdown" {
            reindex(lib, &abs, path);
        }
    }
}

/// Once more when everything is done: the same file can be in two libraries.
fn refresh_tagged(libs: &[Lib], tagged: &[(u32, String)]) {
    for (root, path) in tagged {
        if let Some(lib) = libs.iter().find(|l| l.root == *root) {
            refresh(lib, path, false);
        }
    }
}

/// Links are resolved once, after all the files.
fn resolve_links(libs: &[Lib], written: &HashSet<u32>) {
    for db in libs.iter().filter(|l| written.contains(&l.root)).filter_map(|l| l.db.as_ref()) {
        indexer::resolve_all_links(&mut lock(db));
    }
}

/// `meta.json` mirrors the stored tags.
fn mirror(libs: &[Lib], changed: &HashSet<u32>, notes: &mut Vec<String>) {
    for lib in libs.iter().filter(|l| changed.contains(&l.root)) {
        let Some(db) = &lib.db else { continue };
        if let Err(e) = meta_sync::sync_meta_json(&lib.dir, &lock(db)) {
            notes.push(format!("The copy of the stored tags in .notedeck/meta.json could not be written: {e}"));
        }
    }
}

/// Change the ticked places. The record holds what was changed, for `undo`.
pub fn apply(op: &BulkOp, libs: &[Lib], picks: &[BulkPick], unsaved: &HashSet<PathBuf>) -> Result<(BulkReport, Record), String> {
    let op = &normalised(op);
    check(op)?;
    let mut report = BulkReport::default();
    let mut record = Record { label: describe(op), why: undo_reason(op), ..Default::default() };
    let mut held = 0usize;
    let mut stopped: Option<String> = None;
    let mut tagged = Vec::new();
    // Files whose text was to change and did not.
    let mut unchanged = HashSet::new();
    for pick in picks.iter().filter(|p| !p.ranges.is_empty() || !p.stored.is_empty()) {
        let Some(lib) = libs.iter().find(|l| l.root == pick.root) else {
            report.skipped.push(skip(pick.root, &pick.path, "its library is not open"));
            continue;
        };
        if unsaved.contains(&lib.dir.join(&pick.path)) {
            report.skipped.push(skip(pick.root, &pick.path, UNSAVED));
            continue;
        }
        let abs = lib.dir.join(&pick.path);
        let file = match (pick.ranges.is_empty(), &stopped) {
            (true, _) if unchanged.contains(&abs) => {
                report.skipped.push(skip(pick.root, &pick.path, "its text was not changed, so its stored tags keep the old name"));
                continue;
            }
            (true, _) => None,
            (false, Some(why)) => {
                unchanged.insert(abs);
                report.skipped.push(skip(pick.root, &pick.path, why.clone()));
                continue;
            }
            (false, None) => match apply_file(op, lib, pick, MAX_UNDO_BYTES - held) {
                Ok(file) => Some(file),
                Err((why, stop)) => {
                    if stop {
                        stopped = Some(why.clone());
                    }
                    unchanged.insert(abs);
                    report.skipped.push(skip(pick.root, &pick.path, why));
                    continue;
                }
            },
        };
        // First, so that the index knows which tags the new text has.
        if file.is_some() {
            refresh(lib, &pick.path, true);
        }
        let renamed = rename_stored(op, lib, pick).unwrap_or_else(|why| {
            report.skipped.push(skip(pick.root, &pick.path, why));
            Vec::new()
        });
        if !renamed.is_empty() {
            refresh(lib, &pick.path, false);
            tagged.push((pick.root, pick.path.clone()));
        }
        let count = file.as_ref().map_or(0, |f| f.count) + renamed.len() as u32;
        if count == 0 {
            continue;
        }
        held += file.as_ref().map_or(0, |f| f.before.len());
        report.changed.push(BulkDone { root: pick.root, path: pick.path.clone(), count });
        // Recorded as soon as it is changed.
        record.entries.push(UndoEntry { root: pick.root, path: pick.path.clone(), file, tags: renamed });
    }
    refresh_tagged(libs, &tagged);
    mirror(libs, &tagged.iter().map(|t| t.0).collect(), &mut report.notes);
    resolve_links(libs, &record.entries.iter().filter(|e| e.file.is_some()).map(|e| e.root).collect());
    report.can_undo = !record.is_empty();
    Ok((report, record))
}

/// Put one file back, if it still holds exactly what was written.
fn undo_file(lib: &Lib, path: &str, file: &UndoFile, why: &str) -> Result<(), String> {
    let abs = target(lib, path)?;
    let now = fs::read(&abs).map_err(|e| format!("can't be read: {e}"))?;
    if fsutil::version(&now) != file.after {
        return Err("it was changed after that, so it is left as it is (the version history has the earlier content)".into());
    }
    writable(&abs)?;
    lib.keeper
        .force(path, &now, why)
        .map_err(|u| format!("the version history can't keep its content: {}", u.reason()))?;
    write(&abs, &now, &file.before, &file.after)?;
    Ok(())
}

/// Undo one entry. What could not be undone stays in it; the `Err` says why.
fn undo_entry(lib: &Lib, entry: &mut UndoEntry, why: &str) -> (u32, Result<(), String>) {
    // Decided before the text goes back, which changes the tags that come from it.
    let there = present(lib, &entry.path);
    let (ready, gone): (Vec<UndoTag>, Vec<UndoTag>) =
        std::mem::take(&mut entry.tags).into_iter().partition(|t| there && still_renamed(lib, &entry.path, t));
    let mut count = 0;
    if let Some(file) = &entry.file {
        if let Err(mut e) = undo_file(lib, &entry.path, file, why) {
            entry.tags = ready.into_iter().chain(gone).collect();
            if !entry.tags.is_empty() {
                e.push_str("; its stored tags were left too");
            }
            return (0, Err(e));
        }
        count = file.count;
    }
    let written = entry.file.take().is_some();
    if written {
        refresh(lib, &entry.path, true);
    }
    if let Err(e) = restore_stored(lib, &entry.path, &ready) {
        entry.tags = ready.into_iter().chain(gone).collect();
        return (count, Err(e));
    }
    count += ready.len() as u32;
    if !ready.is_empty() {
        refresh(lib, &entry.path, false);
    }
    if gone.is_empty() {
        return (count, Ok(()));
    }
    let names: Vec<String> = gone.iter().map(|t| format!("#{}", t.new)).collect();
    entry.tags = gone;
    let reason = if there {
        format!("the stored tag {} was removed or changed after that, so it is left as it is", names.join(", "))
    } else {
        format!("it is no longer there (renamed, moved or deleted): the stored tag {} is left as it is", names.join(", "))
    };
    (count, Err(if written { format!("its text was put back, but {reason}") } else { reason }))
}

/// Undo what `record` holds. What could not be undone stays in it.
pub fn undo(record: &mut Record, libs: &[Lib], unsaved: &HashSet<PathBuf>) -> BulkReport {
    let mut report = BulkReport::default();
    let mut left = Vec::new();
    let mut tagged = Vec::new();
    for mut entry in std::mem::take(&mut record.entries).into_iter().rev() {
        let had_tags = !entry.tags.is_empty();
        let (count, result) = match libs.iter().find(|l| l.root == entry.root) {
            None => (0, Err("its library is not open".to_string())),
            Some(lib) if unsaved.contains(&lib.dir.join(&entry.path)) => (0, Err(UNSAVED.to_string())),
            Some(lib) => undo_entry(lib, &mut entry, record.why),
        };
        if had_tags {
            tagged.push((entry.root, entry.path.clone()));
        }
        if count > 0 {
            report.changed.push(BulkDone { root: entry.root, path: entry.path.clone(), count });
        }
        if let Err(reason) = result {
            report.skipped.push(skip(entry.root, &entry.path, reason));
            left.push(entry);
        }
    }
    refresh_tagged(libs, &tagged);
    mirror(libs, &tagged.iter().map(|t| t.0).collect(), &mut report.notes);
    resolve_links(libs, &report.changed.iter().map(|c| c.root).collect());
    left.reverse();
    report.changed.reverse();
    record.entries = left;
    report.can_undo = !record.is_empty();
    report
}

// ------------------------------------------------------------------ commands

/// The libraries a bulk change looks into (`root` or all), and a line for each it can't.
fn libs(state: &AppState, root: Option<u32>) -> Result<(Vec<Lib>, Vec<BulkSkip>), String> {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for r in state.roots().into_iter().filter(|r| root.is_none_or(|id| id == r.id)) {
        if remote::is_remote(&r.path) {
            skipped.push(skip(r.id, "", format!("“{}” is opened over SSH: bulk changes are not available there", r.name)));
            continue;
        }
        let Ok(dir) = Path::new(&r.path).canonicalize() else {
            skipped.push(skip(r.id, "", format!("the folder of “{}” can't be opened", r.name)));
            continue;
        };
        out.push(Lib { root: r.id, dir, keeper: commands::keeper(state, r.id)?, db: state.db(r.id).ok() });
    }
    Ok((out, skipped))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| format!("Background task failed: {e}"))?
}

#[tauri::command]
pub async fn bulk_preview(app: AppHandle, op: BulkOp, root: Option<u32>) -> Result<BulkPreview, String> {
    blocking(move || {
        let (libs, skipped) = libs(&app.state::<AppState>(), root)?;
        let mut out = preview(&op, &libs)?;
        out.skipped.splice(0..0, skipped);
        note_unsaved(&normalised(&op), &libs, &unsaved::paths(&app), &mut out.notes);
        Ok(out)
    })
    .await
}

#[tauri::command]
pub async fn bulk_apply(app: AppHandle, op: BulkOp, picks: Vec<BulkPick>) -> Result<BulkReport, String> {
    blocking(move || {
        let bulk = app.state::<BulkState>();
        let mut last = lock(&bulk.undo);
        let (libs, _) = libs(&app.state::<AppState>(), None)?;
        let (mut report, record) = apply(&op, &libs, &picks, &unsaved::paths(&app))?;
        // A run that changed nothing leaves the earlier Undo in place.
        if !record.is_empty() {
            *last = record;
        }
        report.can_undo = !last.is_empty() && !report.changed.is_empty();
        for lib in &libs {
            commands::tell_history(&app, &lib.keeper);
        }
        Ok(report)
    })
    .await
}

/// What `bulk_undo` would undo, if there is anything.
#[tauri::command]
pub async fn bulk_undo_label(app: AppHandle) -> Result<Option<String>, String> {
    blocking(move || {
        let bulk = app.state::<BulkState>();
        let last = lock(&bulk.undo);
        Ok((!last.is_empty()).then(|| last.label.clone()))
    })
    .await
}

#[tauri::command]
pub async fn bulk_undo(app: AppHandle) -> Result<BulkReport, String> {
    blocking(move || {
        let bulk = app.state::<BulkState>();
        let mut last = lock(&bulk.undo);
        if last.is_empty() {
            return Err("There is nothing to undo".into());
        }
        let (libs, _) = libs(&app.state::<AppState>(), None)?;
        let report = undo(&mut last, &libs, &unsaved::paths(&app));
        for lib in &libs {
            commands::tell_history(&app, &lib.keeper);
        }
        Ok(report)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;
    use crate::history::testing::Kept;

    struct Case {
        dir: PathBuf,
        kept: Kept,
        db: Db,
    }

    impl Drop for Case {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    impl Case {
        fn new(files: &[(&str, &[u8])]) -> Case {
            let dir = temp_dir("bulk").canonicalize().unwrap();
            for (rel, data) in files {
                let path = dir.join(rel);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, data).unwrap();
            }
            let kept = Kept::new(&dir);
            let db = std::sync::Arc::new(Mutex::new(rusqlite::Connection::open_in_memory().unwrap()));
            crate::db::init_schema(&db.lock().unwrap()).unwrap();
            Case { dir, kept, db }
        }

        fn libs_with(&self, keeper: Keeper) -> Vec<Lib> {
            vec![Lib { root: 1, dir: self.dir.clone(), keeper, db: Some(self.db.clone()) }]
        }

        fn libs(&self) -> Vec<Lib> {
            self.libs_with(self.kept.next_command())
        }

        fn read(&self, rel: &str) -> Vec<u8> {
            fs::read(self.dir.join(rel)).unwrap()
        }

        fn preview(&self, op: &BulkOp) -> BulkPreview {
            preview(op, &self.libs()).unwrap()
        }

        fn apply(&self, op: &BulkOp, picks: &[BulkPick]) -> (BulkReport, Record) {
            apply(op, &self.libs(), picks, &HashSet::new()).unwrap()
        }

        fn undo(&self, record: &mut Record) -> BulkReport {
            undo(record, &self.libs(), &HashSet::new())
        }
    }

    fn replace(find: &str, with: &str) -> BulkOp {
        BulkOp::Replace { find: find.into(), with: with.into(), match_case: false, whole_word: false }
    }

    /// Everything ticked.
    fn picks(p: &BulkPreview) -> Vec<BulkPick> {
        p.files
            .iter()
            .map(|f| BulkPick {
                root: f.root,
                path: f.path.clone(),
                version: f.version.clone(),
                ranges: f.matches.iter().map(|m| (m.start, m.end)).collect(),
                stored: f.stored.clone(),
            })
            .collect()
    }

    fn reasons(r: &BulkReport) -> String {
        r.skipped.iter().map(|s| format!("{}: {}", s.path, s.reason)).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn replaces_exactly_and_undo_restores_the_bytes() {
        let crlf: &[u8] = "\u{feff}one Cat\r\nİ cat $1\r\nlast cat".as_bytes();
        let c = Case::new(&[("a.md", crlf), ("sub/b.tex", b"cat\n"), ("c.json", b"{\"cat\":1}"), ("d.pdf", b"cat"), (".hidden/e.md", b"cat")]);
        let op = replace("cat", "$1 dog");
        let p = c.preview(&op);
        assert_eq!(p.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["a.md", "c.json", "sub/b.tex"]);
        assert_eq!(p.files[0].matches.iter().map(|m| m.line).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!((p.files[0].matches[0].before.as_str(), p.files[0].matches[0].after.as_str()), ("one ", ""));
        let (report, mut record) = c.apply(&op, &picks(&p));
        assert_eq!((report.changed.len(), report.skipped.len()), (3, 0), "{}", reasons(&report));
        assert_eq!(c.read("a.md"), "\u{feff}one $1 dog\r\nİ $1 dog $1\r\nlast $1 dog".as_bytes());
        assert_eq!(c.read("d.pdf"), b"cat");
        assert_eq!(c.kept.of("a.md"), [crlf.to_vec()]);
        let undone = c.undo(&mut record);
        assert_eq!((undone.changed.len(), undone.skipped.len()), (3, 0), "{}", reasons(&undone));
        assert!(!undone.can_undo && record.is_empty());
        assert_eq!(c.read("a.md"), crlf);
        assert_eq!(c.read("sub/b.tex"), b"cat\n");
        assert_eq!(c.kept.reasons("a.md"), ["replace-undo", "replace"]);
    }

    #[test]
    fn only_ticked_matches_change_and_made_up_ranges_are_refused() {
        let c = Case::new(&[("a.md", b"cat cat cat"), ("b.md", b"cat")]);
        let op = replace("cat", "dog");
        let p = c.preview(&op);
        let mut chosen = picks(&p);
        chosen[0].ranges.remove(1);
        chosen[1].ranges = vec![(1, 3)];
        let (report, _) = c.apply(&op, &chosen);
        assert_eq!(c.read("a.md"), b"dog cat dog");
        assert_eq!(c.read("b.md"), b"cat");
        assert!(reasons(&report).contains("b.md: the file no longer matches"), "{}", reasons(&report));
    }

    #[test]
    fn a_file_changed_since_the_preview_is_left_alone() {
        let c = Case::new(&[("a.md", b"cat"), ("b.md", b"cat")]);
        let op = replace("cat", "dog");
        let p = c.preview(&op);
        fs::write(c.dir.join("a.md"), "cat and more").unwrap();
        let (report, _) = c.apply(&op, &picks(&p));
        assert_eq!(c.read("a.md"), b"cat and more");
        assert_eq!(c.read("b.md"), b"dog");
        assert!(reasons(&report).contains("a.md: it changed since the preview"));
        assert!(c.kept.of("a.md").is_empty());
    }

    #[test]
    fn nothing_is_written_that_the_history_could_not_keep() {
        let big = format!("cat {}", "x".repeat(100));
        let c = Case::new(&[("a.md", big.as_bytes()), ("b.md", b"cat")]);
        let op = replace("cat", "dog");
        let p = c.preview(&op);
        // Too large for the history: only that file.
        let (report, _) = apply(&op, &c.libs_with(c.kept.limited(50)), &picks(&p), &HashSet::new()).unwrap();
        assert_eq!(c.read("a.md"), big.as_bytes());
        assert_eq!(c.read("b.md"), b"dog");
        assert!(reasons(&report).contains("a.md: the version history can't keep"), "{}", reasons(&report));
        // The store itself broken: nothing at all.
        let c = Case::new(&[("a.md", b"cat"), ("b.md", b"cat")]);
        let broken = Kept::broken(&c.dir);
        let p = c.preview(&op);
        let (report, record) = apply(&op, &c.libs_with(broken.next_command()), &picks(&p), &HashSet::new()).unwrap();
        assert_eq!((c.read("a.md"), c.read("b.md")), (b"cat".to_vec(), b"cat".to_vec()));
        assert_eq!(report.skipped.len(), 2);
        assert!(record.is_empty() && !report.can_undo);
    }

    #[cfg(unix)]
    #[test]
    fn an_unwritable_file_in_the_middle_is_reported_and_undo_covers_the_others() {
        use std::os::unix::fs::PermissionsExt;
        let c = Case::new(&[("a.md", b"cat"), ("m/b.md", b"cat"), ("r.md", b"cat"), ("z.md", b"cat")]);
        let op = replace("cat", "dog");
        let p = c.preview(&op);
        let mode = |rel: &str, m: u32| fs::set_permissions(c.dir.join(rel), fs::Permissions::from_mode(m)).unwrap();
        mode("m", 0o555);
        mode("r.md", 0o444);
        let can_write_anyway = fs::write(c.dir.join("m/probe"), "").is_ok(); // root
        let (report, mut record) = c.apply(&op, &picks(&p));
        mode("m", 0o755);
        if !can_write_anyway {
            assert_eq!(c.read("m/b.md"), b"cat");
            assert!(reasons(&report).contains("m/b.md: its folder can't be written"), "{}", reasons(&report));
        }
        assert_eq!(c.read("r.md"), b"cat");
        assert!(reasons(&report).contains("r.md: the file is read-only"));
        assert_eq!((c.read("a.md"), c.read("z.md")), (b"dog".to_vec(), b"dog".to_vec()));
        assert_eq!(c.undo(&mut record).skipped.len(), 0);
        assert_eq!((c.read("a.md"), c.read("z.md")), (b"cat".to_vec(), b"cat".to_vec()));
    }

    #[test]
    fn undo_leaves_a_later_edit_alone_and_says_so() {
        let c = Case::new(&[("a.md", b"cat"), ("b.md", b"cat"), ("gone.md", b"cat")]);
        let op = replace("cat", "dog");
        let p = c.preview(&op);
        let (_, mut record) = c.apply(&op, &picks(&p));
        fs::write(c.dir.join("a.md"), "dog, edited").unwrap();
        fs::remove_file(c.dir.join("gone.md")).unwrap();
        let report = c.undo(&mut record);
        assert_eq!(c.read("a.md"), b"dog, edited");
        assert_eq!(c.read("b.md"), b"cat");
        assert!(!c.dir.join("gone.md").exists(), "undo never creates a file");
        assert_eq!((report.changed.len(), report.skipped.len()), (1, 2), "{}", reasons(&report));
        assert!(report.can_undo);
    }

    #[test]
    fn unsaved_files_are_left_alone_by_apply_and_undo() {
        let c = Case::new(&[("a.md", b"cat")]);
        let op = replace("cat", "dog");
        let p = c.preview(&op);
        let unsaved = HashSet::from([c.dir.join("a.md")]);
        let (report, _) = apply(&op, &c.libs(), &picks(&p), &unsaved).unwrap();
        assert_eq!(c.read("a.md"), b"cat");
        assert!(reasons(&report).contains("unsaved"));
        let (_, mut record) = c.apply(&op, &picks(&p));
        assert!(undo(&mut record, &c.libs(), &unsaved).can_undo);
        assert_eq!(c.read("a.md"), b"dog");
    }

    #[test]
    fn a_file_in_two_libraries_is_listed_once() {
        let c = Case::new(&[("sub/a.md", b"cat")]);
        let mut libs = c.libs();
        libs.push(Lib { root: 2, dir: c.dir.join("sub"), keeper: c.kept.next_command(), db: None });
        assert_eq!(preview(&replace("cat", "dog"), &libs).unwrap().files.len(), 1);
    }

    #[test]
    fn what_is_not_searched_or_not_listed_is_said() {
        let many = "cat\n".repeat(MAX_SHOWN_PER_FILE + 7);
        let c = Case::new(&[("latin.txt", b"caf\xe9 cat"), ("many.md", many.as_bytes()), ("n.notes.md", b"cat")]);
        fs::File::create(c.dir.join("huge.md")).unwrap().set_len(MAX_FILE_BYTES + 1).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("many.md", c.dir.join("link.md")).unwrap();
        let p = c.preview(&replace("cat", "dog"));
        let skipped: Vec<&str> = p.skipped.iter().map(|s| s.path.as_str()).collect();
        assert!(skipped.contains(&"latin.txt") && skipped.contains(&"huge.md"), "{skipped:?}");
        #[cfg(unix)]
        assert!(skipped.contains(&"link.md"));
        let listed = p.files.iter().find(|f| f.path == "many.md").unwrap();
        assert_eq!((listed.matches.len(), listed.hidden), (MAX_SHOWN_PER_FILE, 7));
        assert!(p.notes[0].contains("7 more matches"));
        let (_, _) = c.apply(&replace("cat", "dog"), &picks(&p));
        assert_eq!(String::from_utf8(c.read("many.md")).unwrap().matches("cat").count(), 7);
    }

    #[test]
    fn an_empty_search_and_an_unchanged_replacement_do_nothing() {
        let c = Case::new(&[("a.md", b"cat")]);
        assert!(preview(&replace("", "x"), &c.libs()).is_err());
        let op = BulkOp::Replace { find: "cat".into(), with: "cat".into(), match_case: true, whole_word: false };
        let p = c.preview(&op);
        let (report, record) = c.apply(&op, &picks(&p));
        assert!(record.is_empty() && report.changed.is_empty());
    }

    fn tag(old: &str, new: &str) -> BulkOp {
        BulkOp::Tag { old: old.into(), new: new.into() }
    }

    fn stored(c: &Case, path: &str) -> Vec<String> {
        crate::db::get_tags(&c.db.lock().unwrap(), path).unwrap()
    }

    fn set_stored(c: &Case, path: &str, tags: &[&str]) {
        let tags: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
        crate::db::set_tags(&c.db.lock().unwrap(), path, &tags).unwrap();
    }

    #[test]
    fn a_tag_is_renamed_in_files_and_stored_tags_and_undo_restores_both() {
        let a: &[u8] = b"---\ntags: [Work, job]\n---\n#work `#work` #work/x [#work](u)\n";
        let c = Case::new(&[("a.md", a), ("b.txt", b"#work"), ("p.pdf", b"")]);
        set_stored(&c, "p.pdf", &["work", "keep"]);
        set_stored(&c, "a.md", &["work/y"]);
        let op = tag("#Work", "job");
        let p = c.preview(&op);
        assert_eq!(p.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["a.md", "p.pdf"]);
        assert!(p.notes.iter().any(|n| n.contains("in code")), "{:?}", p.notes);
        assert_eq!(p.files[0].stored, ["work/y"]);
        let (report, mut record) = c.apply(&op, &picks(&p));
        assert!(report.skipped.is_empty(), "{}", reasons(&report));
        assert_eq!(c.read("a.md"), b"---\ntags: [job]\n---\n#job `#work` #job/x [#work](u)\n");
        assert_eq!(c.read("b.txt"), b"#work");
        assert_eq!(stored(&c, "p.pdf"), ["job", "keep"]);
        // The one in link text stays, so the file still has the old tag.
        assert_eq!(stored(&c, "a.md"), ["job", "job/x", "job/y", "work"]);
        assert!(fs::read_to_string(c.dir.join(".notedeck/meta.json")).unwrap().contains("job/y"));
        assert_eq!(c.kept.reasons("a.md"), ["tag-rename"]);

        // Added after the rename: Undo keeps it.
        set_stored(&c, "p.pdf", &["job", "keep", "later"]);
        let undone = c.undo(&mut record);
        assert!(undone.skipped.is_empty(), "{}", reasons(&undone));
        assert_eq!(c.read("a.md"), a);
        assert_eq!(stored(&c, "p.pdf"), ["keep", "later", "work"]);
        assert_eq!(stored(&c, "a.md"), ["job", "work", "work/x", "work/y"]);
    }

    #[test]
    fn a_merged_stored_tag_is_there_once_and_stays_after_undo() {
        let c = Case::new(&[("p.pdf", b"")]);
        set_stored(&c, "p.pdf", &["old", "new"]);
        let op = tag("old", "new");
        let p = c.preview(&op);
        assert!(p.notes[0].contains("merged"));
        let (_, mut record) = c.apply(&op, &picks(&p));
        assert_eq!(stored(&c, "p.pdf"), ["new"]);
        c.undo(&mut record);
        assert_eq!(stored(&c, "p.pdf"), ["new", "old"]);
    }

    #[test]
    fn a_tag_from_the_text_is_not_turned_into_a_stored_one() {
        let c = Case::new(&[("a.md", b"#job")]);
        set_stored(&c, "a.md", &["work"]);
        crate::db::set_inline_tags(&c.db.lock().unwrap(), "a.md", &["job".to_string()]).unwrap();
        let rows = |c: &Case| -> Vec<(String, String)> {
            let conn = c.db.lock().unwrap();
            let mut stmt = conn.prepare("SELECT tag, source FROM tags ORDER BY tag").unwrap();
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            rows.map(Result::unwrap).collect()
        };
        let op = tag("work", "job");
        let p = c.preview(&op);
        assert_eq!((p.files[0].stored.len(), p.files[0].matches.len()), (1, 0));
        let (_, mut record) = c.apply(&op, &picks(&p));
        assert_eq!(rows(&c), [("job".to_string(), "inline".to_string())]);
        c.undo(&mut record);
        assert_eq!(rows(&c), [("job".to_string(), "inline".to_string()), ("work".to_string(), "manual".to_string())]);
    }

    #[test]
    fn a_tag_file_that_changed_keeps_its_stored_tags_too() {
        let c = Case::new(&[("a.md", b"#old")]);
        set_stored(&c, "a.md", &["old/s"]);
        let op = tag("old", "new");
        let p = c.preview(&op);
        fs::write(c.dir.join("a.md"), "#old again").unwrap();
        let (report, record) = c.apply(&op, &picks(&p));
        assert_eq!(c.read("a.md"), b"#old again");
        assert_eq!(stored(&c, "a.md"), ["old/s"]);
        assert!(record.is_empty() && report.skipped.len() == 1);
        assert!(preview(&tag("old", "bad name"), &c.libs()).is_err());
    }

    #[test]
    fn a_tag_renamed_under_itself_keeps_every_stored_tag() {
        let c = Case::new(&[("p.pdf", b"")]);
        set_stored(&c, "p.pdf", &["work", "work/old"]);
        let op = tag("work", "work/old");
        let (_, mut record) = c.apply(&op, &picks(&c.preview(&op)));
        assert_eq!(stored(&c, "p.pdf"), ["work/old", "work/old/old"]);
        c.undo(&mut record);
        assert_eq!(stored(&c, "p.pdf"), ["work", "work/old"]);
    }

    fn rows(c: &Case, path: &str) -> Vec<(String, String)> {
        let conn = c.db.lock().unwrap();
        let mut stmt = conn.prepare("SELECT tag, source FROM tags WHERE path = ?1 ORDER BY tag").unwrap();
        let rows = stmt.query_map([path], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn row(tag: &str, source: &str) -> (String, String) {
        (tag.to_string(), source.to_string())
    }

    fn from_text(c: &Case, path: &str, tags: &[&str]) {
        let tags: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
        crate::db::set_inline_tags(&c.db.lock().unwrap(), path, &tags).unwrap();
    }

    #[test]
    fn a_tag_renamed_under_itself_with_text_and_stored_tags() {
        let c = Case::new(&[("a.md", b"---\ntags: [work, work/old]\n---\n#work/old")]);
        set_stored(&c, "a.md", &["work", "work/x"]);
        from_text(&c, "a.md", &["work", "work/old"]);
        let before = rows(&c, "a.md");
        let op = tag("work", "work/old");
        let (report, mut record) = c.apply(&op, &picks(&c.preview(&op)));
        assert!(report.skipped.is_empty(), "{}", reasons(&report));
        assert_eq!(c.read("a.md"), b"---\ntags: [work/old, work/old/old]\n---\n#work/old/old");
        assert_eq!(rows(&c, "a.md"), [row("work/old", "inline"), row("work/old/old", "inline"), row("work/old/x", "manual")]);
        c.undo(&mut record);
        assert_eq!(rows(&c, "a.md"), before);
    }

    fn meta(c: &Case) -> String {
        fs::read_to_string(c.dir.join(".notedeck/meta.json")).unwrap()
    }

    #[test]
    fn undo_leaves_the_tags_of_a_file_that_moved_or_went() {
        let c = Case::new(&[("p.pdf", b""), ("d.pdf", b"")]);
        set_stored(&c, "p.pdf", &["work"]);
        set_stored(&c, "d.pdf", &["work"]);
        let op = tag("work", "job");
        let (_, mut record) = c.apply(&op, &picks(&c.preview(&op)));
        fs::rename(c.dir.join("p.pdf"), c.dir.join("q.pdf")).unwrap();
        crate::db::rename_path(&mut c.db.lock().unwrap(), "p.pdf", "q.pdf").unwrap();
        fs::remove_file(c.dir.join("d.pdf")).unwrap();
        let report = c.undo(&mut record);
        assert_eq!((report.changed.len(), report.skipped.len()), (0, 2), "{}", reasons(&report));
        assert!(stored(&c, "p.pdf").is_empty(), "no row for the old path");
        assert_eq!(stored(&c, "q.pdf"), ["job"]);
        assert!(!meta(&c).contains("p.pdf"));
    }

    #[test]
    fn undo_leaves_a_tag_the_user_has_removed_since() {
        let c = Case::new(&[("p.pdf", b""), ("m.pdf", b""), ("a.md", b"#job")]);
        set_stored(&c, "p.pdf", &["work"]);
        set_stored(&c, "m.pdf", &["work", "job"]);
        set_stored(&c, "a.md", &["work"]);
        from_text(&c, "a.md", &["job"]);
        let op = tag("work", "job");
        let p = c.preview(&op);
        // Only the stored tags.
        let chosen: Vec<BulkPick> = picks(&p).into_iter().map(|p| BulkPick { ranges: Vec::new(), ..p }).collect();
        let (_, mut record) = c.apply(&op, &chosen);
        set_stored(&c, "p.pdf", &[]);
        set_stored(&c, "m.pdf", &[]);
        fs::write(c.dir.join("a.md"), "no tag").unwrap();
        from_text(&c, "a.md", &[]);
        let report = c.undo(&mut record);
        assert_eq!((report.changed.len(), report.skipped.len()), (0, 3), "{}", reasons(&report));
        for f in ["p.pdf", "m.pdf", "a.md"] {
            assert!(stored(&c, f).is_empty(), "{f}");
        }
    }

    #[test]
    fn undo_says_which_part_of_a_file_it_could_not_put_back() {
        let c = Case::new(&[("a.md", b"#work")]);
        set_stored(&c, "a.md", &["work/s"]);
        let op = tag("work", "job");
        let (_, mut record) = c.apply(&op, &picks(&c.preview(&op)));
        set_stored(&c, "a.md", &[]);
        let report = c.undo(&mut record);
        assert_eq!(c.read("a.md"), b"#work");
        assert_eq!(report.changed, [BulkDone { root: 1, path: "a.md".into(), count: 1 }]);
        assert!(reasons(&report).contains("stored tag"), "{}", reasons(&report));
        assert_eq!(stored(&c, "a.md"), ["work"], "from the text");
    }

    #[test]
    fn undo_of_a_tag_rename_is_labelled_as_one() {
        let c = Case::new(&[("a.md", b"#work")]);
        let op = tag("work", "job");
        let (_, mut record) = c.apply(&op, &picks(&c.preview(&op)));
        c.undo(&mut record);
        assert_eq!(c.kept.reasons("a.md"), ["tag-undo", "tag-rename"]);
    }

    fn nested(c: &Case, stored_tags: &[&str]) -> (Vec<Lib>, Db) {
        let db: Db = std::sync::Arc::new(Mutex::new(rusqlite::Connection::open_in_memory().unwrap()));
        crate::db::init_schema(&db.lock().unwrap()).unwrap();
        let tags: Vec<String> = stored_tags.iter().map(|t| t.to_string()).collect();
        crate::db::set_tags(&db.lock().unwrap(), "a.md", &tags).unwrap();
        let mut libs = c.libs();
        libs.push(Lib { root: 2, dir: c.dir.join("sub"), keeper: c.kept.next_command(), db: Some(db.clone()) });
        (libs, db)
    }

    #[test]
    fn an_inner_librarys_stored_tags_are_listed() {
        let c = Case::new(&[("sub/a.md", b"#work")]);
        let (libs, db) = nested(&c, &["work/in"]);
        let op = tag("work", "job");
        let p = preview(&op, &libs).unwrap();
        assert_eq!(p.files.len(), 2);
        assert_eq!((p.files[1].root, p.files[1].path.as_str(), p.files[1].matches.len()), (2, "a.md", 0));
        assert_eq!(p.files[1].stored, ["work/in"]);
        apply(&op, &libs, &picks(&p), &HashSet::new()).unwrap();
        assert!(crate::db::get_tags(&db.lock().unwrap(), "a.md").unwrap().contains(&"job/in".to_string()));
        // The text can't be changed: the stored tags stay with it.
        let c = Case::new(&[("sub/a.md", b"#work \xe9")]);
        let (libs, _) = nested(&c, &["work/in"]);
        assert!(preview(&op, &libs).unwrap().files.is_empty());
        // It changed after the preview: the same.
        let c = Case::new(&[("sub/a.md", b"#work")]);
        let (libs, db) = nested(&c, &["work/in"]);
        let p = preview(&op, &libs).unwrap();
        fs::write(c.dir.join("sub/a.md"), "#work edited").unwrap();
        apply(&op, &libs, &picks(&p), &HashSet::new()).unwrap();
        assert_eq!(crate::db::get_tags(&db.lock().unwrap(), "a.md").unwrap(), ["work/in"]);
    }

    #[test]
    fn a_preview_says_which_files_have_unsaved_text() {
        let c = Case::new(&[("sub/a.md", b"cat"), ("b.pdf", b"")]);
        let mut notes = Vec::new();
        let unsaved = HashSet::from([c.dir.join("sub/a.md"), c.dir.join("b.pdf"), PathBuf::from("/elsewhere/x.md")]);
        note_unsaved(&replace("cat", "dog"), &c.libs(), &unsaved, &mut notes);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with("“sub/a.md” has unsaved text"));
    }

    #[test]
    fn the_undo_record_says_what_it_undoes() {
        let c = Case::new(&[("a.md", b"cat #work")]);
        let op = replace("cat", &"d".repeat(40));
        let (_, record) = c.apply(&op, &picks(&c.preview(&op)));
        assert_eq!(record.label, format!("replace “cat” with “{}\u{2026}”", "d".repeat(30)));
        let op = tag("#Work", "job");
        let (_, record) = c.apply(&op, &picks(&c.preview(&op)));
        assert_eq!(record.label, "rename tag #work to #job");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_listed_as_not_searched() {
        let c = Case::new(&[("real/a.md", b"cat")]);
        std::os::unix::fs::symlink("real", c.dir.join("linked")).unwrap();
        let p = c.preview(&replace("cat", "dog"));
        assert!(p.skipped.iter().any(|s| s.path == "linked"), "{:?}", p.skipped);
    }
}
