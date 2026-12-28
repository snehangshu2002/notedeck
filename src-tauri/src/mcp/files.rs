//! Tools for looking at the libraries and for files and folders of any type.

use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{args, with_notice, At, Ctx, Level, Part, Reply, R};
use crate::library::{self, check_name};
use crate::state::Loc;
use crate::{commands, daily, finder, fsutil, indexer, notebook};

/// Longest text in one answer, in characters: clients cut longer ones, or give up on them.
pub(super) const MAX_ANSWER: usize = 60_000;
const MAX_LINE: usize = 20_000;
const MAX_TEXT_FILE: u64 = 10 * 1024 * 1024;
const MAX_IMAGE: u64 = 4 * 1024 * 1024;
const MAX_RAW: u64 = 1024 * 1024;
const MAX_BINARY: usize = 10 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OnlyPath {
    library: Option<Value>,
    path: String,
}

pub fn list_libraries(ctx: &Ctx, _: Value) -> R<Reply> {
    let list: Vec<Value> = ctx
        .open_roots()
        .iter()
        .map(|r| {
            json!({
                "library": r.id,
                "name": r.name,
                // It can lie in another library with less access.
                "access": if ctx.at_root(r.id, "", Level::Write).is_ok() { "read and write" } else { "read only" },
                "over_ssh": ctx.state.is_remote(r.id),
            })
        })
        .collect();
    if list.is_empty() {
        return Err("No library is open to AI clients. The user can open one in NoteDeck, Settings > AI access.".into());
    }
    Ok(Reply::json(&json!({ "libraries": list })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFiles {
    library: Option<Value>,
    #[serde(default)]
    path: String,
    #[serde(default)]
    recursive: bool,
    limit: Option<usize>,
}

/// Unix seconds as local time that reads the same everywhere.
pub fn time(unix: i64) -> String {
    let t = daily::stamp(unix);
    format!("{} {}", t.date(), t.time())
}

pub fn list_files(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: ListFiles = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Read)?;
    if !at.is_dir()? {
        return Err(format!("\u{201c}{}\u{201d} is a file, not a folder.", at.rel));
    }
    let limit = a.limit.unwrap_or(500).clamp(1, 2000);
    let mut out = Vec::new();
    let mut more = false;
    // One folder at a time, so a huge library is only read up to the limit.
    let mut folders = std::collections::VecDeque::from([at.rel.clone()]);
    let whole = match &at.loc {
        Loc::Remote(lib) => Some(lib.tree()?),
        Loc::Local(_) | Loc::One(..) => None,
    };
    'all: while let Some(folder) = folders.pop_front() {
        let nodes = match (&at.loc, &whole) {
            (_, Some(tree)) => below(tree, &folder),
            (Loc::Local(root), _) => {
                let root = root.canonicalize().map_err(super::e)?;
                library::tree(&root, &root.join(&folder), usize::MAX)
            }
            _ => Vec::new(),
        };
        for n in nodes {
            if !ctx.visible(at.root, &n.path) {
                continue;
            }
            if out.len() == limit {
                more = true;
                break 'all;
            }
            out.push(match n.is_dir {
                true => json!({ "path": n.path, "folder": true }),
                false => json!({ "path": n.path, "kind": n.kind, "size": n.size, "modified": time(n.modified) }),
            });
            if n.is_dir && a.recursive {
                folders.push_back(n.path);
            }
        }
    }
    let mut answer = json!({ "library": at.root, "folder": at.rel, "entries": out });
    if more {
        answer["more"] = "There are more entries: list a subfolder, raise the limit, or search.".into();
    }
    Ok(Reply::json(&answer))
}

fn below(tree: &[library::Node], folder: &str) -> Vec<library::Node> {
    let mut nodes = tree;
    for part in folder.split('/').filter(|p| !p.is_empty()) {
        nodes = nodes.iter().find(|n| n.is_dir && n.name == part).and_then(|n| n.children.as_deref()).unwrap_or(&[]);
    }
    nodes.iter().map(|n| library::Node { children: None, ..n.clone() }).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: String,
    library: Option<Value>,
    #[serde(default)]
    match_case: bool,
    #[serde(default)]
    whole_word: bool,
}

/// A search result's snippet is HTML for the search window.
fn plain_snippet(html: &str) -> String {
    html.replace("<mark>", "")
        .replace("</mark>", "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

pub fn search(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: Search = args(v)?;
    let only = match &a.library {
        None | Some(Value::Null) => None,
        some => Some(ctx.library(some)?.id),
    };
    let roots: Vec<u32> = ctx.open_roots().iter().map(|r| r.id).filter(|id| only.is_none_or(|o| o == *id)).collect();
    roots.iter().for_each(|id| ctx.refresh_index(*id));
    let targets = commands::search_targets(ctx.state, |id| roots.contains(&id) && (ctx.has_app() || !ctx.state.is_remote(id)));
    let filters: std::collections::HashMap<u32, _> = roots.iter().map(|id| (*id, ctx.filter(*id, Level::Read))).collect();
    let found = commands::search_sync(targets, &a.query, finder::Options { match_case: a.match_case, whole_word: a.whole_word }, &|root, path| filters.get(&root).is_some_and(|f| f(path)))?;
    let mut more = false;
    let mut out = Vec::new();
    for r in found {
        if r.source == "more" {
            more = true;
        } else if ctx.visible(r.root, &r.path) {
            let mut row = json!({ "library": r.root, "path": r.path, "kind": r.kind, "found_in": match r.source.as_str() { "name" => "name", "note" => "note about the file", _ => "contents" } });
            for (key, value) in [
                ("text", r.snippet.map(|s| plain_snippet(&s).into())),
                ("page", r.page.map(Value::from)),
                ("sheet", r.sheet.map(Value::from)),
                ("line", r.line.map(Value::from)),
            ] {
                if let Some(value) = value {
                    row[key] = value;
                }
            }
            out.push(row);
        }
    }
    let mut answer = json!({ "results": out });
    if out.is_empty() {
        answer["hint"] = "Nothing found. All words have to occur, as whole words or beginnings of words; use OR for either. Filters need a value: ext:md, tag:work, folder:Projects, prop:status=done.".into();
    }
    if more {
        answer["more"] = "There are more matches: make the query more specific.".into();
    }
    Ok(Reply::json(&answer))
}

// ------------------------------------------------------------------ reading

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFile {
    library: Option<Value>,
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
    #[serde(default)]
    base64: bool,
}

pub fn size_of(at: &At) -> R<u64> {
    match (&at.loc, &at.abs) {
        (Loc::Remote(r), _) => Ok(r.stat(&at.rel)?.and_then(|a| a.size).unwrap_or(0)),
        (_, Some(p)) => std::fs::metadata(p).map(|m| m.len()).map_err(super::e),
        _ => Ok(0),
    }
}

/// The lines of `text`. One that would not fit into an answer, such as minified code, counts as
/// several, so that it can be read to its end too.
fn lines_of(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive('\n').flat_map(|line| {
        let mut rest = line;
        std::iter::from_fn(move || {
            if rest.is_empty() {
                return None;
            }
            let end = rest.char_indices().nth(MAX_LINE).map_or(rest.len(), |(i, _)| i);
            let (piece, more) = rest.split_at(end);
            rest = more;
            Some(piece)
        })
    })
}

/// Lines `offset`.. of `text`, as many as fit. The second value says where to go on.
pub fn part_of(text: &str, offset: usize, limit: usize) -> (String, Option<usize>) {
    let mut out = String::new();
    let mut left = MAX_ANSWER;
    let first = offset.max(1);
    for (i, line) in lines_of(text).enumerate().skip(first - 1) {
        let n = line.chars().count();
        if i + 1 >= first.saturating_add(limit) || n > left {
            return (out, Some(i + 1));
        }
        left -= n;
        out.push_str(line);
    }
    (out, None)
}

fn text_reply(mut facts: Value, text: &str, offset: Option<usize>, limit: Option<usize>) -> Reply {
    let (part, next) = part_of(text, offset.unwrap_or(1), limit.unwrap_or(usize::MAX));
    let lines = lines_of(text).count();
    facts["lines"] = lines.into();
    if lines > text.lines().count() {
        facts["long_lines"] = "Lines over 20000 characters count as several lines here. There is no line break where they are cut.".into();
    }
    if let Some(next) = next {
        facts["next_offset"] = next.into();
    } else if offset.is_some_and(|o| o > lines.max(1)) {
        facts["end"] = "The offset is behind the end of the file.".into();
    }
    Reply::text(&facts, part)
}

pub fn read_file(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: ReadFile = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Read)?;
    if at.is_dir()? {
        return Err(format!("\u{201c}{}\u{201d} is a folder: use list_files.", at.rel));
    }
    let size = size_of(&at)?;
    let kind = at.kind();
    let mut facts = json!({ "library": at.root, "path": at.rel, "kind": kind, "size": size });
    if a.base64 {
        if size > MAX_RAW {
            return Err("The file is too large to return as Base64 (the limit is 1 MB).".into());
        }
        let bytes = at.loc.read(&at.rel)?;
        facts["version"] = fsutil::version(&bytes).into();
        return Ok(Reply::text(&facts, STANDARD.encode(bytes)));
    }
    let ext = at.ext();
    // What clients can show; other image formats have no picture to give.
    let picture = match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    };
    if let Some(media) = picture {
        if size > MAX_IMAGE {
            return Err("The image is larger than 4 MB, so it can't be shown here.".into());
        }
        let bytes = at.loc.read(&at.rel)?;
        facts["version"] = fsutil::version(&bytes).into();
        let mut r = Reply::json(&facts);
        r.parts.push(Part::Image(STANDARD.encode(bytes), media.into()));
        return Ok(r);
    }
    if !is_text(&at) {
        let local = at.loc.local_file(&at.rel)?;
        let text = indexer::readable_text(&local);
        facts["version"] = fsutil::version(&at.loc.read(&at.rel)?).into();
        if text.trim().is_empty() {
            facts["note"] = "No text can be read from this file.".into();
            return Ok(Reply::json(&facts));
        }
        facts["note"] = match kind {
            "docx" | "pptx" => "This is the extracted text, one paragraph or table row per line, with tabs between cells. Change it with edit_document.",
            "pdf" => "This is the extracted text. Pictures of text can't be read, and Chinese, Japanese or right-to-left text can be missing or out of order.",
            "sheet" => "This is the extracted text. Use read_sheet for cells and formulas.",
            _ => "This is the extracted text.",
        }
        .into();
        return Ok(text_reply(facts, &text, a.offset, a.limit));
    }
    if size > MAX_TEXT_FILE {
        return Err("The file is larger than 10 MB. Search in it instead.".into());
    }
    let bytes = at.loc.read(&at.rel)?;
    facts["version"] = fsutil::version(&bytes).into();
    let text = match String::from_utf8(bytes) {
        Ok(t) if t.contains('\0') => return Err("This is a binary file. Use base64 to get its bytes.".into()),
        Ok(t) => t,
        Err(_) if kind == "other" => return Err("This is a binary file. Use base64 to get its bytes.".into()),
        Err(err) => {
            facts["note"] = "The file isn't UTF-8 text, so it can't be changed here and some characters are missing.".into();
            String::from_utf8_lossy(err.as_bytes()).into_owned()
        }
    };
    if kind == "notebook" {
        facts["note"] = "This is the notebook's raw JSON. read_notebook and edit_notebook are easier.".into();
    }
    Ok(text_reply(facts, &text, a.offset, a.limit))
}

/// Files whose bytes are the text one edits. The others would be destroyed by writing text.
fn is_text(at: &At) -> bool {
    match at.kind() {
        "pdf" | "docx" | "pptx" => false,
        "office" => at.ext() == "rtf",
        "sheet" => matches!(at.ext().as_str(), "csv" | "tsv"),
        "image" => at.ext() == "svg",
        _ => !matches!(at.ext().as_str(), "dotx" | "docm" | "potx" | "pptm" | "xlsb" | "xltx" | "ods" | "zip" | "gz" | "7z" | "rar" | "exe" | "dll" | "mp3" | "mp4" | "epub"),
    }
}

fn need_text(at: &At) -> R<()> {
    if is_text(at) {
        return Ok(());
    }
    Err(match at.kind() {
        "docx" | "pptx" | "pdf" => "This is not a text file. Use create_document to make one from Markdown, or edit_document for .docx and .pptx.",
        "sheet" => "This is not a text file. Use create_sheet or edit_sheet.",
        _ => "This is not a text file. Use write_binary with the finished file.",
    }
    .into())
}

// ------------------------------------------------------------------ writing

/// Check the names of a path that is about to be made.
pub fn check_new(at: &At) -> R<()> {
    const LONGEST: usize = 240; // file systems allow 255, and temporary names need some room
    if at.rel.is_empty() {
        return Err("Give a path with a name.".into());
    }
    for name in at.rel.split('/') {
        if check_name(name)? != name {
            return Err(format!("\u{201c}{name}\u{201d} starts or ends with a space."));
        }
        if name.len() > LONGEST {
            return Err("The name is too long for a file.".into());
        }
    }
    Ok(())
}

/// Create a file that must not exist yet.
pub fn create(ctx: &Ctx, at: &At, data: &[u8]) -> R<Reply> {
    check_new(at)?;
    if !daily::create_new(&at.loc, &at.rel, data)? {
        return Err(format!("\u{201c}{}\u{201d} already exists. Choose another name, or change that file.", at.rel));
    }
    ctx.changed(at);
    Ok(Reply::json(&json!({ "created": at.rel, "library": at.root, "version": fsutil::version(data) })))
}

/// Replace the file that has `version`, keeping what it was.
pub fn replace(ctx: &Ctx, at: &At, data: &[u8], version: &str) -> R<Reply> {
    Ok(Reply::json(&save(ctx, at, data, version)?))
}

/// `replace`, for an answer that says more.
pub fn save(ctx: &Ctx, at: &At, data: &[u8], version: &str) -> R<Value> {
    ctx.check_unsaved(at)?;
    let keeper = ctx.keeper(at.root)?;
    let new = keeper.save(&at.loc, &at.rel, data, Some(version))?;
    if let Some(abs) = &at.abs {
        ctx.sheets.invalidate(abs);
    }
    ctx.changed(at);
    let mut answer = json!({ "saved": at.rel, "library": at.root, "version": new });
    if let Some(notice) = keeper.take_notice() {
        answer["notice"] = notice.into();
    }
    Ok(answer)
}

/// The bytes of a file that a client wants to change, if it still has the version it read.
pub fn read_for_change(ctx: &Ctx, at: &At, version: &str) -> R<Vec<u8>> {
    ctx.check_unsaved(at)?;
    let bytes = at.loc.read(&at.rel)?;
    let now = fsutil::version(&bytes);
    if now != version {
        return Err(format!("{}{now}", notedeck_types::CONFLICT_PREFIX));
    }
    Ok(bytes)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateFile {
    library: Option<Value>,
    path: String,
    content: String,
}

/// A notebook that Jupyter can't open is worse than none.
fn check_notebook(at: &At, content: &str) -> R<()> {
    if at.kind() == "notebook" {
        notebook::load_str(content)?;
    }
    Ok(())
}

pub fn create_file(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: CreateFile = args(v)?;
    let at = ctx.at(&a.library, &a.path, Level::Write)?;
    need_text(&at)?;
    if at.kind() == "notebook" && a.content.trim().is_empty() {
        let (_, empty) = library::note_template("ipynb", at.name());
        return create(ctx, &at, empty.as_bytes());
    }
    check_notebook(&at, &a.content)?;
    create(ctx, &at, a.content.as_bytes())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteFile {
    library: Option<Value>,
    path: String,
    content: String,
    version: String,
}

pub fn write_file(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: WriteFile = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Write)?;
    need_text(&at)?;
    check_notebook(&at, &a.content)?;
    // Text that can't be decoded was only shown as an approximation.
    let old = fsutil::utf8(read_for_change(ctx, &at, &a.version)?)?;
    replace(ctx, &at, like(&old, a.content).as_bytes(), &a.version)
}

/// `new` with the line breaks and the byte order mark of the text it replaces: clients write
/// plain `\n` and don't see the mark.
fn like(old: &str, mut new: String) -> String {
    if old.contains("\r\n") && !new.contains('\r') {
        new = new.replace('\n', "\r\n");
    }
    if old.starts_with('\u{feff}') && !new.starts_with('\u{feff}') {
        new.insert(0, '\u{feff}');
    }
    new
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct TextEdit {
    pub old_text: String,
    pub new_text: String,
    #[serde(default)]
    pub replace_all: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditFile {
    library: Option<Value>,
    path: String,
    version: String,
    edits: Vec<TextEdit>,
}

pub fn apply_edits(text: &str, edits: &[TextEdit]) -> R<String> {
    let mut text = text.to_string();
    for (i, edit) in edits.iter().enumerate() {
        let n = i + 1;
        if edit.old_text.is_empty() {
            return Err(format!("Edit {n}: old_text is empty."));
        }
        let (mut old, mut new) = (edit.old_text.clone(), edit.new_text.clone());
        // Clients write line breaks as \n, also for a file that has Windows ones.
        if text.contains("\r\n") && !old.contains('\r') {
            old = old.replace('\n', "\r\n");
            new = new.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        match text.matches(&old).count() {
            0 => return Err(format!("Edit {n}: old_text is not in the file. It has to match exactly, spaces and line breaks included. Nothing was changed.")),
            1 => text = text.replacen(&old, &new, 1),
            _ if edit.replace_all => text = text.replace(&old, &new),
            many => return Err(format!("Edit {n}: old_text occurs {many} times. Add more of the text around it, or set replace_all. Nothing was changed.")),
        }
    }
    Ok(text)
}

pub fn edit_file(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: EditFile = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Write)?;
    need_text(&at)?;
    let text = fsutil::utf8(read_for_change(ctx, &at, &a.version)?)?;
    let new = apply_edits(&text, &a.edits)?;
    check_notebook(&at, &new)?;
    replace(ctx, &at, new.as_bytes(), &a.version)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteBinary {
    library: Option<Value>,
    path: String,
    data: String,
    version: Option<String>,
}

pub fn write_binary(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: WriteBinary = args(v)?;
    let at = ctx.at(&a.library, &a.path, Level::Write)?;
    let compact: String = a.data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if compact.len() / 4 * 3 > MAX_BINARY + 3 {
        return Err("The file is larger than 10 MB.".into());
    }
    let bytes = STANDARD.decode(compact).map_err(|e| format!("The data is not valid Base64: {e}"))?;
    match (at.exists()?, a.version) {
        (false, _) => create(ctx, &at, &bytes),
        (true, Some(version)) => {
            read_for_change(ctx, &at, &version)?;
            replace(ctx, &at, &bytes, &version)
        }
        (true, None) => Err(format!("\u{201c}{}\u{201d} already exists. To replace it, read it and give its version.", at.rel)),
    }
}

fn make_folder(at: &At) -> R<()> {
    match (&at.loc, &at.abs) {
        (Loc::Remote(r), _) => r.mkdir(&at.rel),
        (_, Some(p)) => std::fs::create_dir_all(p).map_err(super::e),
        _ => Ok(()),
    }
}

pub fn create_folder(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: OnlyPath = args(v)?;
    let at = ctx.at(&a.library, &a.path, Level::Write)?;
    check_new(&at)?;
    if at.exists()? {
        return Err(format!("\u{201c}{}\u{201d} already exists.", at.rel));
    }
    make_folder(&at)?;
    Ok(Reply::json(&json!({ "created": at.rel, "library": at.root })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveEntry {
    library: Option<Value>,
    path: String,
    new_path: String,
}

fn parent(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(p, _)| p)
}

pub fn move_entry(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: MoveEntry = args(v)?;
    let from = ctx.existing(&a.library, &a.path, Level::Write)?;
    if from.rel.is_empty() {
        return Err("The library itself can't be moved.".into());
    }
    let to = ctx.at_root(from.root, &a.new_path, Level::Write)?;
    check_new(&to)?;
    ctx.check_unsaved(&from)?;
    ctx.check_no_library_below(&from)?;
    let (old_dir, new_dir) = (parent(&from.rel).to_string(), parent(&to.rel).to_string());
    // Not `to.name()`: for a change of upper and lower case that is the name the file has now.
    let new_name = super::names(&a.new_path)?.pop().unwrap_or_default();
    if to.rel.starts_with(&format!("{}/", from.rel)) {
        return Err("A folder can't be moved into itself.".into());
    }
    // Renaming in place checks this itself, and allows a change of upper and lower case.
    if old_dir != new_dir && to.exists()? {
        return Err(format!("\u{201c}{}\u{201d} already exists.", to.rel));
    }
    // Which notes link to it is known from the index.
    ctx.refresh_index(from.root);
    let keeper = ctx.keeper(from.root)?;
    let (mut path, mut links) = (from.rel.clone(), 0);
    if old_dir != new_dir {
        let dir = ctx.at_root(from.root, &new_dir, Level::Write)?;
        if !dir.rel.is_empty() && !dir.exists()? {
            make_folder(&dir)?;
        }
        let r = commands::move_entry_sync(ctx.state, &keeper, from.root, path, new_dir)?;
        (path, links) = (r.path, r.updated_links as u64);
    }
    if path.rsplit('/').next() != Some(new_name.as_str()) {
        let at = path.clone();
        let r = commands::rename_entry_sync(ctx.state, &keeper, from.root, path, new_name).map_err(|e| match at == from.rel {
            true => e,
            false => format!("It was moved to \u{201c}{at}\u{201d}, but could not get its new name: {e}"),
        })?;
        (path, links) = (r.path, links + r.updated_links as u64);
    }
    ctx.changed(&ctx.at_root(from.root, &path, Level::Write)?);
    // Notes with links to it were rewritten.
    ctx.forget_refresh(&from);
    Ok(with_notice(json!({ "moved_to": path, "library": from.root, "updated_links": links }), &keeper))
}

pub fn delete_entry(ctx: &Ctx, v: Value) -> R<Reply> {
    delete_with(ctx, v, |p| crate::fsutil::trash(p).map_err(|e| format!("Could not move to trash: {e}")))
}

pub fn delete_with(ctx: &Ctx, v: Value, system_trash: impl Fn(&Path) -> R<()>) -> R<Reply> {
    let a: OnlyPath = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Write)?;
    if at.rel.is_empty() {
        return Err("The library itself can't be deleted.".into());
    }
    ctx.check_unsaved(&at)?;
    ctx.check_no_library_below(&at)?;
    let keeper = ctx.keeper(at.root)?;
    commands::trash_entry_sync(ctx.state, &keeper, at.root, at.rel.clone(), system_trash)?;
    if let Some(abs) = &at.abs {
        ctx.sheets.invalidate(abs);
    }
    Ok(with_notice(json!({ "moved_to_trash": at.rel, "library": at.root }), &keeper))
}
