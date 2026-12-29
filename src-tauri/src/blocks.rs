//! Block ids (`text ^id`, or `^id` on its own line under a table, quote and the like) and the
//! copies of blocks, `![[Note#^id]]`: finding the block, giving one an id and drawing copies.

use std::path::Path;
use std::sync::{Arc, Mutex};

use comrak::nodes::{AstNode, NodeValue};
use comrak::{parse_document, Arena};
use notedeck_types::page;
use notedeck_types::{BlockItem, SyncedBlock};
use rusqlite::Connection;
use tauri::{AppHandle, Manager};

use crate::commands::blocking;
use crate::state::{AppState, Loc, ONLY_THIS_FILE};
use crate::{fsutil, library, links, markdown, mdlinks};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// A paragraph or heading: its id goes at the end of its text.
    Text,
    Item,
    /// A whole list: only an id on its own line under it means it.
    List,
    /// Columns, tabs, a toggle or a coloured block.
    Wrapper,
    /// A table, quote, code, …: its id goes on its own line.
    Other,
}

/// Lines of a block (0-based, inclusive) and the line an id written into it goes on.
#[derive(Clone, Copy, Debug)]
struct Block {
    first: usize,
    last: usize,
    text_end: usize,
    kind: Kind,
}

struct Note<'a> {
    lines: Vec<&'a str>,
    blocks: Vec<Block>,
    /// Lines of code and of front matter, where `^x` is no id.
    code: Vec<bool>,
}

fn read(text: &str) -> Note<'_> {
    let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let mut code = vec![false; lines.len()];
    let body = markdown::strip_front_matter(text);
    let skipped = text[..text.len() - body.len()].matches('\n').count();
    code.iter_mut().take(skipped).for_each(|c| *c = true);
    let mut blocks = Vec::new();
    let arena = Arena::new();
    let mut options = markdown::options();
    options.extension.front_matter_delimiter = None;
    let root = parse_document(&arena, body, &options);
    for node in root.descendants() {
        let data = node.data.borrow();
        if let NodeValue::CodeBlock(_) = data.value {
            for n in data.sourcepos.start.line..=data.sourcepos.end.line {
                if let Some(c) = code.get_mut(skipped + n - 1) {
                    *c = true;
                }
            }
        }
    }
    collect(root, skipped, &lines, &mut blocks);
    wrappers(&lines, &code, &mut blocks);
    blocks.sort_by_key(|b| (b.first, b.last));
    Note { lines, blocks, code }
}

fn collect<'a>(parent: &'a AstNode<'a>, skipped: usize, lines: &[&str], out: &mut Vec<Block>) {
    let in_item = matches!(parent.data.borrow().value, NodeValue::Item(_) | NodeValue::TaskItem(_));
    for node in parent.children() {
        // The paragraphs of an item are part of it.
        if in_item && matches!(node.data.borrow().value, NodeValue::Paragraph) {
            continue;
        }
        let (kind, first, mut last) = {
            let data = node.data.borrow();
            let kind = match &data.value {
                NodeValue::Paragraph | NodeValue::Heading(_) => Kind::Text,
                NodeValue::Item(_) | NodeValue::TaskItem(_) => Kind::Item,
                NodeValue::List(_) => Kind::List,
                _ => Kind::Other,
            };
            (kind, skipped + data.sourcepos.start.line - 1, skipped + data.sourcepos.end.line.max(data.sourcepos.start.line) - 1)
        };
        last = last.min(lines.len().saturating_sub(1));
        while last > first && lines[last].trim().is_empty() {
            last -= 1;
        }
        let own = lines.get(first).map_or("", |l| l.trim());
        // A line that is only an id belongs to the block above it; wrappers are found by line.
        let lone = kind == Kind::Text && first == last && page::split_block_id(own).is_some_and(|(t, _)| t.is_empty());
        let tag = ["<div", "</div", "<details", "</details", "<summary"].iter().any(|t| own.starts_with(t));
        let mut text_end = last;
        if kind == Kind::Item {
            text_end = first;
            if let Some(child) = node.first_child() {
                let data = child.data.borrow();
                if matches!(data.value, NodeValue::Paragraph) {
                    text_end = skipped + data.sourcepos.end.line - 1;
                }
            }
        }
        if !lone && !(matches!(kind, Kind::Other | Kind::Text) && tag) {
            out.push(Block { first, last, text_end: text_end.min(last), kind });
        }
        if matches!(kind, Kind::List | Kind::Item) {
            collect(node, skipped, lines, out);
        }
    }
}

/// `<div …>` and `<details>` with their closing tags, each on a line of its own.
fn wrappers(lines: &[&str], code: &[bool], out: &mut Vec<Block>) {
    let mut open: Vec<(usize, bool)> = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        if code[n] {
            continue;
        }
        let div = line.starts_with("<div");
        if (div && !line.contains("</div>")) || (line.starts_with("<details") && !line.contains("</details>")) {
            open.push((n, div));
        } else if line.starts_with("</div>") || line.starts_with("</details>") {
            let div = line.starts_with("</div>");
            if let Some(at) = open.iter().rposition(|(_, d)| *d == div) {
                let (first, _) = open.remove(at);
                out.push(Block { first, last: n, text_end: n, kind: Kind::Wrapper });
            }
        }
    }
}

impl Note<'_> {
    fn id_on(&self, n: usize) -> Option<(&str, &str)> {
        if self.code[n] {
            return None;
        }
        page::split_block_id(self.lines[n])
    }

    /// The block that `^id` on line `n` names.
    fn named_by(&self, n: usize) -> Option<usize> {
        let (text, _) = self.id_on(n)?;
        if text.trim_start_matches([' ', '\t']).is_empty() && (n == 0 || self.lines[n - 1].trim().is_empty()) {
            // On its own line: the block that ends last above it, the widest of those.
            let found = (0..self.blocks.len()).filter(|&i| self.blocks[i].last < n).max_by_key(|&i| {
                (self.blocks[i].last, usize::MAX - self.blocks[i].first)
            })?;
            return self.lines[self.blocks[found].last + 1..n].iter().all(|l| l.trim().is_empty()).then_some(found);
        }
        let holds = |i: &usize| self.blocks[*i].first <= n && self.blocks[*i].last >= n && self.blocks[*i].kind != Kind::List;
        let size = |i: &usize| (self.blocks[*i].kind == Kind::Wrapper, self.blocks[*i].last - self.blocks[*i].first);
        (0..self.blocks.len()).filter(holds).min_by_key(size)
    }

    fn find(&self, id: &str) -> Option<usize> {
        // Either of the two ids of a linked task: links made to the sync's id keep working.
        let named = |n: usize| !self.code[n] && page::split_block_ids(self.lines[n]).is_some_and(|(_, own, sync)| own == id || sync == Some(id));
        (0..self.lines.len()).filter(|&n| named(n)).find_map(|n| self.named_by(n))
    }

    /// The Markdown of a block, without ids and without the indentation of a nested item.
    fn markdown(&self, i: usize) -> String {
        let b = self.blocks[i];
        let indent = if b.kind == Kind::Item { self.lines[b.first].len() - self.lines[b.first].trim_start().len() } else { 0 };
        let joined = self.lines[b.first..=b.last]
            .iter()
            .map(|l| {
                let cut = l.len() - l.trim_start_matches([' ', '\t']).len();
                &l[cut.min(indent)..]
            })
            .collect::<Vec<_>>()
            .join("\n");
        page::strip_own_ids(&joined).trim_matches('\n').trim_end().to_string()
    }
}

/// The blocks of a note a copy can be made of.
pub fn list(text: &str) -> Vec<BlockItem> {
    let note = read(text);
    let mut ids = std::collections::HashMap::new();
    for n in 0..note.lines.len() {
        // A sync id alone is not the block's: unlinking the task takes it away.
        if let (Some((_, id)), Some(i)) = (note.id_on(n).filter(|(_, id)| !page::is_sync_id(id)), note.named_by(n)) {
            ids.entry(i).or_insert_with(|| id.to_string());
        }
    }
    let mut out: Vec<BlockItem> = Vec::new();
    for (i, b) in note.blocks.iter().enumerate() {
        // One entry a line: a wrapper stands before what it starts with.
        if b.kind == Kind::List || out.last().is_some_and(|last| last.line == b.first as u32 + 1) {
            continue;
        }
        let open = note.lines[b.first];
        // A column is a part of its columns, not a block to copy.
        if open.starts_with("<div class=\"nd-column\"") || open.starts_with("<div class=\"nd-column ") {
            continue;
        }
        let words = page::strip_format_tags(&note.markdown(i))
            .lines()
            // Without the marks that make it a heading, quote or list item.
            .map(|l| l.trim().trim_start_matches(['#', '>', ' ']).trim_start_matches("- [ ] ").trim_start_matches("- [x] ").trim_start_matches("- "))
            .find(|l| !l.is_empty() && !l.starts_with('<'))
            .unwrap_or_default()
            .chars()
            .take(90)
            .collect::<String>();
        let text = match () {
            _ if open.contains("\"nd-columns\"") => format!("Columns: {words}"),
            _ if open.contains("\"nd-tabs\"") => format!("Tabs: {words}"),
            _ if words.is_empty() => "A block without words".to_string(),
            _ => words,
        };
        out.push(BlockItem { line: b.first as u32 + 1, text, id: ids.get(&i).cloned() });
    }
    out
}

/// The line (1-based) and Markdown of the block `^id`.
pub fn find(text: &str, id: &str) -> Option<(u32, String)> {
    let note = read(text);
    let i = note.find(id)?;
    Some((note.blocks[i].first as u32 + 1, note.markdown(i)))
}

/// Six letters and digits that `text` does not use yet.
pub fn new_id(text: &str) -> String {
    loop {
        let bytes = *uuid::Uuid::new_v4().as_bytes();
        let id: String = bytes.iter().take(6).map(|b| b"0123456789abcdefghijklmnopqrstuvwxyz"[*b as usize % 36] as char).collect();
        if !text.contains(&format!("^{id}")) {
            return id;
        }
    }
}

/// The id of the block that starts on `line` (1-based), written into the note when it has none.
/// Returns the new text (None: unchanged) and the id.
pub fn give_id(text: &str, line: u32) -> Option<(Option<String>, String)> {
    let at = (line as usize).checked_sub(1)?;
    if let Some(found) = list(text).into_iter().find(|b| b.line == line).and_then(|b| b.id) {
        return Some((None, found));
    }
    let note = read(text);
    let b = *note.blocks.iter().find(|b| b.first == at && b.kind != Kind::List)?;
    let id = new_id(text);
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = note.lines.iter().map(|l| l.to_string()).collect();
    match b.kind {
        Kind::Text | Kind::Item => {
            // A setext heading's last line is its underline.
            let underline = b.text_end > b.first && b.kind == Kind::Text && lines[b.text_end].trim().chars().all(|c| c == '=' || c == '-');
            let n = if underline { b.text_end - 1 } else { b.text_end };
            let kept = lines[n].trim_end().len();
            lines[n].truncate(kept);
            // Before the id of the Google sync, which has to stay at the end.
            match page::split_block_ids(&lines[n]).filter(|(_, sync, _)| page::is_sync_id(sync)) {
                Some((text, sync, _)) => lines[n] = format!("{text} ^{id} ^{sync}"),
                None => lines[n].push_str(&format!(" ^{id}")),
            }
        }
        _ => {
            let mut added = vec![String::new(), format!("^{id}")];
            if lines.get(b.last + 1).is_some_and(|l| !l.trim().is_empty()) {
                added.push(String::new());
            }
            lines.splice(b.last + 1..b.last + 1, added);
        }
    }
    Some((Some(lines.join(eol)), id))
}

// ------------------------------------------------------------------ the folder

/// The notes of one folder, or the one file that is open by itself. A copy never reaches into
/// another folder.
pub struct Folder {
    loc: Loc,
    db: Arc<Mutex<Connection>>,
}

impl Folder {
    pub fn of(state: &AppState, root: u32) -> Result<Self, String> {
        Ok(Folder { loc: state.loc(root)?, db: state.db(root)? })
    }
}

impl Sources for Folder {
    fn link(&self, from: &str, name: &str) -> Option<String> {
        if let Loc::One(..) = &self.loc {
            return self.resolve(from, name).ok();
        }
        let found = links::resolve_link(&self.db.lock().unwrap_or_else(|e| e.into_inner()), from, name).map(|r| r.path);
        found.or_else(|| {
            let dir = from.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
            [format!("{dir}{name}"), name.to_string(), format!("{dir}{name}.md"), format!("{name}.md")]
                .into_iter()
                .find(|p| Path::new(p).extension().is_some() && matches!(self.loc.read_opt(p), Ok(Some(_))))
        })
    }

    fn resolve(&self, from: &str, name: &str) -> Result<String, String> {
        let shown = if name.is_empty() { from } else { name };
        let not_there = || format!("There is no note \u{201c}{shown}\u{201d} in this folder. A synced block can only copy from notes of this folder.");
        let path = if name.is_empty() {
            from.to_string()
        } else if let Loc::One(_, file) = &self.loc {
            if !name.eq_ignore_ascii_case(file) && !format!("{name}.md").eq_ignore_ascii_case(file) {
                return Err(format!("{ONLY_THIS_FILE} A synced block here can only copy from this note."));
            }
            file.clone()
        } else {
            let found = links::resolve_link(&self.db.lock().unwrap_or_else(|e| e.into_inner()), from, name).map(|r| r.path);
            // A note just made may not be indexed yet, and SSH folders are not indexed whole.
            found
                .or_else(|| {
                    let dir = from.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
                    [format!("{dir}{name}"), name.to_string(), format!("{dir}{name}.md"), format!("{name}.md")]
                        .into_iter()
                        .find(|p| library::kind_of(Path::new(p)) == "markdown" && matches!(self.loc.read_opt(p), Ok(Some(_))))
                })
                .ok_or_else(not_there)?
        };
        if library::kind_of(Path::new(&path)) != "markdown" && !["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "avif"].iter().any(|e| path.to_ascii_lowercase().ends_with(&format!(".{e}"))) {
            return Err(not_there());
        }
        Ok(path)
    }

    fn read(&self, path: &str) -> Result<String, String> {
        if library::kind_of(Path::new(path)) != "markdown" {
            return Err("Only Markdown notes have blocks".into());
        }
        let bytes = self.loc.read(path).map_err(|_| format!("\u{201c}{path}\u{201d} cannot be read"))?;
        if bytes.len() > MAX_NOTE {
            return Err(format!("\u{201c}{path}\u{201d} is too large to copy from"));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

const MAX_NOTE: usize = 10 * 1024 * 1024;

#[tauri::command]
pub async fn synced_block(app: AppHandle, root: u32, from: String, target: String) -> Result<SyncedBlock, String> {
    blocking(move || {
        let folder = Folder::of(&app.state::<AppState>(), root)?;
        let Some((name, id)) = block_target(&target) else { return Err("Not a link to a block".into()) };
        Ok(Copies::new(&folder, &from, markdown::render_copy).block(&from, name, id))
    })
    .await
}

#[tauri::command]
pub async fn list_blocks(app: AppHandle, root: u32, path: String) -> Result<Vec<BlockItem>, String> {
    blocking(move || Ok(list(&Folder::of(&app.state::<AppState>(), root)?.read(&path)?))).await
}

/// The id of the block on `line` of another note, written into that note when it has none.
#[tauri::command]
pub async fn give_block_id(app: AppHandle, root: u32, path: String, line: u32, text: String) -> Result<String, String> {
    let state = app.state::<AppState>();
    let keeper = crate::commands::keeper(&state, root)?;
    let loc = state.loc(root)?;
    if matches!(loc, Loc::One(..)) {
        return Err(ONLY_THIS_FILE.into());
    }
    blocking(move || {
        let bytes = loc.read(&path)?;
        let version = fsutil::version(&bytes);
        let old = fsutil::utf8(bytes)?;
        let changed = "That note has changed. Choose the block again.";
        // The line must still say what was chosen.
        if !list(&old).iter().any(|b| b.line == line && b.text == text) {
            return Err(changed.into());
        }
        let (next, id) = give_id(&old, line).ok_or(changed)?;
        if let Some(next) = next {
            let saved = keeper.save_text(&loc, &path, &next, Some(&version));
            crate::commands::tell_history(&app, &keeper);
            saved.map_err(|e| if e.starts_with(notedeck_types::CONFLICT_PREFIX) { changed.to_string() } else { e })?;
        }
        Ok(id)
    })
    .await
}

/// How many `![[…#^id]]` copies of a block the index knows.
#[tauri::command]
pub async fn block_copies(app: AppHandle, root: u32, path: String, id: String) -> Result<u32, String> {
    blocking(move || {
        let db = app.state::<AppState>().db(root)?;
        let conn = db.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row("SELECT count(*) FROM links WHERE dst_path = ?1 AND fragment = ?2 AND kind = 'embed'", [path, format!("^{id}")], |r| r.get(0))
            .map_err(|e| e.to_string())
    })
    .await
}

// ------------------------------------------------------------------ copies

/// How deep copies inside copies are followed, and how many are drawn for one note.
const MAX_DEPTH: usize = 4;
const MAX_COPIES: usize = 100;

/// Where the notes that copies name are.
pub trait Sources {
    /// The path of the file `name` means in the note `from`; an empty name is `from` itself.
    fn resolve(&self, from: &str, name: &str) -> Result<String, String>;
    fn read(&self, path: &str) -> Result<String, String>;
    /// The file a link of the note `from` leads to, whatever its kind.
    fn link(&self, from: &str, name: &str) -> Option<String> {
        self.resolve(from, name).ok()
    }
}

/// Draws the copies of the note `viewing`.
pub struct Copies<'a> {
    pub sources: &'a dyn Sources,
    pub viewing: &'a str,
    /// Markdown to HTML.
    pub draw: fn(&str) -> String,
    open: Vec<(String, String)>,
    drawn: usize,
}

fn missing(why: &str) -> String {
    let why = why.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!("<span class=\"nd-embed-missing\">{why}</span>")
}

/// `Name#^id` split, when `target` names a block.
pub fn block_target(target: &str) -> Option<(&str, &str)> {
    let target = target.split('|').next().unwrap_or(target);
    let (name, id) = target.split_once("#^")?;
    page::is_block_id(id.trim()).then(|| (name.trim(), id.trim()))
}

impl<'a> Copies<'a> {
    pub fn new(sources: &'a dyn Sources, viewing: &'a str, draw: fn(&str) -> String) -> Self {
        Copies { sources, viewing, draw, open: Vec::new(), drawn: 0 }
    }

    /// The block `name#^id` as seen from the note `from`.
    pub fn block(&mut self, from: &str, name: &str, id: &str) -> SyncedBlock {
        let failed = |path: String, error: String| SyncedBlock { path, html: missing(&error), error: Some(error), ..Default::default() };
        let path = match self.sources.resolve(from, name) {
            Ok(path) => path,
            Err(e) => return failed(String::new(), e),
        };
        let text = match self.sources.read(&path) {
            Ok(text) => text,
            Err(e) => return failed(path, e),
        };
        let Some((line, markdown)) = find(&text, id) else {
            let error = format!("The block ^{id} is no longer in \u{201c}{path}\u{201d}");
            return failed(path, error);
        };
        let markdown = mdlinks::rebase(&markdown, &path, self.viewing);
        let key = (path.clone(), id.to_string());
        if self.open.contains(&key) {
            return failed(path, "This block contains a copy of itself".into());
        }
        if self.open.len() >= MAX_DEPTH || self.drawn >= MAX_COPIES {
            return failed(path, "Synced blocks are nested too deeply here".into());
        }
        self.drawn += 1;
        self.open.push(key);
        // Before the copies inside it are drawn, which see to their own.
        let drawn = self.relocate_links(&(self.draw)(&markdown), &path);
        let html = self.fill(&drawn, &path);
        self.open.pop();
        SyncedBlock { path, line, html, markdown, error: None }
    }

    /// Put the copies and pictures named by `![[…]]` into drawn HTML of the note `from`.
    pub fn fill(&mut self, html: &str, from: &str) -> String {
        let mut out = String::with_capacity(html.len());
        let mut rest = html;
        while let Some(at) = rest.find("<a ") {
            let Some(open) = rest[at..].find('>').map(|e| at + e) else { break };
            let target = rest[at..open].split_once("data-embed=\"").and_then(|(_, t)| t.split_once('"')).map(|(t, _)| unescape(t));
            let Some((target, end)) = target.and_then(|t| rest[open..].find("</a>").map(|e| (t, open + e + 4))) else {
                out.push_str(&rest[..open + 1]);
                rest = &rest[open + 1..];
                continue;
            };
            out.push_str(&rest[..at]);
            let anchor = &rest[at..end];
            rest = &rest[end..];
            if let Some((name, id)) = block_target(&target) {
                let block = self.block(from, name, id);
                let inner = format!("<div class=\"nd-synced-body\">{}</div>", block.html);
                // A copy that is a paragraph of its own takes its place.
                let paragraph = out.rfind("<p").filter(|p| out[*p..].find('>') == Some(out.len() - p - 1));
                match paragraph.filter(|_| rest.starts_with("</p>")) {
                    Some(p) => {
                        out.truncate(p);
                        rest = &rest[4..];
                        out.push_str(&format!("<div class=\"nd-synced\">{inner}</div>"));
                    }
                    None => out.push_str(&format!("<span class=\"nd-synced\">{inner}</span>")),
                }
            } else if let Some(picture) = self.picture(from, &target) {
                out.push_str(&picture);
            } else {
                out.push_str(&self.relocate(from, anchor, "data-embed", &target));
            }
        }
        out.push_str(rest);
        out
    }

    /// The `[[links]]` of a copied block, made to lead from the viewing note to where they led
    /// in the note `from` they were written in.
    fn relocate_links(&self, html: &str, from: &str) -> String {
        const MARK: &str = "data-wikilink=\"";
        let mut out = String::with_capacity(html.len());
        let mut rest = html;
        while let Some(at) = rest.find(MARK).map(|i| i + MARK.len()) {
            let Some(end) = rest[at..].find('"').map(|e| at + e) else { break };
            let value = &rest[at..end];
            out.push_str(&rest[..at]);
            match self.moved_target(from, &unescape(value)) {
                Some(target) => out.push_str(&attribute(&target)),
                None => out.push_str(value),
            }
            rest = &rest[end..];
        }
        out.push_str(rest);
        out
    }

    fn relocate(&self, from: &str, anchor: &str, name: &str, target: &str) -> String {
        match self.moved_target(from, target).filter(|_| !self.open.is_empty()) {
            Some(moved) => anchor.replacen(&format!("{name}=\"{}\"", attribute(target)), &format!("{name}=\"{}\"", attribute(&moved)), 1),
            None => anchor.to_string(),
        }
    }

    /// What the link `target` of the note `from` has to say in the viewing note; None: as it is.
    fn moved_target(&self, from: &str, target: &str) -> Option<String> {
        let dir = |p: &str| p.rsplit_once('/').map_or(String::new(), |(d, _)| d.to_string());
        let (name, heading) = target.split_at(target.find('#').unwrap_or(target.len()));
        let name = name.trim();
        if dir(from) == dir(self.viewing) && !name.is_empty() {
            return None;
        }
        let path = match name {
            "" if from == self.viewing => return None,
            "" => from.to_string(),
            _ => match self.sources.link(from, name) {
                Some(path) => {
                    if self.sources.link(self.viewing, name).as_deref() == Some(path.as_str()) {
                        return None;
                    }
                    path
                }
                // No such note yet: it is made in the folder of the note that says so.
                None if !dir(from).is_empty() && !name.contains('/') => return Some(format!("{}/{name}{heading}", dir(from))),
                None => return None,
            },
        };
        Some(format!("{}{heading}", mdlinks::relative(&dir(self.viewing), &path)))
    }

    /// Inside a copy, `![[picture.png]]` is the picture.
    fn picture(&self, from: &str, target: &str) -> Option<String> {
        if self.open.is_empty() {
            return None;
        }
        let name = target.split('#').next().unwrap_or(target).trim();
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        if !["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "avif"].contains(&ext.as_str()) {
            return None;
        }
        let path = self.sources.resolve(from, name).ok()?;
        let src = mdlinks::relative_link(self.viewing, &path);
        let alt = name.rsplit('/').next().unwrap_or(name).replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
        Some(format!("<img src=\"{src}\" alt=\"{alt}\">"))
    }
}

fn attribute(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "---\neditor: page\n---\n\n# Title\n\nFirst **para**\ngoes on ^p1\n\n## Head ^h1\n\n- one ^i1\n  - two ^i2\n- three\n\n| a |\n| - |\n| 1 |\n\n^t1\n\n> [!NOTE]\n> quoted\n\n^q1\n\n```js\nx ^no\n```\n\n^c1\n\n<div class=\"nd-columns\">\n\n<div class=\"nd-column\">\n\nleft ^l1\n\n</div>\n\n<div class=\"nd-column\">\n\nright\n\n</div>\n\n</div>\n\n^w1\n";

    #[test]
    fn every_kind_of_block_is_found_by_its_id() {
        let get = |id: &str| find(NOTE, id).map(|f| f.1);
        assert_eq!(get("p1").as_deref(), Some("First **para**\ngoes on"));
        assert_eq!(get("h1").as_deref(), Some("## Head"));
        assert_eq!(get("i1").as_deref(), Some("- one\n  - two"));
        assert_eq!(get("i2").as_deref(), Some("- two"));
        assert_eq!(get("t1").as_deref(), Some("| a |\n| - |\n| 1 |"));
        assert_eq!(get("q1").as_deref(), Some("> [!NOTE]\n> quoted"));
        assert_eq!(get("c1").as_deref(), Some("```js\nx ^no\n```"));
        assert_eq!(get("l1").as_deref(), Some("left"));
        let columns = get("w1").unwrap();
        assert!(columns.starts_with("<div class=\"nd-columns\">") && columns.ends_with("</div>") && columns.contains("left\n"), "{columns}");
        assert_eq!(get("no"), None);
        assert_eq!(get("zz"), None);
        assert_eq!(find("a ^x\r\n\r\nb ^y\r\n", "y"), Some((3, "b".into())));
    }

    #[test]
    fn an_id_is_written_in_the_form_of_the_block() {
        let text = "# T\n\npara\n\n- item\n  more\n  - sub\n\n| a |\n| - |\ntail\n\n> q\n";
        let items = list(text);
        let at = |start: &str| items.iter().find(|b| b.text.starts_with(start)).unwrap().line;
        for (start, expect) in [
            ("para", "para ^ID\n"),
            ("item", "- item\n  more ^ID\n  - sub"),
            ("sub", "- sub ^ID\n"),
            ("| a |", "tail\n\n^ID\n"),
            ("q", "> q\n\n^ID"),
            ("T", "# T ^ID\n"),
        ] {
            let (next, id) = give_id(text, at(start)).unwrap();
            let next = next.unwrap().replace(&id, "ID");
            assert!(next.contains(expect), "{start}: {next}");
            assert_eq!(id.len(), 6);
            assert!(id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
        }
        assert_eq!(give_id("x ^mine\n", 1), Some((None, "mine".into())));
        assert_eq!(give_id("a\r\n\r\nb\r\n", 3).unwrap().0.unwrap().matches("\r\n").count(), 3);
    }

    struct Files(Vec<(&'static str, &'static str)>);
    impl Sources for Files {
        fn resolve(&self, from: &str, name: &str) -> Result<String, String> {
            let name = if name.is_empty() { from } else { name };
            self.0.iter().map(|f| f.0).find(|p| *p == name || p.trim_end_matches(".md") == name || p.ends_with(&format!("/{name}"))).map(String::from).ok_or_else(|| format!("There is no note \u{201c}{name}\u{201d} <here>"))
        }
        fn read(&self, path: &str) -> Result<String, String> {
            self.0.iter().find(|f| f.0 == path).map(|f| f.1.to_string()).ok_or_else(|| "gone".into())
        }
    }

    /// Names are looked for beside the note that says them, then from the top.
    struct Folders(Files);
    impl Sources for Folders {
        fn resolve(&self, from: &str, name: &str) -> Result<String, String> {
            if name.is_empty() {
                return Ok(from.into());
            }
            let dir = from.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
            [format!("{dir}{name}"), format!("{dir}{name}.md"), name.to_string(), format!("{name}.md")]
                .into_iter()
                .find(|p| (self.0).0.iter().any(|f| f.0 == p))
                .ok_or_else(|| "not there".into())
        }
        fn read(&self, path: &str) -> Result<String, String> {
            self.0.read(path)
        }
    }

    #[test]
    fn links_in_a_copy_lead_where_they_led_in_its_note() {
        let files = Folders(Files(vec![
            ("a/b/src.md", "See [[near]], [[near#Part|here]], [[new one]], [[#Head]] and ![[near]] ^x\n\n![[deeper/d#^y]] ^z\n"),
            ("a/b/near.md", ""),
            ("a/b/deeper/d.md", "[[leaf]] ^y\n"),
            ("a/b/deeper/leaf.md", ""),
        ]));
        let mut copies = Copies::new(&files, "a/view.md", markdown::render_copy);
        let html = copies.block("a/view.md", "a/b/src", "x").html;
        for expect in ["data-wikilink=\"b/near.md\"", "data-wikilink=\"b/near.md#Part\"", "data-wikilink=\"a/b/new one\"", "data-wikilink=\"b/src.md#Head\""] {
            assert!(html.contains(expect), "{expect}: {html}");
        }
        assert!(html.contains("data-embed=\"b/near.md\""), "{html}");
        // A copy inside the copy sees to its own links, once.
        let nested = copies.block("a/view.md", "a/b/src", "z").html;
        assert!(nested.contains("data-wikilink=\"b/deeper/leaf.md\""), "{nested}");
        // Seen from the note's own folder nothing is rewritten.
        let same = Copies::new(&files, "a/b/view.md", markdown::render_copy).block("a/b/view.md", "src", "x").html;
        assert!(same.contains("data-wikilink=\"near\"") && same.contains("data-wikilink=\"new one\""), "{same}");
    }

    #[test]
    fn a_task_block_is_found_by_either_of_its_ids() {
        let text = "- [ ] t ^own ^gt-ab12cd\n- [ ] u ^gt-zz99zz\n";
        assert_eq!(find(text, "own").unwrap(), (1, "- [ ] t".to_string()));
        assert_eq!(find(text, "gt-ab12cd").unwrap(), (1, "- [ ] t".to_string()));
        assert_eq!(find(text, "gt-zz99zz").unwrap().0, 2);
        assert_eq!(list(text).iter().map(|b| b.id.clone()).collect::<Vec<_>>(), [Some("own".into()), None]);
        assert_eq!(give_id(text, 1), Some((None, "own".into())));
        let (next, id) = give_id(text, 2).unwrap();
        assert_eq!(next.unwrap(), text.replace("^gt-zz99zz", &format!("^{id} ^gt-zz99zz")));
    }

    #[test]
    fn copies_are_drawn_and_loops_are_cut() {
        let files = Files(vec![
            ("a.md", "A says ![[sub/b#^b1]] ^a1\n\n![[a#^self]]\n\nme ![[#^self]] ^self\n"),
            ("sub/b.md", "![[a#^a1]] <script>alert(1)</script> ![p](pic.png) [x](javascript:alert(1)) ^b1\n"),
        ]);
        let mut copies = Copies::new(&files, "view.md", markdown::render_copy);
        let block = copies.block("view.md", "a", "a1");
        assert_eq!(block.error, None);
        assert_eq!((block.path.as_str(), block.line), ("a.md", 1));
        assert!(block.html.contains("A says") && block.html.contains("contains a copy of itself"), "{}", block.html);
        assert!(block.html.contains("&lt;script&gt;") && !block.html.contains("<script") && !block.html.contains("javascript:"), "{}", block.html);
        assert!(block.html.contains("src=\"sub/pic.png\""), "{}", block.html);
        assert!(!block.html.contains("^b1"), "{}", block.html);
        assert_eq!(block.markdown, "A says ![[sub/b#^b1]]");
        let own = copies.block("a.md", "", "self");
        assert!(own.html.contains("contains a copy of itself"), "{}", own.html);
        let gone = copies.block("view.md", "nope", "x");
        assert!(gone.error.is_some() && gone.html.contains("&lt;here&gt;"), "{}", gone.html);
        assert!(copies.block("view.md", "a", "zz").error.unwrap().contains("^zz"));
    }

    #[test]
    fn a_chain_of_copies_stops() {
        let files = Files(vec![("n.md", "![[#^b]] ^a\n\n![[#^c]] ^b\n\n![[#^d]] ^c\n\n![[#^e]] ^d\n\n![[#^f]] ^e\n\nend ^f\n")]);
        let block = Copies::new(&files, "n.md", markdown::render_copy).block("n.md", "", "a");
        assert!(block.html.contains("too deeply") && !block.html.contains(">end<"), "{}", block.html);
    }
}
