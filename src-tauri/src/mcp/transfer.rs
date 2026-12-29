//! Tools that copy files and folders, and move them to another library.
//!
//! A copy takes only what the client may see. A move takes everything or nothing, and what the
//! user attached to the files goes along as it does when they move them in the app.

use std::cell::Cell;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{json, Value};
use walkdir::WalkDir;

use super::defs::{def, file, library, Def, Does};
use super::files::{check_new, size_of};
use super::{args, closed, e, lock, At, Ctx, Level, Reply, R};
use crate::state::{safe_join, Loc};
use crate::{commands, daily, db, fsutil, keep, library as lib, mdlinks, meta_sync};

#[derive(Clone, Copy)]
struct Limits {
    files: usize,
    entries: usize,
    bytes: u64,
}

const COPY: Limits = Limits { files: 2000, entries: 5000, bytes: 500 * 1024 * 1024 };
/// A move on one disk copies nothing.
const MOVE: Limits = Limits { files: 20_000, entries: 25_000, bytes: u64::MAX };
/// Over SSH a file is held in memory.
const MAX_REMOTE: u64 = 100 * 1024 * 1024;

pub fn defs() -> Vec<Def> {
    let target = |d: &str| json!({ "type": "string", "description": d });
    let other = || {
        let mut l = library();
        l["description"] = "The library to put it in, number or name".into();
        l
    };
    vec![
        def("copy_entry", "Copy a file or folder", Does::Add, copy_entry,
            "Copy a file or folder, within a library or to another one. new_path is the full path of the copy and must not exist. Hidden files, tool folders, links and closed folders are not copied. Tags and notes about the files are only copied with with_details.",
            &["path", "new_path"], file(json!({
                "new_path": target("Path of the copy, name included"),
                "to_library": other(),
                "with_details": { "type": "boolean", "description": "Also copy tags, favorite, notes, highlights and properties (default false)" },
            }))),
        def("move_to_library", "Move to another library", Does::Change, move_to_library,
            "Move a file or folder to another library, with its tags, notes, highlights, properties, version history and Google task links. Links to it in other notes are not updated and break. To move or rename inside one library use move_entry.",
            &["path", "to_library", "new_path"], file(json!({
                "to_library": other(),
                "new_path": target("Path in that library, name included; it must not exist"),
            }))),
    ]
}

// ------------------------------------------------------------------ what there is

#[derive(PartialEq, Debug)]
struct Item {
    /// Below the source; empty for the source itself.
    sub: PathBuf,
    dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

/// Everything at `src` that `open` accepts, parents first, and whether something was left out.
fn plan(src: &Path, open: impl Fn(&Path) -> bool, sidecars: bool, limits: Limits) -> R<(Vec<Item>, bool)> {
    let left_out = Cell::new(false);
    let walker = WalkDir::new(src).follow_links(false).sort_by_file_name().into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        let name = entry.file_name().to_string_lossy();
        let kind = entry.file_type();
        // Not links, and not pipes or devices, which would never end.
        let ok = (kind.is_file() || kind.is_dir())
            && !lib::is_hidden(&name)
            && !(kind.is_dir() && lib::is_ignored_dir(&name.to_lowercase()))
            && open(entry.path());
        if !ok {
            left_out.set(true);
        }
        ok && (sidecars || !meta_sync::is_adjacent_sidecar(entry.path()))
    });
    let (mut out, mut files, mut bytes) = (Vec::new(), 0, 0u64);
    for entry in walker {
        let entry = entry.map_err(|err| format!("Not everything in the folder can be read, so nothing was done: {err}"))?;
        let meta = entry.metadata().map_err(e)?;
        if !meta.is_dir() {
            if !meta.is_file() {
                return Err("This is not a file or folder.".into());
            }
            files += 1;
            bytes = bytes.saturating_add(meta.len());
        }
        if files > limits.files || out.len() >= limits.entries || bytes > limits.bytes {
            return Err(format!(
                "Too much for one call (the limit is {} files and {} MB). Do it for smaller folders, or ask the user to do it in NoteDeck.",
                limits.files,
                limits.bytes / 1024 / 1024
            ));
        }
        out.push(Item {
            sub: entry.path().strip_prefix(src).map_err(e)?.to_path_buf(),
            dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified: if meta.is_dir() { None } else { meta.modified().ok() },
        });
    }
    Ok((out, left_out.get()))
}

fn under(base: &Path, sub: &Path) -> PathBuf {
    if sub.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(sub)
    }
}

// ------------------------------------------------------------------ making and unmaking

/// Make the folders `path` lies in, noting the new ones in `made`.
fn make_parents(path: &Path, made: &mut Vec<PathBuf>) -> io::Result<()> {
    let missing: Vec<&Path> = path.ancestors().skip(1).take_while(|p| p.symlink_metadata().is_err()).collect();
    for dir in missing.into_iter().rev() {
        fs::create_dir(dir)?;
        made.push(dir.to_path_buf());
    }
    Ok(())
}

/// Copy `items` from `src` to `dst`, never over anything. What was made is noted in `made`.
fn copy(items: &[Item], src: &Path, dst: &Path, made: &mut Vec<PathBuf>) -> R<()> {
    for item in items {
        let (from, to) = (under(src, &item.sub), under(dst, &item.sub));
        let done: io::Result<()> = (|| {
            if item.dir {
                fs::create_dir(&to)?;
                made.push(to.clone());
                return Ok(());
            }
            let source = fs::File::open(&from)?;
            let permissions = source.metadata()?.permissions();
            let mut target = fs::File::options().write(true).create_new(true).open(&to)?;
            made.push(to.clone());
            // A file that grows while it is read must not fill the disk.
            if io::copy(&mut source.take(item.size + 1), &mut target)? != item.size {
                return Err(io::Error::other("it changed while it was being copied"));
            }
            target.set_permissions(permissions)
        })();
        done.map_err(|err| {
            let name = if item.sub.as_os_str().is_empty() { src.file_name().map(PathBuf::from).unwrap_or_default() } else { item.sub.clone() };
            format!("\u{201c}{}\u{201d} could not be copied: {err}", name.display())
        })?;
    }
    Ok(())
}

/// Remove what a call made, newest first. Folders that someone else put something in stay.
fn unmake(made: &[PathBuf]) {
    for path in made.iter().rev() {
        if fs::remove_file(path).is_err() {
            let _ = fs::remove_dir(path);
        }
    }
}

fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut x, mut y) = ([0u8; 16 * 1024], [0u8; 16 * 1024]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(b.read(&mut y)? == 0);
        }
        match b.read_exact(&mut y[..n]) {
            Ok(()) if x[..n] == y[..n] => {}
            Ok(()) => return Ok(false),
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(err) => return Err(err),
        }
    }
}

/// Move to another disk: copy, check the copy, then remove the originals. `Ok(false)`: the copy
/// is complete, but not every original could be removed.
fn move_across(items: &[Item], src: &Path, dst: &Path, unchanged: impl Fn() -> bool, made: &mut Vec<PathBuf>) -> R<bool> {
    copy(items, src, dst, made)?;
    for item in items.iter().filter(|i| !i.dir) {
        if !same_bytes(&under(src, &item.sub), &under(dst, &item.sub)).map_err(e)? {
            return Err("The copy differs from the original, so nothing was moved. Try again.".into());
        }
    }
    if !unchanged() {
        return Err("The files changed while they were copied, so nothing was moved. Try again.".into());
    }
    let mut all = true;
    for item in items.iter().rev() {
        let from = under(src, &item.sub);
        // Only what was copied, one by one: anything new stays.
        let gone = if item.dir { fs::remove_dir(from) } else { fs::remove_file(from) };
        all &= gone.is_ok();
    }
    Ok(all)
}

// ------------------------------------------------------------------ checks

/// Refuse a path that differs from one that is there only in upper and lower case: other
/// systems, and links, take the two for one.
fn check_case(at: &At) -> R<()> {
    let Loc::Local(root) = &at.loc else { return Ok(()) };
    let mut dir = root.canonicalize().map_err(e)?;
    for name in at.rel.split('/') {
        let next = dir.join(name);
        if next.symlink_metadata().is_err() {
            let lower = name.to_lowercase();
            let clash = fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().to_lowercase() == lower);
            if clash {
                return Err(format!("There is already something like \u{201c}{name}\u{201d} that differs only in upper and lower case. Use its exact name for a folder, or choose another name."));
            }
            break;
        }
        dir = next;
    }
    Ok(())
}

/// The target of a copy or move: writable, new, and a name that can be made.
fn new_target(ctx: &Ctx, root: u32, path: &str) -> R<At> {
    let to = ctx.at_root(root, path, Level::Write)?;
    check_new(&to)?;
    if to.exists()? {
        return Err(format!("\u{201c}{}\u{201d} already exists. Choose another name.", to.rel));
    }
    check_case(&to)?;
    Ok(to)
}

/// What only a folder's target has to fulfil.
fn check_folder_target(ctx: &Ctx, from: &Path, to: &At, dst: &Path) -> R<()> {
    if dst.starts_with(from) {
        return Err("A folder can't be put into itself.".into());
    }
    if closed(Path::new(&to.rel), true) {
        return Err("A folder of this name would be a tool folder, which is not open to AI clients. Choose another name.".into());
    }
    // A library that is missing at the moment can have its place there.
    if ctx.places.iter().any(|p| p.dir.starts_with(dst)) {
        return Err("A library has its folder at this place. Choose another path.".into());
    }
    Ok(())
}

fn source(ctx: &Ctx, library: &Option<Value>, path: &str, need: Level) -> R<At> {
    let from = ctx.existing(library, path, need)?;
    if from.rel.is_empty() {
        return Err("Give the path of a file or folder, not the whole library.".into());
    }
    Ok(from)
}

/// Bring the index up to date with a new entry.
fn index(ctx: &Ctx, at: &At, folder: bool) {
    if folder {
        ctx.forget_refresh(at);
        ctx.refresh_index(at.root);
    } else {
        ctx.changed(at);
    }
}

// ------------------------------------------------------------------ copy

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyEntry {
    library: Option<Value>,
    path: String,
    new_path: String,
    to_library: Option<Value>,
    #[serde(default)]
    with_details: bool,
}

/// Copy what the user attached to the copied files. All of it, or none.
fn copy_details(ctx: &Ctx, from: &At, to: &At, copied: &HashSet<PathBuf>) -> R<()> {
    let items = {
        let db = ctx.state.db(from.root)?;
        let conn = lock(&db);
        keep::collect(&conn, &from.rel)?
    };
    let prefix = format!("{}/", from.rel);
    // Only of what was copied: the rest can be closed.
    let items: Vec<(String, keep::FileData)> = items
        .into_iter()
        // A copy starts without comments, as one made in the app does.
        .map(|(path, data)| (path, keep::FileData { comments: Vec::new(), ..data }))
        .filter_map(|(path, data)| {
            let sub = path.strip_prefix(&prefix).map(str::to_string);
            let sub = sub.or_else(|| (path == from.rel).then(String::new))?;
            copied.contains(Path::new(&sub)).then(|| match sub.is_empty() {
                true => (to.rel.clone(), data),
                false => (format!("{}/{sub}", to.rel), data),
            })
        })
        .collect();
    if items.is_empty() {
        return Ok(());
    }
    let meta_root = ctx.state.meta_root(to.root)?;
    let db = ctx.state.db(to.root)?;
    let mut conn = lock(&db);
    // Data left over from an earlier file of this name is not ours to remove.
    let fresh = keep::collect(&conn, &to.rel)?.is_empty();
    let put = (|| {
        for (path, data) in &items {
            keep::put(&mut conn, path, data)?;
            meta_sync::sync_file_sidecar(&meta_root, &conn, path, ctx.state.adjacent_for(to.root))?;
        }
        meta_sync::sync_meta_json(&meta_root, &conn)
    })();
    if put.is_err() && fresh {
        let _ = keep::remove(&conn, &meta_root, &to.rel, ctx.state.adjacent_for(to.root));
    }
    put
}

fn copy_entry(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: CopyEntry = args(v)?;
    let from = source(ctx, &a.library, &a.path, Level::Read)?;
    let to_root = match &a.to_library {
        None | Some(Value::Null) => from.root,
        some => ctx.library(some)?.id,
    };
    let to = new_target(ctx, to_root, &a.new_path)?;
    let folder = from.is_dir()?;
    let mut answer = json!({ "copied_to": to.rel, "library": to.root });
    let mut made = Vec::new();
    let mut copied = HashSet::from([PathBuf::new()]);
    match (&from.abs, &to.abs) {
        (Some(src), Some(dst)) => {
            if folder {
                check_folder_target(ctx, src, &to, dst)?;
            }
            let (items, left_out) = plan(src, |p| ctx.level_at(p) >= Level::Read, false, COPY)?;
            let done = make_parents(dst, &mut made).map_err(e).and_then(|_| copy(&items, src, dst, &mut made));
            if let Err(err) = done {
                unmake(&made);
                return Err(format!("{err}. Nothing was copied."));
            }
            answer["files"] = items.iter().filter(|i| !i.dir).count().into();
            if left_out {
                answer["left_out"] = "Hidden files, tool folders, links and whatever is closed to you were not copied.".into();
            }
            copied = items.into_iter().map(|i| i.sub).collect();
        }
        _ => {
            if folder {
                return Err("Folders can't be copied to or from a library opened over SSH. Copy the files one by one.".into());
            }
            if size_of(&from)? > MAX_REMOTE {
                return Err("The file is larger than 100 MB, too large to copy over SSH here.".into());
            }
            let bytes = from.loc.read(&from.rel)?;
            if !daily::create_new(&to.loc, &to.rel, &bytes)? {
                return Err(format!("\u{201c}{}\u{201d} already exists. Choose another name.", to.rel));
            }
            answer["files"] = 1.into();
        }
    }
    if a.with_details {
        if let Err(err) = copy_details(ctx, &from, &to, &copied) {
            if made.is_empty() {
                return Err(format!("It was copied, but its tags and notes were not: {err}"));
            }
            unmake(&made);
            return Err(format!("The tags and notes could not be copied, so nothing was copied: {err}"));
        }
        ctx.details_changed(to.root);
    }
    index(ctx, &to, folder);
    if !folder && size_of(&to)? <= 10 * 1024 * 1024 {
        answer["version"] = fsutil::version(&to.loc.read(&to.rel)?).into();
    }
    Ok(Reply::json(&answer))
}

// ------------------------------------------------------------------ move

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveToLibrary {
    library: Option<Value>,
    path: String,
    to_library: Value,
    new_path: String,
}

/// How many notes the client may see link to what is at `rel`, from outside of it.
fn links_to(ctx: &Ctx, root: u32, rel: &str) -> R<usize> {
    const PLACE: &str = "\u{1}moved";
    let dir = ctx.state.root_path(root)?;
    let prefix = format!("{rel}/");
    let inside = |p: &str| p == rel || p.starts_with(&prefix);
    let db = ctx.state.db(root)?;
    let (mut from, notes, companions) = {
        let conn = lock(&db);
        let mut stmt = conn
            .prepare("SELECT DISTINCT src_path FROM links WHERE dst_path = ?1 OR substr(dst_path, 1, ?2) = ?3")
            .map_err(e)?;
        let rows = stmt
            .query_map(rusqlite::params![rel, prefix.chars().count() as i64, prefix], |r| r.get::<_, String>(0))
            .map_err(e)?;
        let from: BTreeSet<String> = rows.collect::<Result<_, _>>().map_err(e)?;
        let mut stmt = conn.prepare("SELECT path, body FROM file_notes").map_err(e)?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(e)?;
        let companions: Vec<(String, String)> = rows.collect::<Result<_, _>>().map_err(e)?;
        (from, db::all_indexed_paths(&conn).map_err(e)?, companions)
    };
    // Ordinary Markdown links are not in the index: see which ones a move would change.
    let moved = mdlinks::Move { old: rel, new: PLACE, is_dir: dir.join(rel).is_dir() };
    let links = |text: &str, note: &str| moved.may_be_linked(text) && mdlinks::rewrite(text, note, &moved, &|p| p.starts_with(PLACE)).is_some();
    for note in notes.into_iter().filter(|p| db::is_markdown(p) && !inside(p)) {
        let Ok(file) = safe_join(&dir, &note) else { continue };
        if fs::metadata(&file).is_ok_and(|m| m.len() <= 10 * 1024 * 1024) && fs::read_to_string(&file).is_ok_and(|t| links(&t, &note)) {
            from.insert(note);
        }
    }
    from.extend(companions.into_iter().filter(|(path, body)| !inside(path) && links(body, path)).map(|(path, _)| path));
    Ok(from.iter().filter(|p| !inside(p) && ctx.visible(root, p)).count())
}

fn move_to_library(ctx: &Ctx, v: Value) -> R<Reply> {
    move_with(ctx, v, |from, to| fs::rename(from, to))
}

fn move_with(ctx: &Ctx, v: Value, rename: impl Fn(&Path, &Path) -> io::Result<()>) -> R<Reply> {
    let a: MoveToLibrary = args(v)?;
    let from = source(ctx, &a.library, &a.path, Level::Write)?;
    let to_root = ctx.library(&Some(a.to_library))?.id;
    if to_root == from.root {
        return Err("That is the same library. Use move_entry, which also updates links.".into());
    }
    if ctx.state.is_remote(from.root) || ctx.state.is_remote(to_root) {
        return Err("Moving to or from a library opened over SSH is not possible here. Copy the files with copy_entry, or ask the user to move them in NoteDeck.".into());
    }
    let to = new_target(ctx, to_root, &a.new_path)?;
    let (Some(src), Some(dst)) = (from.abs.clone(), to.abs.clone()) else { return Err("Not a local path.".into()) };
    if ctx.state.resolve_entry(from.root, &from.rel)?.is_symlink() {
        return Err("This is a link to another place. Ask the user to move it in NoteDeck.".into());
    }
    ctx.check_unsaved(&from)?;
    ctx.check_no_library_below(&from)?;
    let folder = from.is_dir()?;
    if folder {
        check_folder_target(ctx, &src, &to, &dst)?;
    }
    let walk = || plan(&src, |p| ctx.level_at(p) >= Level::Write, true, MOVE);
    let (items, left_out) = walk()?;
    if left_out {
        return Err("The folder holds hidden files, tool folders, links or things that are closed to you, so it is not moved. Move its files one by one, or ask the user to move it in NoteDeck.".into());
    }
    ctx.refresh_index(from.root);
    ctx.refresh_index(to.root);
    let broken = links_to(ctx, from.root, &from.rel)?;
    // Both are looked up while the files are still there.
    let data = commands::leaving_library(ctx.state, to.root, &src);
    let history = commands::history_source(ctx.state, to.root, &src);
    let keeper = ctx.keeper(to.root)?;

    let mut made = Vec::new();
    let mut notes = Vec::new();
    // Looking for links can take a while, and a rename replaces what is there.
    if dst.symlink_metadata().is_ok() {
        return Err(format!("\u{201c}{}\u{201d} already exists. Choose another name.", to.rel));
    }
    ctx.check_unsaved(&from)?;
    let done = make_parents(&dst, &mut made).map_err(e).and_then(|_| match rename(&src, &dst) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            move_across(&items, &src, &dst, || walk().is_ok_and(|(now, out)| now == items && !out), &mut made)
        }
        Err(err) => Err(format!("It could not be moved: {err}")),
    });
    match done {
        Ok(true) => {}
        Ok(false) => notes.push("It was copied to the new place, but not every original could be removed: check the old folder.".to_string()),
        Err(err) => {
            unmake(&made);
            return Err(format!("{err}. Nothing was moved."));
        }
    }
    if let Some((root, rel)) = history {
        keeper.moved_from(&root, &rel, &to.rel);
        if let Ok(new_root) = ctx.state.root_string(to.root) {
            crate::google::follow_moved(ctx.state, (&root, &rel), (&new_root, &to.rel));
        }
    }
    if let Err(err) = commands::enter_library(ctx.state, data, to.root, &to.rel) {
        notes.push(format!("The files were moved, but their tags and notes could not all follow: {err}. Tell the user."));
    }
    if let Some(abs) = &from.abs {
        ctx.sheets.invalidate(abs);
    }
    // The app's watcher does this itself.
    if !ctx.has_app() && !src.exists() {
        if let Ok(db) = ctx.state.db(from.root) {
            let _ = db::remove_index(&lock(&db), &from.rel);
        }
    }
    ctx.forget_refresh(&from);
    index(ctx, &to, folder);
    ctx.details_changed(from.root);
    ctx.details_changed(to.root);
    notes.extend(keeper.take_notice());
    let mut answer = json!({ "moved_to": to.rel, "library": to.root, "from_library": from.root });
    if broken > 0 {
        answer["notes_with_broken_links"] = broken.into();
        notes.push(format!("{broken} notes in the old library link to what was moved. These links are broken now: search for the old name to fix them."));
    }
    if !notes.is_empty() {
        answer["notes"] = notes.into();
    }
    Ok(Reply::json(&answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::Libs;
    use notedeck_types::McpAccess;

    /// Library 2 can be written too.
    fn two_writable(tag: &str) -> Libs {
        let l = Libs::new(tag);
        lock(&l.state.config).mcp_access = vec![McpAccess { root: 1, write: true }, McpAccess { root: 2, write: true }];
        l
    }

    fn copy_args(path: &str, new_path: &str) -> Value {
        json!({ "library": 1, "path": path, "new_path": new_path })
    }

    fn move_args(path: &str, new_path: &str) -> Value {
        json!({ "library": 1, "path": path, "to_library": 2, "new_path": new_path })
    }

    #[test]
    fn a_copy_takes_only_what_the_client_may_see() {
        let l = Libs::new("mcp-copy");
        l.write("one/f/a.md", "a");
        l.write("one/f/sub/b.md", "b");
        l.write("one/f/.secret", "s");
        l.write("one/f/node_modules/m.js", "m");
        let got = l.ok("copy_entry", copy_args("f", "new/g"));
        assert_eq!(got["files"], 2, "{got}");
        assert!(got["left_out"].is_string());
        assert_eq!(l.read("one/new/g/sub/b.md"), "b");
        assert!(!l.dir.join("one/new/g/.secret").exists() && !l.dir.join("one/new/g/node_modules").exists());
        // A folder with a closed library in it.
        l.write("one/private/p.md", "closed");
        lock(&l.state.config).mcp_access = vec![McpAccess { root: 1, write: true }, McpAccess { root: 2, write: true }];
        l.write("one/w/x.md", "x");
        let got = l.ok("copy_entry", json!({ "library": 1, "path": "w", "to_library": 2, "new_path": "w" }));
        assert!(got.get("left_out").is_none(), "{got}");
        assert_eq!(l.read("two/w/x.md"), "x");
        l.err("copy_entry", copy_args("private", "p2"));
        l.err("copy_entry", copy_args("private/p.md", "p.md"));
        l.err("copy_entry", copy_args("w/x.md", "private/x.md"));
    }

    #[test]
    fn a_closed_library_inside_a_copied_folder_stays_behind() {
        let l = Libs::new("mcp-copy-nested");
        l.write("one/f/a.md", "a");
        l.write("one/f/inner/s.md", "s");
        // A library inside the folder that isn't open.
        let path = l.dir.join("one/f/inner").to_string_lossy().into_owned();
        lock(&l.state.config).roots.push(notedeck_types::Root { id: 9, path, name: "9".into() });
        let got = l.ok("copy_entry", copy_args("f", "g"));
        assert!(got["left_out"].is_string() && !got.to_string().contains("inner"), "{got}");
        assert!(!l.dir.join("one/g/inner").exists());
    }

    #[test]
    fn copies_replace_nothing_and_keep_to_access() {
        let l = Libs::new("mcp-copy-refuse");
        l.write("one/a.md", "a");
        l.write("one/b.md", "b");
        l.write("one/f/x.md", "x");
        l.write("two/r.md", "r");
        for (from, to) in [("a.md", "b.md"), ("a.md", "a.md"), ("a.md", "B.md"), ("f", "f/sub"), ("f", "f/x/y"), ("f", "build"), ("a.md", "../x"), ("a.md", ".h"), ("missing", "c"), ("", "c")] {
            l.err("copy_entry", copy_args(from, to));
        }
        // Where case is ignored, F is the folder f and the copy goes there.
        if !l.dir.join("one/F").exists() {
            l.err("copy_entry", copy_args("a.md", "F/y.md"));
        }
        assert!(l.err("copy_entry", json!({ "library": 1, "path": "a.md", "to_library": 2, "new_path": "a.md" })).contains("reading only"));
        assert!(l.err("copy_entry", json!({ "library": 1, "path": "a.md", "to_library": 3, "new_path": "a.md" })).contains("no open library"));
        // Reading is enough for the source.
        l.ok("copy_entry", json!({ "library": 2, "path": "r.md", "to_library": 1, "new_path": "r.md" }));
        assert_eq!(l.read("one/b.md"), "b");
        assert!(!l.dir.join("one/f/sub").exists() && !l.dir.join("two/a.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn links_to_other_places_are_not_copied_or_moved() {
        let l = two_writable("mcp-copy-links");
        l.write("three/c.md", "closed");
        l.write("one/f/a.md", "a");
        std::os::unix::fs::symlink(l.dir.join("three/c.md"), l.dir.join("one/f/out.md")).unwrap();
        std::os::unix::fs::symlink(l.dir.join("three"), l.dir.join("one/away")).unwrap();
        let got = l.ok("copy_entry", copy_args("f", "g"));
        assert!(got["left_out"].is_string());
        assert!(l.dir.join("one/g/out.md").symlink_metadata().is_err());
        l.err("copy_entry", copy_args("f/out.md", "o.md"));
        l.err("copy_entry", copy_args("f/a.md", "away/a.md"));
        l.err("move_to_library", move_args("f/out.md", "o.md"));
        assert!(l.err("move_to_library", move_args("f", "f")).contains("links"));
        assert!(!l.dir.join("three/a.md").exists() && !l.dir.join("two/f").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_half_way_leaves_nothing_behind() {
        use std::os::unix::fs::PermissionsExt;
        let l = two_writable("mcp-copy-half");
        l.write("one/f/a.md", "a");
        l.write("one/f/sub/z.md", "z");
        let locked = l.dir.join("one/f/sub/z.md");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0)).unwrap();
        if fs::File::open(&locked).is_ok() {
            return; // root reads everything
        }
        assert!(l.err("copy_entry", copy_args("f", "deep/g")).contains("Nothing was copied"));
        assert!(!l.dir.join("one/deep").exists());
        // The same for a move to another disk.
        let other_disk = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
        let ctx = Ctx::new(&l.state, HashSet::new(), None);
        let err = move_with(&ctx, move_args("f", "deep/g"), other_disk).unwrap_err();
        assert!(err.contains("Nothing was moved"), "{err}");
        assert!(!l.dir.join("two/deep").exists() && l.dir.join("one/f/a.md").exists() && locked.exists());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_is_refused_without_harm() {
        use std::os::unix::fs::PermissionsExt;
        let l = two_writable("mcp-copy-ro");
        l.write("one/a.md", "a");
        fs::create_dir_all(l.dir.join("two/ro")).unwrap();
        fs::set_permissions(l.dir.join("two/ro"), fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(l.dir.join("two/ro/probe"), "").is_ok() {
            return;
        }
        l.err("copy_entry", json!({ "library": 1, "path": "a.md", "to_library": 2, "new_path": "ro/a.md" }));
        l.err("move_to_library", move_args("a.md", "ro/a.md"));
        assert_eq!(l.read("one/a.md"), "a");
        fs::set_permissions(l.dir.join("two/ro"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_limits_hold() {
        let l = Libs::new("mcp-copy-limits");
        l.write("one/f/a.md", "aaaa");
        l.write("one/f/b.md", "bbbb");
        let src = l.dir.join("one/f");
        for limits in [Limits { files: 1, ..COPY }, Limits { entries: 2, ..COPY }, Limits { bytes: 7, ..COPY }] {
            assert!(plan(&src, |_| true, false, limits).unwrap_err().contains("Too much"));
        }
        assert_eq!(plan(&src, |_| true, false, Limits { files: 2, entries: 3, bytes: 8 }).unwrap().0.len(), 3);
    }

    #[test]
    fn details_are_copied_only_when_asked() {
        let l = Libs::new("mcp-copy-details");
        l.write("one/f/a.pdf", "x");
        l.ok("update_file_info", json!({ "library": 1, "path": "f/a.pdf", "tags": ["exam"], "note": "Read it" }));
        l.ok("copy_entry", copy_args("f", "plain"));
        assert_eq!(l.ok("get_file_info", json!({ "library": 1, "path": "plain/a.pdf" }))["tags"], json!([]));
        l.ok("copy_entry", json!({ "library": 1, "path": "f", "new_path": "full", "with_details": true }));
        for path in ["full/a.pdf", "f/a.pdf"] {
            let info = l.ok("get_file_info", json!({ "library": 1, "path": path }));
            assert_eq!((&info["tags"], &info["note"]), (&json!(["exam"]), &json!("Read it")), "{path}");
        }
    }

    fn check_moved(l: &Libs) {
        let info = l.ok("get_file_info", json!({ "library": 2, "path": "in/g/a.md" }));
        assert_eq!(info["note"], "About a", "{info}");
        assert!(info["tags"].to_string().contains("kept"), "{info}");
        let versions = l.ok("list_versions", json!({ "library": 2, "path": "in/g/a.md" }));
        assert!(!versions["earlier_versions"].as_array().unwrap().is_empty(), "{versions}");
        assert!(!l.dir.join("one/f").exists());
        let db = l.state.db(1).unwrap();
        assert!(keep::collect(&lock(&db), "f").unwrap().is_empty());
    }

    fn prepare(l: &Libs) {
        let v = l.write("one/f/a.md", "one\n");
        l.ok("edit_file", json!({ "library": 1, "path": "f/a.md", "version": v, "edits": [{ "old_text": "one", "new_text": "two" }] }));
        l.ok("update_file_info", json!({ "library": 1, "path": "f/a.md", "tags": ["kept"], "note": "About a" }));
        l.write("one/wiki.md", "see [[a]]\n");
        l.write("one/plain.md", "see [it](f/a.md)\n");
        l.write("one/other.md", "nothing\n");
        l.write("one/private/closed.md", "[it](../f/a.md) [[a]]\n");
    }

    #[test]
    fn a_move_takes_details_and_history_along_and_counts_broken_links() {
        let l = two_writable("mcp-move");
        prepare(&l);
        let got = l.ok("move_to_library", move_args("f", "in/g"));
        assert_eq!(got["notes_with_broken_links"], 2, "{got}");
        assert!(!got.to_string().contains("closed"));
        assert_eq!(l.read("two/in/g/a.md"), "two\n");
        assert_eq!(l.read("one/plain.md"), "see [it](f/a.md)\n");
        check_moved(&l);
    }

    #[test]
    fn a_move_to_another_disk_does_the_same() {
        let l = two_writable("mcp-move-disk");
        prepare(&l);
        let ctx = Ctx::new(&l.state, HashSet::new(), None);
        let other_disk = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
        let got = move_with(&ctx, move_args("f", "in/g"), other_disk).unwrap();
        assert!(!got.error, "{got:?}");
        assert_eq!(l.read("two/in/g/a.md"), "two\n");
        check_moved(&l);
    }

    #[test]
    fn a_move_is_refused_whole() {
        let mut l = two_writable("mcp-move-refuse");
        l.write("one/a.md", "a");
        l.write("one/f/x.md", "x");
        l.write("one/f/.env", "secret");
        l.write("one/g/y.md", "y");
        l.write("one/private/p.md", "p");
        l.write("two/a.md", "theirs");
        l.write("two/Name.md", "n");
        assert!(l.err("move_to_library", move_args("a.md", "a.md")).contains("already exists"));
        // Where case is ignored, it is the same file.
        let refused = l.err("move_to_library", move_args("a.md", "name.md"));
        assert!(refused.contains("upper and lower") || refused.contains("already exists"), "{refused}");
        assert!(l.err("move_to_library", move_args("f", "f")).contains("hidden files"));
        assert!(l.err("move_to_library", move_args("private", "p")).contains("not open"));
        assert!(l.err("move_to_library", json!({ "library": 1, "path": "a.md", "to_library": 1, "new_path": "b.md" })).contains("move_entry"));
        l.err("move_to_library", json!({ "library": 1, "path": "a.md", "to_library": 3, "new_path": "a.md" }));
        l.err("move_to_library", json!({ "library": 1, "path": "a.md", "to_library": 4, "new_path": "a.md" }));
        l.err("move_to_library", move_args("", "x"));
        l.unsaved.insert(l.dir.join("one/g/y.md"));
        assert!(l.err("move_to_library", move_args("g", "g")).contains("unsaved"));
        l.unsaved.clear();
        // The other library is read only.
        lock(&l.state.config).mcp_access = vec![McpAccess { root: 1, write: true }, McpAccess { root: 2, write: false }];
        assert!(l.err("move_to_library", move_args("a.md", "new.md")).contains("reading only"));
        assert!(l.err("move_to_library", json!({ "library": 2, "path": "a.md", "to_library": 1, "new_path": "n.md" })).contains("reading only"));
        // A library inside the folder, also an open one as the target.
        lock(&l.state.config).mcp_access.push(McpAccess { root: 4, write: true });
        fs::create_dir_all(l.dir.join("one/box/deeper")).unwrap();
        assert!(l.err("move_to_library", json!({ "library": 1, "path": "private", "to_library": 4, "new_path": "in" })).contains("Another library"));
        assert_eq!(l.read("one/a.md"), "a");
        assert_eq!(l.read("two/a.md"), "theirs");
        assert!(l.dir.join("one/f/x.md").exists() && l.dir.join("one/g/y.md").exists());
    }
}
