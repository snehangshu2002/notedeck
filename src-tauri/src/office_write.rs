//! Writes Word, PowerPoint and PDF files from Markdown, and replaces text inside existing Word and
//! PowerPoint files. The rest of the app only reads these formats.
//!
//! The Markdown is parsed once into a small tree (`Doc`) that the three writers share. The Office
//! files are written by hand as OOXML: the crates that do it bring in a set of image
//! codecs. The PDF goes through LaTeX, and because the Markdown may come from anyone, its text
//! never reaches TeX unescaped (see `tex_text` and `safe_math`).

pub mod slide_edit;
pub mod word_edit;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::{Cursor, Read, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use comrak::nodes::{AstNode, ListType, NodeValue, TableAlignment};
use comrak::{parse_document, Arena};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

/// Bytes of an image named in the Markdown, or None when it isn't available. The caller enforces access.
pub type Images<'a> = &'a dyn Fn(&str) -> Option<Vec<u8>>;

pub struct PdfOptions<'a> {
    /// Typeset formulas; otherwise they appear as their source.
    pub typeset_math: bool,
    pub engine_setting: &'a str,
    pub cache_dir: &'a Path,
}

pub struct Replace {
    pub old: String,
    pub new: String,
    /// Replace every occurrence; otherwise `old` must be there exactly once.
    pub all: bool,
}

// ------------------------------------------------------------------ the parsed Markdown

/// Deepest nesting kept. What is deeper is flattened to text, so that hostile input can't exhaust
/// the stack: everything below walks the tree recursively.
const MAX_BLOCK_DEPTH: usize = 24;
const MAX_INLINE_DEPTH: usize = 32;

#[derive(Clone, Debug, Default, PartialEq)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    sup: bool,
    mark: bool,
    /// Where it links to, already checked by `link_target`.
    link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Inline {
    Text(String, Style),
    Break,
    Image { url: String, alt: String },
    Math { src: String, display: bool },
    /// Reference to a footnote, counted from 1.
    Note(usize),
}

type Inlines = Vec<Inline>;

#[derive(Clone, Debug)]
enum Block {
    Heading(u8, Inlines),
    Para(Inlines),
    Code(String),
    Quote(Vec<Block>),
    List { ordered: bool, start: usize, items: Vec<Item> },
    Table { aligns: Vec<TableAlignment>, rows: Vec<Vec<Inlines>> },
    Rule,
    Math(String),
}

#[derive(Clone, Debug)]
struct Item {
    /// For task lists: ticked or not.
    task: Option<bool>,
    blocks: Vec<Block>,
}

struct Doc {
    blocks: Vec<Block>,
    /// Paragraphs of each footnote.
    notes: Vec<Vec<Inlines>>,
}

fn plain(s: impl Into<String>) -> Inline {
    Inline::Text(s.into(), Style::default())
}

fn bold(s: impl Into<String>) -> Inline {
    Inline::Text(s.into(), Style { bold: true, ..Default::default() })
}

/// Deepest nesting the Markdown may have on the face of it (see `parse`).
const MAX_MARKS: usize = 200_000;

/// comrak goes through the finished tree recursively, and a line of `>>>>>…` nests as deep as it is
/// long, which would end the app with a stack overflow. So it runs on a thread with a stack that
/// fits the most nesting `markdown` can have. (The memory is only reserved, not used.)
fn parse(markdown: &str) -> Result<Doc, String> {
    let blocks = markdown.lines().map(|l| l.bytes().take_while(|b| b" \t>-+*.)".contains(b) || b.is_ascii_digit()).filter(|b| *b != b' ').count()).max().unwrap_or(0);
    let (mut inlines, mut here) = (0, 0);
    for l in markdown.lines() {
        here = if l.trim().is_empty() { 0 } else { here + l.bytes().filter(|b| b"*_~^[".contains(b)).count() };
        inlines = inlines.max(here);
    }
    let marks = blocks + inlines;
    if marks > MAX_MARKS {
        return Err("The Markdown is nested too deeply.".into());
    }
    std::thread::scope(|s| {
        let run = std::thread::Builder::new().stack_size((8 << 20) + marks * 2048).spawn_scoped(s, || parse_here(markdown));
        run.map_err(|e| format!("The Markdown could not be read: {e}"))?.join().map_err(|_| "The Markdown could not be read.".to_string())
    })
}

fn parse_here(markdown: &str) -> Doc {
    let text = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let mut options = crate::markdown::options();
    // Quotes and dashes stay as written, so that a later `replace_text` finds them.
    options.parse.smart = false;
    let arena = Arena::new();
    let root = parse_document(&arena, text, &options);
    let mut notes = Vec::new();
    let mut blocks = Vec::new();
    for node in root.children() {
        // comrak puts the footnotes that are used last, in the order of their numbers.
        if matches!(node.data.borrow().value, NodeValue::FootnoteDefinition(_)) {
            let mut inner = Vec::new();
            for c in node.children() {
                block(c, 1, false, &mut inner);
            }
            let mut paras = Vec::new();
            flatten(&inner, &mut paras);
            notes.push(paras);
        } else {
            block(node, 0, false, &mut blocks);
        }
    }
    Doc { blocks, notes }
}

/// All text below a node, without recursion.
fn deep_text<'a>(node: &'a AstNode<'a>) -> String {
    let mut out = String::new();
    for n in node.descendants() {
        match &n.data.borrow().value {
            NodeValue::Text(t) | NodeValue::HtmlInline(t) => out.push_str(t),
            NodeValue::Code(c) => out.push_str(&c.literal),
            NodeValue::CodeBlock(c) => out.push_str(&c.literal),
            NodeValue::HtmlBlock(h) => out.push_str(&h.literal),
            NodeValue::Math(m) => out.push_str(&m.literal),
            NodeValue::SoftBreak | NodeValue::LineBreak | NodeValue::Paragraph | NodeValue::Item(_) | NodeValue::TableCell => out.push(' '),
            _ => {}
        }
    }
    clean(out.trim())
}

/// Text on one line without control characters.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_whitespace() && c != '\u{a0}' && c != '\u{3000}' { ' ' } else { c }).filter(|c| !c.is_control()).collect()
}

fn block<'a>(node: &'a AstNode<'a>, depth: usize, quoted: bool, out: &mut Vec<Block>) {
    if depth > MAX_BLOCK_DEPTH {
        out.push(Block::Para(vec![plain(deep_text(node))]));
        return;
    }
    let value = node.data.borrow().value.clone();
    let inner = |out: &mut Vec<Block>| {
        for c in node.children() {
            block(c, depth + 1, false, out);
        }
    };
    match value {
        NodeValue::FrontMatter(_) => {}
        NodeValue::Heading(h) => out.push(Block::Heading(h.level.clamp(1, 6), paragraph(node, false))),
        NodeValue::Paragraph => {
            let p = paragraph(node, quoted);
            match &p[..] {
                [] => {}
                [Inline::Math { src, display: true }] => out.push(Block::Math(src.clone())),
                _ => out.push(Block::Para(p)),
            }
        }
        NodeValue::ThematicBreak => out.push(Block::Rule),
        NodeValue::CodeBlock(c) => {
            let text = c.literal.trim_end_matches(['\n', '\r']).to_string();
            if c.info.trim().eq_ignore_ascii_case("math") {
                out.push(Block::Math(text));
            } else {
                out.push(Block::Code(text));
            }
        }
        NodeValue::HtmlBlock(h) => {
            let low = h.literal.to_ascii_lowercase();
            if low.contains("<script") || low.contains("<style") {
                out.push(Block::Code(h.literal.trim_end().to_string()));
                return;
            }
            let mut line = Vec::new();
            for i in html_inlines(&h.literal, &Style::default()) {
                if i == Inline::Break {
                    out.extend(Some(tidy(std::mem::take(&mut line))).filter(|l| !l.is_empty()).map(Block::Para));
                } else {
                    line.push(i);
                }
            }
            out.extend(Some(tidy(line)).filter(|l| !l.is_empty()).map(Block::Para));
        }
        NodeValue::BlockQuote | NodeValue::MultilineBlockQuote(_) => {
            let mut blocks = Vec::new();
            for (i, c) in node.children().enumerate() {
                block(c, depth + 1, i == 0, &mut blocks);
            }
            out.push(Block::Quote(blocks));
        }
        NodeValue::List(l) => {
            let mut items = Vec::new();
            for c in node.children() {
                let task = match c.data.borrow().value {
                    NodeValue::TaskItem(mark) => Some(mark.is_some()),
                    _ => None,
                };
                let mut blocks = Vec::new();
                for b in c.children() {
                    block(b, depth + 1, false, &mut blocks);
                }
                items.push(Item { task, blocks });
            }
            out.push(Block::List { ordered: l.list_type == ListType::Ordered, start: l.start, items });
        }
        NodeValue::Table(t) => {
            let rows = node.children().map(|r| r.children().map(|c| paragraph(c, false)).collect()).collect();
            out.push(Block::Table { aligns: t.alignments, rows });
        }
        NodeValue::FootnoteDefinition(_) => inner(out),
        v if v.block() => inner(out),
        _ => out.push(Block::Para(vec![plain(deep_text(node))])),
    }
}

/// The text of a paragraph, heading or table cell. `callout`: it may start with `[!note] Title`.
fn paragraph<'a>(node: &'a AstNode<'a>, callout: bool) -> Inlines {
    let mut raw = Vec::new();
    for c in node.children() {
        inline(c, &Style::default(), 0, &mut raw);
    }
    let mut raw = merge(raw);
    strip_sync_id(&mut raw);
    if callout {
        callout_title(&mut raw);
    }
    tidy(raw)
}

fn merge(raw: Inlines) -> Inlines {
    let mut out: Inlines = Vec::with_capacity(raw.len());
    for i in raw {
        match (out.last_mut(), i) {
            (Some(Inline::Text(a, sa)), Inline::Text(b, sb)) if *sa == sb => a.push_str(&b),
            (_, i) => out.push(i),
        }
    }
    out
}

/// Joined runs on one line, without space around them.
fn tidy(raw: Inlines) -> Inlines {
    let mut out: Inlines = merge(raw)
        .into_iter()
        .map(|i| match i {
            Inline::Text(t, s) => Inline::Text(clean(&t), s),
            i => i,
        })
        .collect();
    if let Some(Inline::Text(t, _)) = out.first_mut() {
        *t = t.trim_start_matches(' ').to_string();
    }
    if let Some(Inline::Text(t, _)) = out.last_mut() {
        *t = t.trim_end_matches(' ').to_string();
    }
    out.retain(|i| !matches!(i, Inline::Text(t, _) if t.is_empty()));
    out
}

/// Take off the ID that links a task to Google (` ^gt-xxxxxx`), as the reading view does.
fn strip_sync_id(raw: &mut Inlines) {
    let first_line = raw.iter().position(|i| matches!(i, Inline::Break) || matches!(i, Inline::Text(t, _) if t.contains('\n'))).unwrap_or(raw.len().saturating_sub(1));
    for i in [Some(first_line), first_line.checked_sub(1)].into_iter().flatten() {
        let Some(Inline::Text(t, _)) = raw.get_mut(i) else { continue };
        let end = t.find('\n').unwrap_or(t.len());
        let line = t[..end].trim_end();
        let Some(at) = line.rfind("^gt-") else { continue };
        let id = &line[at + 4..];
        let ours = id.len() == 6 && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        if ours && (at == 0 || line[..at].ends_with([' ', '\t'])) {
            let mut kept = line[..at].trim_end();
            if let Some((text, _)) = notedeck_types::page::split_block_id(kept).filter(|(_, own)| !notedeck_types::page::is_sync_id(own)) {
                kept = text;
            }
            *t = format!("{kept}{}", &t[end..]);
            return;
        }
    }
}

/// `[!warning] Mind the gap` becomes a bold “Warning: Mind the gap” line.
fn callout_title(raw: &mut Inlines) {
    let Some(Inline::Text(t, _)) = raw.first_mut() else { return };
    let Some(end) = t.strip_prefix("[!").and_then(|r| r.find(']')).map(|e| e + 2) else { return };
    let name = &t[2..end];
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return;
    }
    let mut label = name.to_ascii_lowercase();
    label[..1].make_ascii_uppercase();
    let rest = t[end + 1..].trim_start_matches(['-', '+']).to_string();
    let (title, body) = match rest.split_once('\n') {
        Some((a, b)) => (a.trim().to_string(), Some(b.to_string())),
        None => (rest.trim_start().to_string(), None),
    };
    if !title.is_empty() {
        label = format!("{label}: {title}");
    }
    let mut head = vec![bold(label)];
    if let Some(body) = body {
        head.push(Inline::Break);
        head.push(plain(body));
    }
    raw.splice(0..1, head);
}

fn inline<'a>(node: &'a AstNode<'a>, style: &Style, depth: usize, out: &mut Inlines) {
    if depth > MAX_INLINE_DEPTH {
        out.push(Inline::Text(deep_text(node), style.clone()));
        return;
    }
    let value = node.data.borrow().value.clone();
    let inner = |s: Style, out: &mut Inlines| {
        for c in node.children() {
            inline(c, &s, depth + 1, out);
        }
    };
    match value {
        NodeValue::Text(t) => marks(&t, style, out),
        // Becomes a space in `tidy`; the callout title ends here.
        NodeValue::SoftBreak => out.push(Inline::Text("\n".into(), style.clone())),
        NodeValue::LineBreak => out.push(Inline::Break),
        NodeValue::Code(c) => out.push(Inline::Text(c.literal, Style { code: true, ..style.clone() })),
        NodeValue::HtmlInline(h) => out.extend(html_inlines(&h, style)),
        NodeValue::Emph => inner(Style { italic: true, ..style.clone() }, out),
        NodeValue::Strong => inner(Style { bold: true, ..style.clone() }, out),
        NodeValue::Strikethrough => inner(Style { strike: true, ..style.clone() }, out),
        NodeValue::Superscript => inner(Style { sup: true, ..style.clone() }, out),
        NodeValue::Link(l) => {
            let link = link_target(&l.url);
            let shown = link.is_some();
            inner(Style { link, ..style.clone() }, out);
            // A target that can't be a link in the file isn't lost.
            if !shown && !l.url.is_empty() && !l.url.starts_with('#') {
                out.push(Inline::Text(format!(" ({})", l.url), style.clone()));
            }
        }
        NodeValue::Image(l) => out.push(Inline::Image { url: l.url, alt: deep_text(node) }),
        NodeValue::Math(m) => out.push(Inline::Math { src: m.literal, display: m.display_math }),
        NodeValue::FootnoteReference(r) => out.push(Inline::Note(r.ref_num.max(1) as usize)),
        _ => inner(style.clone(), out),
    }
}

/// Text with `==highlights==` and `![[embeds]]`, which comrak leaves in it.
fn marks(text: &str, style: &Style, out: &mut Inlines) {
    let mut rest = text;
    let mut from = 0;
    loop {
        let (hl, em) = (rest[from..].find("=="), rest[from..].find("![["));
        let Some(at) = hl.into_iter().chain(em).min().map(|p| p + from) else { break };
        let embed = em.map(|p| p + from) == Some(at);
        let (open, close) = if embed { (3, "]]") } else { (2, "==") };
        let inner = &rest[at + open..];
        let body = inner.find(close).map(|n| &inner[..n]).filter(|b| !b.trim().is_empty() && (embed || !b.starts_with([' ', '=']) && !b.ends_with(' ')));
        let Some(body) = body else {
            from = at + open;
            continue;
        };
        if at > 0 {
            out.push(Inline::Text(rest[..at].to_string(), style.clone()));
        }
        if embed {
            let (target, label) = body.split_once('|').unwrap_or((body, body));
            let ext = target.rsplit_once('.').map(|(_, e)| e.trim().to_ascii_lowercase()).unwrap_or_default();
            if crate::docx::IMAGE_EXTS.contains(&ext.as_str()) {
                out.push(Inline::Image { url: target.trim().to_string(), alt: label.trim().to_string() });
            } else {
                out.push(Inline::Text(label.trim().to_string(), style.clone()));
            }
        } else {
            out.push(Inline::Text(body.to_string(), Style { mark: true, ..style.clone() }));
        }
        rest = &inner[body.len() + 2..];
        from = 0;
    }
    if !rest.is_empty() {
        out.push(Inline::Text(rest.to_string(), style.clone()));
    }
}

const HTML_TAGS: &str = "a abbr address article aside audio b bdi bdo big body button canvas caption center cite code col colgroup
data dd del details dfn dialog div dl dt em embed fieldset font footer form g h1 h2 h3 h4 h5 h6 head header hr html i iframe input ins kbd
label legend li link main map mark math menu meta meter nav noscript object ol optgroup option output p path picture pre
progress q rect ruby rp rt s samp script section select small source span strike strong style sub summary sup svg table tbody td
template textarea tfoot th thead time title tr track tt u ul var video wbr";

/// The text of raw HTML: tags go (block ends and `<br>` break the line), text and images stay.
fn html_inlines(html: &str, style: &Style) -> Inlines {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut rest = html;
    let flush = |text: &mut String, out: &mut Inlines| {
        if !text.is_empty() {
            out.push(Inline::Text(crate::indexer::decode_entities(&std::mem::take(text)), style.clone()));
        }
    };
    while let Some(at) = rest.find('<') {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with("<!--") {
            let Some(end) = rest.find("-->") else { break };
            rest = &rest[end + 3..];
            continue;
        }
        let tag_like = rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'));
        let Some(end) = rest.find('>').filter(|_| tag_like) else {
            text.push('<');
            rest = &rest[1..];
            continue;
        };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        match name.as_str() {
            "br" => {
                flush(&mut text, &mut out);
                out.push(Inline::Break);
            }
            "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "summary" | "details" | "table" | "ul" | "ol" | "section" | "figure" | "figcaption" | "pre" | "blockquote" => {
                flush(&mut text, &mut out);
                // Inside a paragraph comrak gives single tags: there only <br> breaks.
                if html.len() > tag.len() + 2 {
                    out.push(Inline::Break);
                }
            }
            "td" | "th" => text.push(' '),
            "img" => {
                flush(&mut text, &mut out);
                let url = html_attr(tag, "src").unwrap_or_default();
                let alt = html_attr(tag, "alt").unwrap_or_default();
                out.push(Inline::Image { url, alt });
            }
            // `Vec<String>` outside of code looks like a tag, but it is text.
            n if !n.is_empty() && !HTML_TAGS.split_ascii_whitespace().any(|t| t == n) => {
                let _ = write!(text, "&lt;{tag}&gt;");
            }
            _ => {}
        }
    }
    text.push_str(rest);
    flush(&mut text, &mut out);
    out
}

fn html_attr(tag: &str, name: &str) -> Option<String> {
    let low = tag.to_ascii_lowercase();
    let at = low.find(&format!(" {name}="))? + name.len() + 2;
    let v = &tag[at..];
    let v = match v.chars().next()? {
        q @ ('"' | '\'') => v[1..].split(q).next()?,
        _ => v.split([' ', '/']).next()?,
    };
    Some(crate::indexer::decode_entities(v))
}

/// A link that may go into a file: web, mail and phone addresses, normalised, because Office calls
/// a file with a malformed target damaged. Others (`javascript:`, `file:`, network paths) are not
/// made clickable.
fn link_target(url: &str) -> Option<String> {
    let u = tauri::Url::parse(url.trim()).ok()?;
    matches!(u.scheme(), "http" | "https" | "mailto" | "tel").then(|| percent(u.as_str()))
}

/// `url` with everything encoded that isn't plainly allowed in one.
fn percent(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for b in url.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:/?#@!$&'()*+,;=%".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Blocks as plain paragraphs, for places that take nothing else (footnotes).
fn flatten(blocks: &[Block], out: &mut Vec<Inlines>) {
    for b in blocks {
        match b {
            Block::Heading(_, i) | Block::Para(i) => out.push(i.clone()),
            Block::Code(t) => out.extend(t.lines().map(|l| vec![Inline::Text(clean(l), Style { code: true, ..Default::default() })])),
            Block::Quote(b) => flatten(b, out),
            Block::List { ordered, start, items } => {
                for (n, item) in items.iter().enumerate() {
                    let at = out.len();
                    flatten(&item.blocks, out);
                    if let Some(first) = out.get_mut(at) {
                        first.insert(0, plain(label(*ordered, *start, n, item.task)));
                    }
                }
            }
            Block::Table { rows, .. } => out.extend(table_text(rows)),
            Block::Rule => {}
            Block::Math(src) => out.push(vec![Inline::Math { src: src.clone(), display: true }]),
        }
    }
}

/// What stands before a list item.
fn label(ordered: bool, start: usize, n: usize, task: Option<bool>) -> String {
    match task {
        Some(true) => "☒ ".into(),
        Some(false) => "☐ ".into(),
        None if ordered => format!("{}. ", start.saturating_add(n)),
        None => "• ".into(),
    }
}

/// A table that doesn't fit as one, as a paragraph per cell: “Header: cell”.
fn table_text(rows: &[Vec<Inlines>]) -> Vec<Inlines> {
    let Some((head, body)) = rows.split_first() else { return vec![] };
    if body.is_empty() {
        return head.clone();
    }
    let mut out = Vec::new();
    for row in body {
        for (i, cell) in row.iter().enumerate().filter(|(_, c)| !c.is_empty()) {
            let mut p: Inlines = head.get(i).map(|h| embolden(h)).unwrap_or_default();
            if !p.is_empty() {
                p.push(bold(": "));
            }
            p.extend(cell.iter().cloned());
            out.push(p);
        }
    }
    out
}

fn embolden(i: &[Inline]) -> Inlines {
    i.iter()
        .map(|i| match i {
            Inline::Text(t, s) => Inline::Text(t.clone(), Style { bold: true, ..s.clone() }),
            i => i.clone(),
        })
        .collect()
}

/// Text of a run of inlines, for metadata and for measuring.
fn text_of(inl: &[Inline]) -> String {
    let mut s = String::new();
    for i in inl {
        match i {
            Inline::Text(t, _) => s.push_str(t),
            Inline::Break => s.push(' '),
            Inline::Image { alt, .. } => s.push_str(alt),
            Inline::Math { src, .. } => s.push_str(src),
            Inline::Note(_) => {}
        }
    }
    s
}

/// Share of the width each column gets, by its longest cell (adding up to 1).
fn column_shares(rows: &[Vec<Inlines>]) -> Vec<f64> {
    let n = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let mut w = vec![6.0f64; n];
    for row in rows {
        for (i, c) in row.iter().enumerate() {
            w[i] = w[i].max(text_of(c).chars().count().min(48) as f64);
        }
    }
    let sum: f64 = w.iter().sum();
    w.iter().map(|v| v / sum).collect()
}

/// The title to print: none when the text starts with a heading of its own.
fn shown_title<'a>(title: &'a str, doc: &Doc) -> Option<&'a str> {
    let title = title.trim();
    (!title.is_empty() && !matches!(doc.blocks.first(), Some(Block::Heading(..)))).then_some(title)
}

// ------------------------------------------------------------------ images

struct Picture {
    ext: &'static str,
    bytes: Vec<u8>,
    w: u32,
    h: u32,
}

/// Pictures used in one file, each stored once.
struct Pictures<'a> {
    source: Images<'a>,
    exts: &'static [&'static str],
    by_url: HashMap<String, Option<usize>>,
    list: Vec<Picture>,
}

impl<'a> Pictures<'a> {
    fn new(source: Images<'a>, exts: &'static [&'static str]) -> Self {
        Pictures { source, exts, by_url: HashMap::new(), list: Vec::new() }
    }

    /// Index of the picture at `url`, or None when it is missing or of a kind the file can't hold.
    fn get(&mut self, url: &str) -> Option<usize> {
        if let Some(known) = self.by_url.get(url) {
            return *known;
        }
        let bytes = match url.strip_prefix("data:") {
            Some(data) => data.split_once(";base64,").and_then(|(_, b)| base64::engine::general_purpose::STANDARD.decode(b.trim()).ok()),
            None => (self.source)(url),
        };
        let found = bytes.and_then(|bytes| {
            let (ext, w, h) = image_info(&bytes).filter(|i| self.exts.contains(&i.0))?;
            self.list.push(Picture { ext, bytes, w, h });
            Some(self.list.len() - 1)
        });
        self.by_url.insert(url.to_string(), found);
        found
    }
}

/// What to print for a picture that isn't there.
fn missing_image(url: &str, alt: &str) -> String {
    let name = if alt.trim().is_empty() && !url.starts_with("data:") { url.rsplit(['/', '\\']).next().unwrap_or(url) } else { alt };
    format!("[Image: {}]", clean(name.trim()))
}

/// Kind and size in pixels, from the file's own header.
fn image_info(b: &[u8]) -> Option<(&'static str, u32, u32)> {
    let be = |i: usize| Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?));
    let be16 = |i: usize| Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?) as u32);
    let le16 = |i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as u32);
    let le = |i: usize| Some(i32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?).unsigned_abs());
    let info = if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("png", be(16)?, be(20)?)
    } else if b.starts_with(b"GIF8") {
        ("gif", le16(6)?, le16(8)?)
    } else if b.starts_with(b"BM") {
        ("bmp", le(18)?, le(22)?)
    } else if b.starts_with(&[0xff, 0xd8]) {
        let mut i = 2;
        loop {
            if *b.get(i)? != 0xff {
                return None;
            }
            match *b.get(i + 1)? {
                0xff => i += 1,
                0x01 | 0xd0..=0xd8 => i += 2,
                // A start-of-frame marker holds the size.
                0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => break ("jpeg", be16(i + 7)?, be16(i + 5)?),
                0xd9 | 0xda => return None,
                _ => i += 2 + (be16(i + 2)? as usize).max(2),
            }
        }
    } else {
        return None;
    };
    (info.1 > 0 && info.2 > 0 && info.1 <= 100_000 && info.2 <= 100_000).then_some(info)
}

/// Size of a picture at 96 dpi in units of `per_px`, made to fit.
fn fit_size(p: &Picture, per_px: f64, max_w: f64, max_h: f64) -> (f64, f64) {
    let (w, h) = (p.w as f64 * per_px, p.h as f64 * per_px);
    let s = (max_w / w).min(max_h / h).min(1.0);
    (w * s, h * s)
}

// ------------------------------------------------------------------ OOXML packages

const XML_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const NS_R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const NS_A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const NS_PIC: &str = "http://schemas.openxmlformats.org/drawingml/2006/picture";

/// Escaped for XML text and attributes, without the characters XML can't hold.
fn xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
            c => out.push(c),
        }
    }
    out
}

/// Relationships of one part.
#[derive(Default)]
struct Rels {
    list: Vec<(String, String, bool)>,
}

impl Rels {
    /// Id of the relationship to `target`; `kind` is the last part of its type URI.
    fn add(&mut self, kind: &str, target: &str, external: bool) -> String {
        let new = (kind.to_string(), target.to_string(), external);
        let i = self.list.iter().position(|r| *r == new).unwrap_or_else(|| {
            self.list.push(new);
            self.list.len() - 1
        });
        format!("rId{}", i + 1)
    }

    fn xml(&self) -> String {
        let mut s = format!("{XML_HEAD}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">");
        for (i, (kind, target, external)) in self.list.iter().enumerate() {
            let base = if kind == "metadata/core-properties" { "http://schemas.openxmlformats.org/package/2006/relationships" } else { NS_R };
            let mode = if *external { " TargetMode=\"External\"" } else { "" };
            let _ = write!(s, "<Relationship Id=\"rId{}\" Type=\"{base}/{kind}\" Target=\"{}\"{mode}/>", i + 1, xml(target));
        }
        s + "</Relationships>"
    }
}

struct Package {
    /// Name, content type (None for relationships, which have a default) and bytes.
    parts: Vec<(String, Option<&'static str>, Vec<u8>)>,
}

impl Package {
    fn new(title: &str, main: &str, app: &str) -> Self {
        let mut rels = Rels::default();
        rels.add("officeDocument", main, false);
        rels.add("metadata/core-properties", "docProps/core.xml", false);
        rels.add("extended-properties", "docProps/app.xml", false);
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let core = format!(
            "{XML_HEAD}<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"><dc:title>{}</dc:title><dcterms:created xsi:type=\"dcterms:W3CDTF\">{now}</dcterms:created><dcterms:modified xsi:type=\"dcterms:W3CDTF\">{now}</dcterms:modified></cp:coreProperties>",
            xml(&clean(title.trim()))
        );
        let app = format!("{XML_HEAD}<Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\"><Application>{app}</Application></Properties>");
        let mut p = Package { parts: Vec::new() };
        p.rels("_rels/.rels", &rels);
        p.part("docProps/core.xml", "application/vnd.openxmlformats-package.core-properties+xml", core);
        p.part("docProps/app.xml", "application/vnd.openxmlformats-officedocument.extended-properties+xml", app);
        p
    }

    fn part(&mut self, name: &str, content_type: &'static str, xml: String) {
        self.parts.push((name.into(), Some(content_type), xml.into_bytes()));
    }

    fn rels(&mut self, name: &str, rels: &Rels) {
        self.parts.push((name.into(), None, rels.xml().into_bytes()));
    }

    fn pictures(&mut self, dir: &str, list: Vec<Picture>) {
        for (i, p) in list.into_iter().enumerate() {
            self.parts.push((format!("{dir}/image{}.{}", i + 1, p.ext), None, p.bytes));
        }
    }

    fn finish(self) -> Result<Vec<u8>, String> {
        let mut types = format!("{XML_HEAD}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/>");
        for ext in ["png", "jpeg", "gif", "bmp"] {
            if self.parts.iter().any(|p| p.0.rsplit('.').next() == Some(ext)) {
                let _ = write!(types, "<Default Extension=\"{ext}\" ContentType=\"image/{ext}\"/>");
            }
        }
        for (name, ty, _) in &self.parts {
            if let Some(ty) = ty {
                let _ = write!(types, "<Override PartName=\"/{name}\" ContentType=\"{ty}\"/>");
            }
        }
        types.push_str("</Types>");
        let write = || -> zip::result::ZipResult<Vec<u8>> {
            let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
            let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("[Content_Types].xml", opts)?;
            zip.write_all(types.as_bytes())?;
            for (name, _, bytes) in &self.parts {
                zip.start_file(name.as_str(), opts)?;
                zip.write_all(bytes)?;
            }
            Ok(zip.finish()?.into_inner())
        };
        write().map_err(|e| format!("The file could not be put together: {e}"))
    }
}

// ------------------------------------------------------------------ Word

const EMU_PER_PX: f64 = 9525.0;
const NS_W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
/// Text width of an A4 page with the margins below, in twips.
const DOCX_WIDTH: i32 = 9026;
/// `w:abstractNum` ids of bulleted and numbered lists.
const BULLETS: usize = 1;
const NUMBERS: usize = 2;

/// Where a block stands: inside how many lists and quotes.
#[derive(Clone, Copy, Default)]
struct Place {
    lists: i32,
    quotes: i32,
}

impl Place {
    fn indent(self) -> i32 {
        self.lists.min(8) * 500 + self.quotes.min(4) * 300
    }
}

struct Docx<'a> {
    body: String,
    rels: Rels,
    pics: Pictures<'a>,
    /// First number of each numbered list, whose `w:num` id is its position + 2 (1 is the bullets).
    lists: Vec<(i32, usize)>,
    drawings: usize,
    /// Footnotes already referred to: Word wants one reference for each.
    noted: BTreeSet<usize>,
    notes: usize,
}

impl Docx<'_> {
    fn runs(&mut self, inl: &[Inline], out: &mut String) {
        for i in inl {
            match i {
                Inline::Text(t, s) => {
                    let run = format!("<w:r>{}<w:t xml:space=\"preserve\">{}</w:t></w:r>", docx_rpr(s), xml(t));
                    match &s.link {
                        Some(url) => {
                            let id = self.rels.add("hyperlink", url, true);
                            let _ = write!(out, "<w:hyperlink r:id=\"{id}\" w:history=\"1\">{run}</w:hyperlink>");
                        }
                        None => out.push_str(&run),
                    }
                }
                Inline::Break => out.push_str("<w:r><w:br/></w:r>"),
                Inline::Math { src, display } => out.push_str(&docx_math(src, *display)),
                Inline::Note(n) if *n <= self.notes && self.noted.insert(*n) => {
                    let _ = write!(out, "<w:r><w:rPr><w:rStyle w:val=\"FootnoteReference\"/></w:rPr><w:footnoteReference w:id=\"{n}\"/></w:r>");
                }
                Inline::Note(n) => {
                    let _ = write!(out, "<w:r><w:rPr><w:vertAlign w:val=\"superscript\"/></w:rPr><w:t>{n}</w:t></w:r>");
                }
                Inline::Image { url, alt } => match self.pics.get(url) {
                    Some(at) => self.picture(at, alt, out),
                    None => {
                        let _ = write!(out, "<w:r><w:rPr><w:i/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>", xml(&missing_image(url, alt)));
                    }
                },
            }
        }
    }

    fn picture(&mut self, at: usize, alt: &str, out: &mut String) {
        let p = &self.pics.list[at];
        let id = self.rels.add("image", &format!("media/image{}.{}", at + 1, p.ext), false);
        self.drawings += 1;
        let n = self.drawings;
        let (w, h) = fit_size(p, EMU_PER_PX, 5_486_400.0, 7_300_000.0);
        let (w, h, alt) = (w.max(1.0) as i64, h.max(1.0) as i64, xml(&clean(alt)));
        let _ = write!(
            out,
            "<w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\"><wp:extent cx=\"{w}\" cy=\"{h}\"/><wp:docPr id=\"{n}\" name=\"Picture {n}\" descr=\"{alt}\"/><a:graphic xmlns:a=\"{NS_A}\"><a:graphicData uri=\"{NS_PIC}\"><pic:pic xmlns:pic=\"{NS_PIC}\"><pic:nvPicPr><pic:cNvPr id=\"{n}\" name=\"Picture {n}\"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed=\"{id}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{w}\" cy=\"{h}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>"
        );
    }

    fn para(&mut self, ppr: &str, inl: &[Inline]) {
        let mut runs = String::new();
        self.runs(inl, &mut runs);
        let _ = write!(self.body, "<w:p><w:pPr>{ppr}</w:pPr>{runs}</w:p>");
    }

    /// Properties of an ordinary paragraph at `at`.
    fn ppr(at: Place) -> String {
        let style = if at.quotes > 0 { "<w:pStyle w:val=\"Quote\"/>" } else if at.lists > 0 { "<w:pStyle w:val=\"ListParagraph\"/>" } else { "" };
        match at.indent() {
            0 => style.to_string(),
            left => format!("{style}<w:ind w:left=\"{left}\"/>"),
        }
    }

    fn blocks(&mut self, blocks: &[Block], at: Place) {
        for b in blocks {
            self.block(b, at);
        }
    }

    fn block(&mut self, b: &Block, at: Place) {
        match b {
            Block::Heading(level, inl) => {
                let ind = if at.indent() > 0 { format!("<w:ind w:left=\"{}\"/>", at.indent()) } else { String::new() };
                self.para(&format!("<w:pStyle w:val=\"Heading{level}\"/>{ind}"), inl);
            }
            Block::Para(inl) => self.para(&Self::ppr(at), inl),
            Block::Math(src) => {
                let m = docx_math(src, true);
                let _ = write!(self.body, "<w:p><w:pPr>{}</w:pPr>{m}</w:p>", Self::ppr(at));
            }
            Block::Code(text) => {
                let lines: Vec<String> = text.split('\n').map(|l| format!("<w:t xml:space=\"preserve\">{}</w:t>", xml(&code_line(l)))).collect();
                let ind = if at.indent() > 0 { format!("<w:ind w:left=\"{}\"/>", at.indent()) } else { String::new() };
                let _ = write!(self.body, "<w:p><w:pPr><w:pStyle w:val=\"Code\"/>{ind}</w:pPr><w:r>{}</w:r></w:p>", lines.join("<w:br/>"));
            }
            Block::Quote(inner) => self.blocks(inner, Place { quotes: at.quotes + 1, ..at }),
            Block::Rule => self.body.push_str("<w:p><w:pPr><w:pBdr><w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"1\" w:color=\"BFBFBF\"/></w:pBdr></w:pPr></w:p>"),
            Block::List { ordered, start, items } => self.list(*ordered, *start, items, at),
            Block::Table { aligns, rows } => self.table(aligns, rows, at),
        }
    }

    fn list(&mut self, ordered: bool, start: usize, items: &[Item], at: Place) {
        let level = at.lists.min(8);
        // A list of its own for each, so that every one starts at its own number.
        let num = if ordered {
            self.lists.push((level, start.min(32_767)));
            self.lists.len() + 1
        } else {
            1
        };
        let inside = Place { lists: at.lists + 1, ..at };
        let style = if at.quotes > 0 { "Quote" } else { "ListParagraph" };
        for item in items {
            let (first, rest) = match item.blocks.split_first() {
                Some((Block::Para(p), rest)) => (p.clone(), rest),
                _ => (vec![], &item.blocks[..]),
            };
            let left = inside.indent();
            let ind = format!("<w:ind w:left=\"{left}\" w:hanging=\"360\"/>");
            if let Some(done) = item.task {
                let mut p = vec![plain(if done { "☒ " } else { "☐ " })];
                p.extend(first);
                self.para(&format!("<w:pStyle w:val=\"{style}\"/>{ind}"), &p);
            } else {
                self.para(&format!("<w:pStyle w:val=\"{style}\"/><w:numPr><w:ilvl w:val=\"{level}\"/><w:numId w:val=\"{num}\"/></w:numPr>{ind}"), &first);
            }
            self.blocks(rest, inside);
        }
    }

    fn table(&mut self, aligns: &[TableAlignment], rows: &[Vec<Inlines>], at: Place) {
        let shares = column_shares(rows);
        // Word allows 63 columns.
        if shares.len() > 60 {
            for p in table_text(rows) {
                self.para(&Self::ppr(at), &p);
            }
            return;
        }
        let width = DOCX_WIDTH - at.indent();
        let widths: Vec<i32> = shares.iter().map(|s| (s * width as f64) as i32).collect();
        let mut t = format!("<w:tbl><w:tblPr><w:tblStyle w:val=\"TableGrid\"/><w:tblW w:w=\"{width}\" w:type=\"dxa\"/><w:tblInd w:w=\"{}\" w:type=\"dxa\"/><w:tblLook w:val=\"0420\" w:firstRow=\"1\" w:lastRow=\"0\" w:firstColumn=\"0\" w:lastColumn=\"0\" w:noHBand=\"0\" w:noVBand=\"1\"/></w:tblPr><w:tblGrid>", at.indent());
        for w in &widths {
            let _ = write!(t, "<w:gridCol w:w=\"{w}\"/>");
        }
        t.push_str("</w:tblGrid>");
        for (r, row) in rows.iter().enumerate() {
            t.push_str(if r == 0 { "<w:tr><w:trPr><w:cantSplit/><w:tblHeader/></w:trPr>" } else { "<w:tr>" });
            for (c, w) in widths.iter().enumerate() {
                let cell = row.get(c).map(|c| if r == 0 { embolden(c) } else { c.clone() }).unwrap_or_default();
                let jc = match aligns.get(c) {
                    Some(TableAlignment::Center) => "<w:jc w:val=\"center\"/>",
                    Some(TableAlignment::Right) => "<w:jc w:val=\"right\"/>",
                    _ => "",
                };
                let shade = if r == 0 { "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F2F2F2\"/>" } else { "" };
                let _ = write!(t, "<w:tc><w:tcPr><w:tcW w:w=\"{w}\" w:type=\"dxa\"/>{shade}</w:tcPr><w:p><w:pPr><w:spacing w:before=\"40\" w:after=\"40\"/>{jc}</w:pPr>");
                self.runs(&cell, &mut t);
                t.push_str("</w:p></w:tc>");
            }
            t.push_str("</w:tr>");
        }
        // The paragraph keeps two tables in a row apart.
        t.push_str("</w:tbl><w:p><w:pPr><w:spacing w:after=\"0\"/></w:pPr></w:p>");
        self.body.push_str(&t);
    }
}

/// A line of code as it is, with tabs as spaces and without control characters.
fn code_line(l: &str) -> String {
    l.replace('\t', "    ").chars().filter(|c| !c.is_control()).collect()
}

fn docx_rpr(s: &Style) -> String {
    let mut r = String::new();
    if s.code {
        r.push_str("<w:rStyle w:val=\"CodeChar\"/>");
    } else if s.link.is_some() {
        r.push_str("<w:rStyle w:val=\"Hyperlink\"/>");
    }
    for (on, tag) in [(s.bold, "<w:b/>"), (s.italic, "<w:i/>"), (s.strike, "<w:strike/>"), (s.mark, "<w:highlight w:val=\"yellow\"/>"), (s.sup, "<w:vertAlign w:val=\"superscript\"/>")] {
        if on {
            r.push_str(tag);
        }
    }
    if r.is_empty() { r } else { format!("<w:rPr>{r}</w:rPr>") }
}

/// Formulas are written as their source: turning LaTeX into Office math is not attempted.
fn math_source(src: &str, display: bool) -> String {
    let d = if display { "$$" } else { "$" };
    format!("{d}{}{d}", clean(src.trim()))
}

fn docx_math(src: &str, display: bool) -> String {
    format!("<w:r><w:rPr><w:rFonts w:ascii=\"Cambria Math\" w:hAnsi=\"Cambria Math\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>", xml(&math_source(src, display)))
}

fn docx_styles() -> String {
    let mut s = format!(
        "{XML_HEAD}<w:styles xmlns:w=\"{NS_W}\"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"Calibri\" w:cs=\"Calibri\"/><w:sz w:val=\"22\"/><w:szCs w:val=\"22\"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after=\"140\" w:line=\"264\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/><w:qFormat/></w:style>"
    );
    for (i, size) in [36, 28, 24, 22, 22, 22].into_iter().enumerate() {
        let n = i + 1;
        let look = if n >= 5 { "<w:i/>" } else { "" };
        let _ = write!(
            s,
            "<w:style w:type=\"paragraph\" w:styleId=\"Heading{n}\"><w:name w:val=\"heading {n}\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:uiPriority w:val=\"9\"/><w:qFormat/><w:pPr><w:keepNext/><w:keepLines/><w:spacing w:before=\"{}\" w:after=\"80\"/><w:outlineLvl w:val=\"{i}\"/></w:pPr><w:rPr><w:b/>{look}<w:color w:val=\"1F3864\"/><w:sz w:val=\"{size}\"/><w:szCs w:val=\"{size}\"/></w:rPr></w:style>",
            if n == 1 { 360 } else { 240 }
        );
    }
    s.push_str(
        "<w:style w:type=\"character\" w:default=\"1\" w:styleId=\"DefaultParagraphFont\"><w:name w:val=\"Default Paragraph Font\"/><w:uiPriority w:val=\"1\"/><w:semiHidden/></w:style>\
<w:style w:type=\"table\" w:default=\"1\" w:styleId=\"TableNormal\"><w:name w:val=\"Normal Table\"/><w:uiPriority w:val=\"99\"/><w:semiHidden/><w:tblPr><w:tblInd w:w=\"0\" w:type=\"dxa\"/><w:tblCellMar><w:top w:w=\"0\" w:type=\"dxa\"/><w:left w:w=\"108\" w:type=\"dxa\"/><w:bottom w:w=\"0\" w:type=\"dxa\"/><w:right w:w=\"108\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Title\"><w:name w:val=\"Title\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:uiPriority w:val=\"10\"/><w:qFormat/><w:pPr><w:spacing w:after=\"240\"/></w:pPr><w:rPr><w:b/><w:color w:val=\"1F3864\"/><w:sz w:val=\"48\"/><w:szCs w:val=\"48\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"ListParagraph\"><w:name w:val=\"List Paragraph\"/><w:basedOn w:val=\"Normal\"/><w:uiPriority w:val=\"34\"/><w:qFormat/><w:pPr><w:spacing w:after=\"60\"/></w:pPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Quote\"><w:name w:val=\"Quote\"/><w:basedOn w:val=\"Normal\"/><w:uiPriority w:val=\"29\"/><w:qFormat/><w:pPr><w:pBdr><w:left w:val=\"single\" w:sz=\"18\" w:space=\"10\" w:color=\"BFBFBF\"/></w:pBdr></w:pPr><w:rPr><w:color w:val=\"595959\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:customStyle=\"1\" w:styleId=\"Code\"><w:name w:val=\"Code\"/><w:basedOn w:val=\"Normal\"/><w:qFormat/><w:pPr><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F2F2F2\"/><w:spacing w:line=\"240\" w:lineRule=\"auto\"/></w:pPr><w:rPr><w:rFonts w:ascii=\"Consolas\" w:hAnsi=\"Consolas\" w:cs=\"Consolas\"/><w:noProof/><w:sz w:val=\"19\"/><w:szCs w:val=\"19\"/></w:rPr></w:style>\
<w:style w:type=\"character\" w:customStyle=\"1\" w:styleId=\"CodeChar\"><w:name w:val=\"Code Char\"/><w:qFormat/><w:rPr><w:rFonts w:ascii=\"Consolas\" w:hAnsi=\"Consolas\" w:cs=\"Consolas\"/><w:noProof/><w:sz w:val=\"20\"/><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F2F2F2\"/></w:rPr></w:style>\
<w:style w:type=\"character\" w:styleId=\"Hyperlink\"><w:name w:val=\"Hyperlink\"/><w:uiPriority w:val=\"99\"/><w:rPr><w:color w:val=\"0563C1\"/><w:u w:val=\"single\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"FootnoteText\"><w:name w:val=\"footnote text\"/><w:basedOn w:val=\"Normal\"/><w:uiPriority w:val=\"99\"/><w:pPr><w:spacing w:after=\"0\" w:line=\"240\" w:lineRule=\"auto\"/></w:pPr><w:rPr><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/></w:rPr></w:style>\
<w:style w:type=\"character\" w:styleId=\"FootnoteReference\"><w:name w:val=\"footnote reference\"/><w:uiPriority w:val=\"99\"/><w:rPr><w:vertAlign w:val=\"superscript\"/></w:rPr></w:style>\
<w:style w:type=\"table\" w:styleId=\"TableGrid\"><w:name w:val=\"Table Grid\"/><w:basedOn w:val=\"TableNormal\"/><w:uiPriority w:val=\"39\"/><w:tblPr><w:tblBorders>",
    );
    for side in ["top", "left", "bottom", "right", "insideH", "insideV"] {
        let _ = write!(s, "<w:{side} w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"BFBFBF\"/>");
    }
    s + "</w:tblBorders></w:tblPr></w:style></w:styles>"
}

fn docx_numbering(lists: &[(i32, usize)]) -> String {
    let mut s = format!("{XML_HEAD}<w:numbering xmlns:w=\"{NS_W}\">");
    for id in [BULLETS, NUMBERS] {
        let _ = write!(s, "<w:abstractNum w:abstractNumId=\"{id}\"><w:multiLevelType w:val=\"hybridMultilevel\"/>");
        for l in 0..9usize {
            let (fmt, text) = if id == BULLETS { ("bullet", ["•", "◦", "▪"][l % 3].to_string()) } else { ("decimal", format!("%{}.", l + 1)) };
            let _ = write!(
                s,
                "<w:lvl w:ilvl=\"{l}\"><w:start w:val=\"1\"/><w:numFmt w:val=\"{fmt}\"/><w:lvlText w:val=\"{text}\"/><w:lvlJc w:val=\"left\"/><w:pPr><w:ind w:left=\"{}\" w:hanging=\"360\"/></w:pPr></w:lvl>",
                500 * (l + 1)
            );
        }
        s.push_str("</w:abstractNum>");
    }
    let _ = write!(s, "<w:num w:numId=\"1\"><w:abstractNumId w:val=\"{BULLETS}\"/></w:num>");
    for (i, (level, start)) in lists.iter().enumerate() {
        let _ = write!(s, "<w:num w:numId=\"{}\"><w:abstractNumId w:val=\"{NUMBERS}\"/><w:lvlOverride w:ilvl=\"{level}\"><w:startOverride w:val=\"{start}\"/></w:lvlOverride></w:num>", i + 2);
    }
    s + "</w:numbering>"
}

pub fn docx(title: &str, markdown: &str, images: Images) -> Result<Vec<u8>, String> {
    let doc = parse(markdown)?;
    let mut d = Docx {
        body: String::new(),
        rels: Rels::default(),
        pics: Pictures::new(images, &["png", "jpeg", "gif", "bmp"]),
        lists: Vec::new(),
        drawings: 0,
        noted: BTreeSet::new(),
        notes: doc.notes.len(),
    };
    for (kind, file) in [("styles", "styles.xml"), ("numbering", "numbering.xml"), ("settings", "settings.xml")] {
        d.rels.add(kind, file, false);
    }
    if let Some(t) = shown_title(title, &doc) {
        d.para("<w:pStyle w:val=\"Title\"/>", &[plain(clean(t))]);
    }
    d.blocks(&doc.blocks, Place::default());

    let ns = format!("xmlns:w=\"{NS_W}\" xmlns:r=\"{NS_R}\" xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\"");
    let mut pkg = Package::new(title, "word/document.xml", "NoteDeck");
    let mut note_settings = "";
    if !doc.notes.is_empty() {
        d.rels.add("footnotes", "footnotes.xml", false);
        note_settings = "<w:footnotePr><w:footnote w:id=\"-1\"/><w:footnote w:id=\"0\"/></w:footnotePr>";
        let mut s = format!("{XML_HEAD}<w:footnotes {ns}><w:footnote w:type=\"separator\" w:id=\"-1\"><w:p><w:r><w:separator/></w:r></w:p></w:footnote><w:footnote w:type=\"continuationSeparator\" w:id=\"0\"><w:p><w:r><w:continuationSeparator/></w:r></w:p></w:footnote>");
        // The footnotes part has its own relationships.
        let doc_rels = std::mem::take(&mut d.rels);
        d.noted = (1..=doc.notes.len()).collect();
        for (i, paras) in doc.notes.iter().enumerate() {
            let _ = write!(s, "<w:footnote w:id=\"{}\">", i + 1);
            for (p, inl) in paras.iter().map(Vec::as_slice).chain(paras.is_empty().then_some(&[][..])).enumerate() {
                s.push_str("<w:p><w:pPr><w:pStyle w:val=\"FootnoteText\"/></w:pPr>");
                if p == 0 {
                    s.push_str("<w:r><w:rPr><w:rStyle w:val=\"FootnoteReference\"/></w:rPr><w:footnoteRef/></w:r><w:r><w:t xml:space=\"preserve\"> </w:t></w:r>");
                }
                d.runs(inl, &mut s);
                s.push_str("</w:p>");
            }
            s.push_str("</w:footnote>");
        }
        s.push_str("</w:footnotes>");
        pkg.part("word/footnotes.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml", s);
        let rels = std::mem::replace(&mut d.rels, doc_rels);
        if !rels.list.is_empty() {
            pkg.rels("word/_rels/footnotes.xml.rels", &rels);
        }
    }
    let document = format!(
        "{XML_HEAD}<w:document {ns}><w:body>{}<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\" w:header=\"708\" w:footer=\"708\" w:gutter=\"0\"/></w:sectPr></w:body></w:document>",
        d.body
    );
    pkg.part("word/document.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml", document);
    pkg.rels("word/_rels/document.xml.rels", &d.rels);
    pkg.part("word/styles.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml", docx_styles());
    pkg.part("word/numbering.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml", docx_numbering(&d.lists));
    let settings = format!("{XML_HEAD}<w:settings xmlns:w=\"{NS_W}\"><w:defaultTabStop w:val=\"720\"/>{note_settings}<w:compat><w:compatSetting w:name=\"compatibilityMode\" w:uri=\"http://schemas.microsoft.com/office/word\" w:val=\"15\"/></w:compat></w:settings>");
    pkg.part("word/settings.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml", settings);
    pkg.pictures("word/media", d.pics.list);
    pkg.finish()
}

// ------------------------------------------------------------------ PowerPoint

const EMU_PER_PT: f64 = 12_700.0;
const SLIDE_W: i64 = 12_192_000;
const SLIDE_H: i64 = 6_858_000;
/// Where the text of a slide goes, in points.
const BODY_X: f64 = 48.0;
const BODY_Y: f64 = 104.0;
const BODY_W: f64 = 864.0;
const BODY_H: f64 = 400.0;
/// Left, top, width and height of that area. `slide_edit` takes the one of another deck.
const BODY: [f64; 4] = [BODY_X, BODY_Y, BODY_W, BODY_H];
/// Space between shapes, and the inner margin of a text box at its left and right.
const GAP: f64 = 8.0;
const INSET: f64 = 7.2;
const NS_P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Bullet {
    None,
    Dot,
    Num(usize),
}

/// A paragraph of a slide.
#[derive(Clone, Debug)]
struct Line {
    inl: Inlines,
    level: usize,
    bullet: Bullet,
    size: f64,
    /// Space above it.
    before: f64,
    /// Stays with what follows (a small heading).
    keep: bool,
}

#[derive(Clone, Debug)]
enum Piece {
    Line(Line),
    Table { aligns: Vec<TableAlignment>, rows: Vec<Vec<Inlines>> },
    Pic(usize, String),
    Rule,
}

struct Slide {
    title: Inlines,
    title_slide: bool,
    /// Top and height (points, from the top of the text area) of each piece.
    pieces: Vec<(f64, f64, Piece)>,
}

/// Rough width of a character in ems, a little on the wide side.
fn char_width(c: char, code: bool) -> f64 {
    match c {
        c if is_wide(c) => 1.05,
        _ if code => 0.6,
        'i' | 'l' | 'j' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | ' ' => 0.32,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.95,
        c if c.is_uppercase() => 0.68,
        _ => 0.56,
    }
}

/// East Asian characters and emoji, about as wide as high.
fn is_wide(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x115f | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6 | 0x1f000..=0x1faff | 0x20000..=0x3ffff)
}

/// Lines `inl` takes at `size` points in `width`, and where line `max` ends when there are more:
/// the inline and the byte in its text at which the next one starts.
fn wrap(inl: &[Inline], width: f64, size: f64, max: usize) -> (usize, Option<(usize, usize)>) {
    let (mut lines, mut x) = (1usize, 0.0f64);
    for (n, i) in inl.iter().enumerate() {
        let (text, code) = match i {
            Inline::Text(t, s) => (t.clone(), s.code),
            Inline::Break => {
                lines += 1;
                x = 0.0;
                if lines > max {
                    return (max, Some((n + 1, 0)));
                }
                continue;
            }
            Inline::Math { src, display } => (math_source(src, *display), false),
            Inline::Image { url, alt } => (missing_image(url, alt), false),
            Inline::Note(_) => (String::from("1"), false),
        };
        // Words, but at most 30 characters at a time, so that endless ones can be split as well.
        let mut start = 0;
        let (mut w, mut count) = (0.0, 0);
        let mut chars = text.char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            w += char_width(c, code) * size;
            count += 1;
            let end = at + c.len_utf8();
            let next = chars.peek().map(|n| n.1);
            if !(next.is_none() || c == ' ' && next != Some(' ') || is_wide(c) || count >= 30) {
                continue;
            }
            if x + w > width && x > 0.0 {
                lines += 1;
                x = 0.0;
                if lines > max {
                    // Only text can be cut in the middle.
                    return (max, Some((n, if matches!(i, Inline::Text(..)) { start } else { 0 })));
                }
            }
            x += w;
            (start, w, count) = (end, 0.0, 0);
        }
    }
    (lines, None)
}

fn cut(inl: Inlines, (n, byte): (usize, usize)) -> (Inlines, Inlines) {
    let mut head = inl;
    let mut tail = head.split_off(n.min(head.len()));
    if byte > 0 {
        if let Some(Inline::Text(t, s)) = tail.first_mut() {
            let rest = t.split_off(byte);
            head.push(Inline::Text(std::mem::replace(t, rest), s.clone()));
        }
    }
    (head, tail)
}

impl Line {
    fn margin(&self) -> f64 {
        self.level as f64 * 22.0
    }
    fn width(&self, body_w: f64) -> f64 {
        body_w - 2.0 * INSET - self.margin()
    }
    fn height(&self, body_w: f64) -> f64 {
        self.before + wrap(&self.inl, self.width(body_w), self.size, usize::MAX).0 as f64 * self.size * 1.2
    }
}

const CELL_SIZE: f64 = 14.0;

fn row_height(row: &[Inlines], shares: &[f64], body_w: f64) -> f64 {
    let lines = row.iter().zip(shares).map(|(c, s)| wrap(c, (s * body_w - 2.0 * INSET).max(12.0), CELL_SIZE, usize::MAX).0).max().unwrap_or(1);
    lines as f64 * CELL_SIZE * 1.2 + 8.0
}

/// The blocks below a slide's heading as pieces, one paragraph, table or picture each.
fn pieces(blocks: &[Block], level: usize, quote: bool, pics: &mut Pictures, out: &mut Vec<Piece>) {
    let size = if level > 1 { 16.0 } else { 18.0 };
    let line = |inl: Inlines| Line { inl, level, bullet: Bullet::None, size, before: 6.0, keep: false };
    let level_in = (level + 1).min(8);
    for b in blocks {
        match b {
            Block::Heading(_, inl) => out.push(Piece::Line(Line { size: 20.0, before: 10.0, keep: true, ..line(embolden(inl)) })),
            Block::Para(inl) => split_pictures(line(inl.clone()), quote, pics, out),
            Block::Math(src) => out.push(Piece::Line(line(vec![Inline::Math { src: src.clone(), display: true }]))),
            Block::Code(t) => {
                for (i, l) in t.split('\n').enumerate() {
                    let inl = vec![Inline::Text(code_line(l), Style { code: true, ..Default::default() })];
                    out.push(Piece::Line(Line { size: 14.0, before: if i == 0 { 6.0 } else { 0.0 }, ..line(inl) }));
                }
            }
            Block::Quote(inner) => pieces(inner, level_in, true, pics, out),
            Block::List { ordered, start, items } => {
                for (n, item) in items.iter().enumerate() {
                    let (mut first, rest) = match item.blocks.split_first() {
                        Some((Block::Para(p), rest)) => (p.clone(), rest),
                        _ => (vec![], &item.blocks[..]),
                    };
                    let bullet = match item.task {
                        Some(_) => {
                            first.insert(0, plain(label(false, 0, 0, item.task)));
                            Bullet::None
                        }
                        // PowerPoint counts to 32767.
                        None if *ordered && start.saturating_add(n) <= 32_767 && start.saturating_add(n) > 0 => Bullet::Num(start + n),
                        None if *ordered => {
                            first.insert(0, plain(label(true, *start, n, None)));
                            Bullet::None
                        }
                        None => Bullet::Dot,
                    };
                    split_pictures(Line { bullet, level: level_in, before: 4.0, ..line(first) }, quote, pics, out);
                    pieces(rest, level_in, quote, pics, out);
                }
            }
            Block::Table { aligns, rows } => out.push(Piece::Table { aligns: aligns.clone(), rows: rows.clone() }),
            Block::Rule => out.push(Piece::Rule),
        }
    }
}

/// A paragraph with pictures in it: they stand on their own on a slide.
fn split_pictures(line: Line, quote: bool, pics: &mut Pictures, out: &mut Vec<Piece>) {
    let mut cur = Vec::new();
    let mut bullet = line.bullet;
    let found_any = out.len();
    for i in line.inl.iter().cloned() {
        match i {
            Inline::Image { url, alt } => match pics.get(&url) {
                Some(at) => {
                    let text = tidy(std::mem::take(&mut cur));
                    if !text.is_empty() {
                        out.push(Piece::Line(Line { inl: text, bullet: std::mem::replace(&mut bullet, Bullet::None), ..line.clone() }));
                    }
                    out.push(Piece::Pic(at, alt));
                }
                None => cur.push(plain(missing_image(&url, &alt))),
            },
            Inline::Text(t, s) if quote => cur.push(Inline::Text(t, Style { italic: true, ..s })),
            i => cur.push(i),
        }
    }
    let cur = tidy(cur);
    if !cur.is_empty() || out.len() == found_any {
        out.push(Piece::Line(Line { inl: cur, bullet, ..line }));
    }
}

/// Spread pieces over as many slides as they need.
fn paginate(list: Vec<Piece>, pics: &Pictures, [_, _, body_w, body_h]: [f64; 4]) -> Vec<Vec<(f64, f64, Piece)>> {
    let mut todo: VecDeque<Piece> = list.into();
    let mut done = Vec::new();
    let mut cur: Vec<(f64, f64, Piece)> = Vec::new();
    let mut y = 0.0;
    while let Some(piece) = todo.pop_front() {
        // Paragraphs in a row share a text box; anything else has space around it.
        let gap = match (cur.last(), &piece) {
            (None, _) | (Some((_, _, Piece::Line(_))), Piece::Line(_)) => 0.0,
            _ => GAP,
        };
        let shares = if let Piece::Table { rows, .. } = &piece { column_shares(rows) } else { vec![] };
        let h = match &piece {
            Piece::Line(l) => l.height(body_w),
            Piece::Rule => 6.0,
            Piece::Pic(at, _) => fit_size(&pics.list[*at], 0.75, body_w, body_h * 0.8).1,
            Piece::Table { rows, .. } => {
                // A table with a row that fills a slide by itself can't be split: write it as text.
                let tallest = rows.iter().skip(1).map(|r| row_height(r, &shares, body_w)).fold(0.0, f64::max);
                if shares.len() > 20 || rows.first().map_or(0.0, |r| row_height(r, &shares, body_w)) + tallest > body_h {
                    for inl in table_text(rows).into_iter().rev() {
                        todo.push_front(Piece::Line(Line { inl, level: 0, bullet: Bullet::None, size: 16.0, before: 4.0, keep: false }));
                    }
                    continue;
                }
                rows.iter().map(|r| row_height(r, &shares, body_w)).sum()
            }
        };
        let left = body_h - y - gap;
        let keep = matches!(&piece, Piece::Line(l) if l.keep);
        if h + if keep { 48.0 } else { 0.0 } <= left || keep && cur.is_empty() && h <= left {
            cur.push((y + gap, h, piece));
            y += gap + h;
            continue;
        }
        let splittable = h > body_h || matches!(piece, Piece::Table { .. });
        match piece {
            Piece::Line(l) if splittable && left >= l.before + 4.0 * l.size * 1.2 => {
                let max = ((left - l.before) / (l.size * 1.2)).floor() as usize;
                let (_, Some(at)) = wrap(&l.inl, l.width(body_w), l.size, max) else {
                    cur.push((y + gap, left, Piece::Line(l)));
                    y = body_h;
                    continue;
                };
                let (head, tail) = cut(l.inl.clone(), at);
                cur.push((y + gap, left, Piece::Line(Line { inl: head, ..l.clone() })));
                y = body_h;
                todo.push_front(Piece::Line(Line { inl: tail, bullet: Bullet::None, keep: false, ..l }));
            }
            Piece::Table { aligns, mut rows } if splittable && rows.len() > 2 && left >= row_height(&rows[0], &shares, body_w) + row_height(&rows[1], &shares, body_w) => {
                let (mut used, mut n) = (row_height(&rows[0], &shares, body_w), 1);
                while n < rows.len() && used + row_height(&rows[n], &shares, body_w) <= left {
                    used += row_height(&rows[n], &shares, body_w);
                    n += 1;
                }
                let mut tail = vec![rows[0].clone()];
                tail.extend(rows.split_off(n));
                cur.push((y + gap, used, Piece::Table { aligns: aligns.clone(), rows }));
                y = body_h;
                if tail.len() > 1 {
                    todo.push_front(Piece::Table { aligns, rows: tail });
                }
            }
            piece => {
                todo.push_front(piece);
                // A small heading goes along to the next slide.
                if cur.len() > 1 && matches!(cur.last(), Some((_, _, Piece::Line(l))) if l.keep) {
                    todo.push_front(cur.pop().expect("a heading").2);
                }
                done.push(std::mem::take(&mut cur));
                y = 0.0;
            }
        }
    }
    done.push(cur);
    done
}

/// One slide per `#` or `##` heading, more when the text needs them.
fn slides(title: &str, doc: &Doc, pics: &mut Pictures, frame: [f64; 4], title_first: bool) -> Vec<Slide> {
    let mut sections: Vec<(u8, Inlines, Vec<Block>)> = Vec::new();
    let first_heading = matches!(doc.blocks.first(), Some(Block::Heading(1 | 2, _)));
    if !first_heading {
        sections.push((1, Some(clean(title.trim())).filter(|t| !t.is_empty()).map(plain).into_iter().collect(), vec![]));
    }
    for b in &doc.blocks {
        match b {
            Block::Heading(l @ (1 | 2), inl) => sections.push((*l, inl.clone(), vec![])),
            b => sections.last_mut().expect("starts with a section").2.push(b.clone()),
        }
    }
    if !doc.notes.is_empty() {
        let items = doc.notes.iter().map(|n| Item { task: None, blocks: n.iter().cloned().map(Block::Para).collect() }).collect();
        sections.push((2, vec![plain("Footnotes")], vec![Block::List { ordered: true, start: 1, items }]));
    }
    let mut out = Vec::new();
    for (n, (level, mut heading, blocks)) in sections.into_iter().enumerate() {
        // Pictures can't be in a title.
        for i in &mut heading {
            if let Inline::Image { url, alt } = i {
                *i = plain(missing_image(url, alt));
            }
        }
        let mut list = Vec::new();
        pieces(&blocks, 0, false, pics, &mut list);
        let short = list.len() <= 3 && blocks.iter().all(|b| matches!(b, Block::Para(_))) && list.iter().all(|p| matches!(p, Piece::Line(_))) && blocks.iter().map(|b| if let Block::Para(i) = b { text_of(i).chars().count() } else { 0 }).sum::<usize>() <= 200;
        // The title box holds about this much; the whole heading is then in the text below.
        let long = text_of(&heading).chars().count() > 180;
        if long {
            list.insert(0, Piece::Line(Line { inl: heading.clone(), level: 0, bullet: Bullet::None, size: 18.0, before: 6.0, keep: false }));
            heading = vec![plain(text_of(&heading).chars().take(120).collect::<String>() + "…")];
        }
        if n == 0 && title_first && level == 1 && short && !long {
            out.push(Slide { title: heading, title_slide: true, pieces: list.into_iter().map(|p| (0.0, 0.0, p)).collect() });
            continue;
        }
        for (i, page) in paginate(list, pics, frame).into_iter().enumerate() {
            let mut title = heading.clone();
            if i > 0 {
                title.push(plain(" (continued)"));
            }
            out.push(Slide { title, title_slide: false, pieces: page });
        }
    }
    out
}

fn emu(pt: f64) -> i64 {
    (pt * EMU_PER_PT).round() as i64
}

fn pptx_runs(inl: &[Inline], size: Option<f64>, rels: &mut Rels) -> String {
    let mut out = String::new();
    let sz = size.map(|s| format!(" sz=\"{}\"", (s * 100.0) as i64)).unwrap_or_default();
    for i in inl {
        let (text, s) = match i {
            Inline::Text(t, s) => (t.clone(), s.clone()),
            Inline::Break => {
                let _ = write!(out, "<a:br><a:rPr{sz}/></a:br>");
                continue;
            }
            Inline::Math { src, display } => (math_source(src, *display), Style::default()),
            Inline::Image { url, alt } => (missing_image(url, alt), Style::default()),
            Inline::Note(n) => (n.to_string(), Style { sup: true, ..Default::default() }),
        };
        let mut attrs = sz.clone();
        for (on, a) in [(s.bold, " b=\"1\""), (s.italic, " i=\"1\""), (s.strike, " strike=\"sngStrike\""), (s.sup, " baseline=\"30000\"")] {
            if on {
                attrs.push_str(a);
            }
        }
        let mut kids = String::new();
        if s.code || matches!(i, Inline::Math { .. }) {
            let font = if s.code { "Consolas" } else { "Cambria Math" };
            let _ = write!(kids, "<a:latin typeface=\"{font}\"/>");
        }
        if let Some(url) = &s.link {
            let _ = write!(kids, "<a:hlinkClick r:id=\"{}\"/>", rels.add("hyperlink", url, true));
        }
        let _ = write!(out, "<a:r><a:rPr{attrs}>{kids}</a:rPr><a:t>{}</a:t></a:r>", xml(&text));
    }
    out
}

/// Paragraphs of one text box. Numbered items that follow each other share a `startAt`, so
/// PowerPoint goes on counting when somebody adds one.
fn pptx_paras(lines: &[&Line], rels: &mut Rels) -> String {
    let mut out = String::new();
    // Per level: the first number of the list being counted, and the number expected next.
    let mut counting: Vec<Option<(usize, usize)>> = vec![None; 10];
    for (n, l) in lines.iter().enumerate() {
        for c in counting.iter_mut().skip(l.level + 1) {
            *c = None;
        }
        let mut bullet = String::from("<a:buNone/>");
        let mut indent = 0.0;
        match l.bullet {
            Bullet::Num(k) => {
                let start = counting[l.level].filter(|(_, next)| *next == k).map_or(k, |(s, _)| s);
                counting[l.level] = Some((start, k + 1));
                bullet = format!("<a:buFont typeface=\"+mj-lt\"/><a:buAutoNum type=\"arabicPeriod\" startAt=\"{start}\"/>");
                indent = -22.0;
            }
            b => {
                counting[l.level] = None;
                if b == Bullet::Dot {
                    bullet = "<a:buFont typeface=\"Arial\"/><a:buChar char=\"•\"/>".into();
                    indent = -18.0;
                }
            }
        }
        let before = if n == 0 { 0.0 } else { l.before };
        let _ = write!(
            out,
            "<a:p><a:pPr marL=\"{}\" indent=\"{}\"><a:spcBef><a:spcPts val=\"{}\"/></a:spcBef>{bullet}</a:pPr>{}<a:endParaRPr sz=\"{}\"/></a:p>",
            emu(l.margin()),
            emu(indent),
            (before * 100.0) as i64,
            pptx_runs(&l.inl, Some(l.size), rels),
            (l.size * 100.0) as i64
        );
    }
    out
}

fn xfrm(tag: &str, x: f64, y: f64, w: f64, h: f64) -> String {
    format!("<{tag}><a:off x=\"{}\" y=\"{}\"/><a:ext cx=\"{}\" cy=\"{}\"/></{tag}>", emu(x), emu(y), emu(w).max(1), emu(h).max(1))
}

fn slide_xml(s: &Slide, pics: &Pictures, rels: &mut Rels, [body_x, body_y, body_w, body_h]: [f64; 4]) -> String {
    let mut shapes = String::new();
    let ty = if s.title_slide { "ctrTitle" } else { "title" };
    // The layout's size suits two lines; longer titles are set smaller.
    let size = match text_of(&s.title).chars().count() {
        0..=80 => None,
        81..=130 => Some(22.0),
        _ => Some(18.0),
    };
    let _ = write!(
        shapes,
        "<p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"{ty}\"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p>{}</a:p></p:txBody></p:sp>",
        pptx_runs(&s.title, size, rels)
    );
    let mut id = 2;
    let mut at = 0;
    let mut body_used = false;
    while at < s.pieces.len() {
        id += 1;
        let (y, h, piece) = &s.pieces[at];
        let y0 = body_y + y;
        at += 1;
        match piece {
            Piece::Line(first) if s.title_slide => {
                let mut paras = format!("<a:p>{}</a:p>", pptx_runs(&first.inl, None, rels));
                while let Some((_, _, Piece::Line(l))) = s.pieces.get(at) {
                    let _ = write!(paras, "<a:p>{}</a:p>", pptx_runs(&l.inl, None, rels));
                    at += 1;
                }
                let _ = write!(shapes, "<p:sp><p:nvSpPr><p:cNvPr id=\"{id}\" name=\"Subtitle {id}\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"subTitle\" idx=\"1\"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>{paras}</p:txBody></p:sp>");
            }
            Piece::Line(first) => {
                let mut lines = vec![first];
                let mut bottom = y + h;
                while let Some((y, h, Piece::Line(l))) = s.pieces.get(at) {
                    lines.push(l);
                    bottom = y + h;
                    at += 1;
                }
                let (ph, box_attr, name) = if body_used { ("", " txBox=\"1\"", "Text") } else { ("<p:ph idx=\"1\"/>", "", "Content") };
                let lock = if body_used { "" } else { "<a:spLocks noGrp=\"1\"/>" };
                body_used = true;
                let _ = write!(
                    shapes,
                    "<p:sp><p:nvSpPr><p:cNvPr id=\"{id}\" name=\"{name} {id}\"/><p:cNvSpPr{box_attr}>{lock}</p:cNvSpPr><p:nvPr>{ph}</p:nvPr></p:nvSpPr><p:spPr>{}<a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr wrap=\"square\" lIns=\"91440\" tIns=\"0\" rIns=\"91440\" bIns=\"0\"><a:normAutofit/></a:bodyPr><a:lstStyle/>{}</p:txBody></p:sp>",
                    xfrm("a:xfrm", body_x, y0, body_w, bottom - y),
                    pptx_paras(&lines, rels)
                );
            }
            Piece::Rule => {
                let _ = write!(
                    shapes,
                    "<p:cxnSp><p:nvCxnSpPr><p:cNvPr id=\"{id}\" name=\"Line {id}\"/><p:cNvCxnSpPr/><p:nvPr/></p:nvCxnSpPr><p:spPr>{}<a:prstGeom prst=\"line\"><a:avLst/></a:prstGeom><a:ln w=\"9525\"><a:solidFill><a:srgbClr val=\"BFBFBF\"/></a:solidFill></a:ln></p:spPr></p:cxnSp>",
                    format!("<a:xfrm><a:off x=\"{}\" y=\"{}\"/><a:ext cx=\"{}\" cy=\"0\"/></a:xfrm>", emu(body_x), emu(y0 + 3.0), emu(body_w))
                );
            }
            Piece::Pic(p, alt) => {
                let pic = &pics.list[*p];
                let rid = rels.add("image", &format!("../media/image{}.{}", p + 1, pic.ext), false);
                let (w, h) = fit_size(pic, 0.75, body_w, body_h * 0.8);
                let _ = write!(
                    shapes,
                    "<p:pic><p:nvPicPr><p:cNvPr id=\"{id}\" name=\"Picture {id}\" descr=\"{}\"/><p:cNvPicPr><a:picLocks noChangeAspect=\"1\"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed=\"{rid}\"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr>{}<a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr></p:pic>",
                    xml(&clean(alt)),
                    xfrm("a:xfrm", body_x + INSET, y0, w, h)
                );
            }
            Piece::Table { aligns, rows } => shapes.push_str(&pptx_table(id, aligns, rows, [body_x, y0, body_w, *h], rels)),
        }
    }
    format!(
        "{XML_HEAD}<p:sld xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\"><p:cSld><p:spTree>{EMPTY_GROUP}{shapes}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"
    )
}

const EMPTY_GROUP: &str = "<p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>";

fn pptx_table(id: usize, aligns: &[TableAlignment], rows: &[Vec<Inlines>], [x, y, w, h]: [f64; 4], rels: &mut Rels) -> String {
    let shares = column_shares(rows);
    let mut t = format!(
        "<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id=\"{id}\" name=\"Table {id}\"/><p:cNvGraphicFramePr><a:graphicFrameLocks noGrp=\"1\"/></p:cNvGraphicFramePr><p:nvPr/></p:nvGraphicFramePr>{}<a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/table\"><a:tbl><a:tblPr firstRow=\"1\"/><a:tblGrid>",
        xfrm("p:xfrm", x, y, w, h)
    );
    for s in &shares {
        let _ = write!(t, "<a:gridCol w=\"{}\"/>", emu(s * w));
    }
    t.push_str("</a:tblGrid>");
    let mut borders = String::new();
    for side in ["lnL", "lnR", "lnT", "lnB"] {
        let _ = write!(borders, "<a:{side} w=\"9525\"><a:solidFill><a:srgbClr val=\"BFBFBF\"/></a:solidFill></a:{side}>");
    }
    for (r, row) in rows.iter().enumerate() {
        let _ = write!(t, "<a:tr h=\"{}\">", emu(row_height(row, &shares, w)));
        for c in 0..shares.len() {
            let cell = row.get(c).map(|c| if r == 0 { embolden(c) } else { c.clone() }).unwrap_or_default();
            let algn = match aligns.get(c) {
                Some(TableAlignment::Center) => " algn=\"ctr\"",
                Some(TableAlignment::Right) => " algn=\"r\"",
                _ => "",
            };
            let fill = if r == 0 { "<a:solidFill><a:srgbClr val=\"E7ECF5\"/></a:solidFill>" } else { "<a:noFill/>" };
            let _ = write!(
                t,
                "<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:pPr{algn}/>{}<a:endParaRPr sz=\"1400\"/></a:p></a:txBody><a:tcPr marT=\"50800\" marB=\"50800\">{borders}{fill}</a:tcPr></a:tc>",
                pptx_runs(&cell, Some(CELL_SIZE), rels)
            );
        }
        t.push_str("</a:tr>");
    }
    t + "</a:tbl></a:graphicData></a:graphic></p:graphicFrame>"
}

fn placeholder(id: usize, name: &str, ph: &str, frame: [f64; 4], body: &str, prompt: &str) -> String {
    let [x, y, w, h] = frame;
    format!(
        "<p:sp><p:nvSpPr><p:cNvPr id=\"{id}\" name=\"{name}\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph {ph}/></p:nvPr></p:nvSpPr><p:spPr>{}<a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody>{body}<a:p><a:r><a:rPr/><a:t>{prompt}</a:t></a:r></a:p></p:txBody></p:sp>",
        xfrm("a:xfrm", x, y, w, h)
    )
}

const TITLE_FRAME: [f64; 4] = [BODY_X, 24.0, BODY_W, 72.0];

fn pptx_master() -> String {
    let title = placeholder(2, "Title Placeholder 1", "type=\"title\"", TITLE_FRAME, "<a:bodyPr vert=\"horz\" lIns=\"91440\" tIns=\"45720\" rIns=\"91440\" bIns=\"45720\" anchor=\"ctr\"><a:normAutofit/></a:bodyPr><a:lstStyle/>", "Click to edit the title");
    let body = placeholder(3, "Text Placeholder 2", "type=\"body\" idx=\"1\"", [BODY_X, BODY_Y, BODY_W, BODY_H], "<a:bodyPr vert=\"horz\" lIns=\"91440\" tIns=\"0\" rIns=\"91440\" bIns=\"0\"><a:normAutofit/></a:bodyPr><a:lstStyle/>", "Click to edit the text");
    let mut body_style = String::new();
    let mut other = String::from("<a:defPPr><a:defRPr/></a:defPPr>");
    for l in 1..=9 {
        let size = if l <= 2 { 1800 } else { 1600 };
        let font = "<a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mn-lt\"/><a:ea typeface=\"+mn-ea\"/><a:cs typeface=\"+mn-cs\"/>";
        let _ = write!(body_style, "<a:lvl{l}pPr marL=\"{}\" indent=\"-228600\" algn=\"l\"><a:spcBef><a:spcPts val=\"600\"/></a:spcBef><a:buFont typeface=\"Arial\"/><a:buChar char=\"•\"/><a:defRPr sz=\"{size}\">{font}</a:defRPr></a:lvl{l}pPr>", 228_600 + (l - 1) * 279_400);
        let _ = write!(other, "<a:lvl{l}pPr marL=\"{}\" algn=\"l\"><a:defRPr sz=\"1800\">{font}</a:defRPr></a:lvl{l}pPr>", (l - 1) * 457_200);
    }
    format!(
        "{XML_HEAD}<p:sldMaster xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\"><p:cSld><p:bg><p:bgRef idx=\"1001\"><a:schemeClr val=\"bg1\"/></p:bgRef></p:bg><p:spTree>{EMPTY_GROUP}{title}{body}</p:spTree></p:cSld><p:clrMap bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" hlink=\"hlink\" folHlink=\"folHlink\"/><p:sldLayoutIdLst><p:sldLayoutId id=\"2147483649\" r:id=\"rId1\"/><p:sldLayoutId id=\"2147483650\" r:id=\"rId2\"/><p:sldLayoutId id=\"2147483651\" r:id=\"rId3\"/></p:sldLayoutIdLst><p:txStyles><p:titleStyle><a:lvl1pPr algn=\"l\"><a:lnSpc><a:spcPct val=\"90000\"/></a:lnSpc><a:spcBef><a:spcPct val=\"0\"/></a:spcBef><a:buNone/><a:defRPr sz=\"2800\" b=\"1\"><a:solidFill><a:schemeClr val=\"tx2\"/></a:solidFill><a:latin typeface=\"+mj-lt\"/><a:ea typeface=\"+mj-ea\"/><a:cs typeface=\"+mj-cs\"/></a:defRPr></a:lvl1pPr></p:titleStyle><p:bodyStyle>{body_style}</p:bodyStyle><p:otherStyle>{other}</p:otherStyle></p:txStyles></p:sldMaster>"
    )
}

/// The three layouts: title slide, title and content, title only.
fn pptx_layouts() -> [String; 3] {
    let wrap = |ty: &str, name: &str, shapes: String| {
        format!("{XML_HEAD}<p:sldLayout xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\" type=\"{ty}\" preserve=\"1\"><p:cSld name=\"{name}\"><p:spTree>{EMPTY_GROUP}{shapes}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>")
    };
    let plain = "<a:bodyPr/><a:lstStyle/>";
    let title = placeholder(2, "Title 1", "type=\"title\"", TITLE_FRAME, plain, "Click to edit the title");
    let centre = placeholder(2, "Title 1", "type=\"ctrTitle\"", [96.0, 120.0, 768.0, 170.0], "<a:bodyPr anchor=\"b\"><a:normAutofit/></a:bodyPr><a:lstStyle><a:lvl1pPr algn=\"ctr\"><a:defRPr sz=\"4400\" b=\"1\"/></a:lvl1pPr></a:lstStyle>", "Click to edit the title");
    let sub = placeholder(3, "Subtitle 2", "type=\"subTitle\" idx=\"1\"", [96.0, 304.0, 768.0, 130.0], "<a:bodyPr><a:normAutofit/></a:bodyPr><a:lstStyle><a:lvl1pPr marL=\"0\" indent=\"0\" algn=\"ctr\"><a:buNone/><a:defRPr sz=\"2000\"/></a:lvl1pPr></a:lstStyle>", "Click to edit the subtitle");
    let body = placeholder(3, "Content Placeholder 2", "idx=\"1\"", [BODY_X, BODY_Y, BODY_W, BODY_H], plain, "Click to edit the text");
    [wrap("title", "Title Slide", centre + &sub), wrap("obj", "Title and Content", title.clone() + &body), wrap("titleOnly", "Title Only", title)]
}

fn pptx_theme() -> String {
    let mut colors = String::from("<a:dk1><a:sysClr val=\"windowText\" lastClr=\"000000\"/></a:dk1><a:lt1><a:sysClr val=\"window\" lastClr=\"FFFFFF\"/></a:lt1>");
    for (name, c) in [("dk2", "1F3864"), ("lt2", "E7E6E6"), ("accent1", "4472C4"), ("accent2", "ED7D31"), ("accent3", "A5A5A5"), ("accent4", "FFC000"), ("accent5", "5B9BD5"), ("accent6", "70AD47"), ("hlink", "0563C1"), ("folHlink", "954F72")] {
        let _ = write!(colors, "<a:{name}><a:srgbClr val=\"{c}\"/></a:{name}>");
    }
    let font = |tag: &str, face: &str| format!("<a:{tag}><a:latin typeface=\"{face}\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:{tag}>");
    let fill = "<a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill>".repeat(3);
    let lines: String = [6350, 12_700, 19_050].iter().map(|w| format!("<a:ln w=\"{w}\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill><a:prstDash val=\"solid\"/></a:ln>")).collect();
    let effects = "<a:effectStyle><a:effectLst/></a:effectStyle>".repeat(3);
    format!(
        "{XML_HEAD}<a:theme xmlns:a=\"{NS_A}\" name=\"NoteDeck\"><a:themeElements><a:clrScheme name=\"NoteDeck\">{colors}</a:clrScheme><a:fontScheme name=\"NoteDeck\">{}{}</a:fontScheme><a:fmtScheme name=\"NoteDeck\"><a:fillStyleLst>{fill}</a:fillStyleLst><a:lnStyleLst>{lines}</a:lnStyleLst><a:effectStyleLst>{effects}</a:effectStyleLst><a:bgFillStyleLst>{fill}</a:bgFillStyleLst></a:fmtScheme></a:themeElements></a:theme>",
        font("majorFont", "Calibri"),
        font("minorFont", "Calibri")
    )
}

fn pptx_type(kind: &str) -> &'static str {
    match kind {
        "presentation" => "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml",
        "slide" => "application/vnd.openxmlformats-officedocument.presentationml.slide+xml",
        "slideLayout" => "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
        "slideMaster" => "application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml",
        "presProps" => "application/vnd.openxmlformats-officedocument.presentationml.presProps+xml",
        "viewProps" => "application/vnd.openxmlformats-officedocument.presentationml.viewProps+xml",
        _ => "application/vnd.openxmlformats-officedocument.presentationml.tableStyles+xml",
    }
}

pub fn pptx(title: &str, markdown: &str, images: Images) -> Result<Vec<u8>, String> {
    let doc = parse(markdown)?;
    let mut pics = Pictures::new(images, &["png", "jpeg", "gif", "bmp"]);
    let slides = slides(title, &doc, &mut pics, BODY, true);
    let mut pkg = Package::new(title, "ppt/presentation.xml", "NoteDeck");
    let mut pres = Rels::default();
    let master = pres.add("slideMaster", "slideMasters/slideMaster1.xml", false);
    let mut ids = String::new();
    for (i, s) in slides.iter().enumerate() {
        let n = i + 1;
        let _ = write!(ids, "<p:sldId id=\"{}\" r:id=\"{}\"/>", 255 + n, pres.add("slide", &format!("slides/slide{n}.xml"), false));
        let layout = if s.title_slide { 1 } else if s.pieces.iter().any(|p| matches!(p.2, Piece::Line(_))) { 2 } else { 3 };
        let mut rels = Rels::default();
        rels.add("slideLayout", &format!("../slideLayouts/slideLayout{layout}.xml"), false);
        let x = slide_xml(s, &pics, &mut rels, BODY);
        pkg.part(&format!("ppt/slides/slide{n}.xml"), pptx_type("slide"), x);
        pkg.rels(&format!("ppt/slides/_rels/slide{n}.xml.rels"), &rels);
    }
    for (kind, file) in [("presProps", "presProps.xml"), ("viewProps", "viewProps.xml"), ("theme", "theme/theme1.xml"), ("tableStyles", "tableStyles.xml")] {
        pres.add(kind, file, false);
    }
    let ns = format!("xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\"");
    pkg.part(
        "ppt/presentation.xml",
        pptx_type("presentation"),
        format!("{XML_HEAD}<p:presentation {ns} saveSubsetFonts=\"1\"><p:sldMasterIdLst><p:sldMasterId id=\"2147483648\" r:id=\"{master}\"/></p:sldMasterIdLst><p:sldIdLst>{ids}</p:sldIdLst><p:sldSz cx=\"{SLIDE_W}\" cy=\"{SLIDE_H}\"/><p:notesSz cx=\"6858000\" cy=\"9144000\"/></p:presentation>"),
    );
    pkg.rels("ppt/_rels/presentation.xml.rels", &pres);
    pkg.part("ppt/slideMasters/slideMaster1.xml", pptx_type("slideMaster"), pptx_master());
    let mut rels = Rels::default();
    for (i, layout) in pptx_layouts().into_iter().enumerate() {
        rels.add("slideLayout", &format!("../slideLayouts/slideLayout{}.xml", i + 1), false);
        pkg.part(&format!("ppt/slideLayouts/slideLayout{}.xml", i + 1), pptx_type("slideLayout"), layout);
        let mut up = Rels::default();
        up.add("slideMaster", "../slideMasters/slideMaster1.xml", false);
        pkg.rels(&format!("ppt/slideLayouts/_rels/slideLayout{}.xml.rels", i + 1), &up);
    }
    rels.add("theme", "../theme/theme1.xml", false);
    pkg.rels("ppt/slideMasters/_rels/slideMaster1.xml.rels", &rels);
    pkg.part("ppt/theme/theme1.xml", "application/vnd.openxmlformats-officedocument.theme+xml", pptx_theme());
    pkg.part("ppt/presProps.xml", pptx_type("presProps"), format!("{XML_HEAD}<p:presentationPr {ns}/>"));
    pkg.part("ppt/viewProps.xml", pptx_type("viewProps"), format!("{XML_HEAD}<p:viewPr {ns}/>"));
    pkg.part("ppt/tableStyles.xml", pptx_type("tableStyles"), format!("{XML_HEAD}<a:tblStyleLst xmlns:a=\"{NS_A}\" def=\"{{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}}\"/>"));
    pkg.pictures("ppt/media", pics.list);
    pkg.finish()
}

// ------------------------------------------------------------------ PDF, through LaTeX

struct Tex<'a> {
    pics: Pictures<'a>,
    math: bool,
    math_used: bool,
    /// Commands of the extra fonts the text needs.
    fonts: BTreeSet<&'static str>,
    /// Japanese text: its Chinese characters are set in the Japanese font as well.
    kana: bool,
    notes: &'a [Vec<Inlines>],
    noted: BTreeSet<usize>,
    /// Footnotes met in the paragraph being written, printed after it: `\footnote` itself doesn't
    /// work in headings and tables.
    pending: Vec<usize>,
    bookmarks: usize,
}

/// The extra fonts by command: file, options, and whether the script runs from right to left.
/// The TeX distributions and Tectonic's bundle have them all.
const TEX_FONTS: &[(&str, &str, &str, bool)] = &[
    ("ndserif", "FreeSerif.otf", "BoldFont=FreeSerifBold.otf,ItalicFont=FreeSerifItalic.otf,BoldItalicFont=FreeSerifBoldItalic.otf", false),
    ("ndsym", "DejaVuSans.ttf", "BoldFont=DejaVuSans-Bold.ttf", false),
    ("ndmono", "DejaVuSansMono.ttf", "Scale=0.86", false),
    ("ndemoji", "NotoEmoji-Regular.ttf", "", false),
    ("ndcjk", "FandolSong-Regular.otf", "BoldFont=FandolSong-Bold.otf", false),
    ("ndkana", "HaranoAjiMincho-Regular.otf", "BoldFont=HaranoAjiMincho-Bold.otf", false),
    ("ndhangul", "UnBatang.ttf", "", false),
    ("nddeva", "FreeSerif.otf", "Script=Devanagari", false),
    ("ndhebrew", "FreeSerif.otf", "Script=Hebrew,BoldFont=FreeSerifBold.otf", true),
    ("ndarab", "Amiri-Regular.ttf", "Script=Arabic,BoldFont=Amiri-Bold.ttf", true),
];

/// Font for a character, "" for the main one (Latin Modern).
fn tex_font(c: char, code: bool, kana: bool) -> &'static str {
    match c as u32 {
        0..=0x17f | 0x1e00..=0x1eff | 0x2010..=0x2015 | 0x2018..=0x201e | 0x2020..=0x2022 | 0x2026 | 0x2030 | 0x2039 | 0x203a | 0x2044 | 0x20ac | 0x2122 => "",
        0x590..=0x5ff | 0xfb1d..=0xfb4f => "ndhebrew",
        0x600..=0x6ff | 0x750..=0x77f | 0x8a0..=0x8ff | 0xfb50..=0xfdff | 0xfe70..=0xfefe => "ndarab",
        0x900..=0x97f => "nddeva",
        0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7a3 => "ndhangul",
        0x3040..=0x30ff | 0x31f0..=0x31ff => "ndkana",
        0x2e80..=0x9fff | 0xf900..=0xfaff | 0xfe30..=0xfe4f | 0xff00..=0xffef | 0x20000..=0x3ffff => if kana { "ndkana" } else { "ndcjk" },
        0x1f000..=0x1faff => "ndemoji",
        _ if code => "ndmono",
        0x2000..=0x2bff => "ndsym",
        _ => "ndserif",
    }
}

/// Text for TeX. Every character TeX gives a meaning is replaced, and line ends and control
/// characters are gone, so nothing in it can act as a command, end an argument or start a `^^`
/// notation. (`library::escape_latex` does the same for the special characters alone.)
fn tex_text(text: &str, code: bool, kana: bool, fonts: &mut BTreeSet<&'static str>) -> String {
    let mut runs: Vec<(&'static str, String)> = Vec::new();
    let mut prev = ' ';
    let mut unbroken = 0;
    for c in text.chars() {
        // Variation selectors, byte order marks and what TeX refuses.
        if matches!(c, '\u{fe0e}' | '\u{fe0f}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}') || c.is_control() && !c.is_whitespace() {
            continue;
        }
        let last = runs.last().map_or("", |r| r.0);
        let rtl = TEX_FONTS.iter().any(|f| f.0 == last && f.3);
        let font = match c {
            // Marks and joiners belong to the character before; spaces don't end a run.
            '\u{300}'..='\u{36f}' | '\u{200c}' | '\u{200d}' => last,
            c if c.is_whitespace() => last,
            '.' | ',' | ':' | ';' | '!' | '?' | '-' | '(' | ')' | '0'..='9' if rtl => last,
            c => tex_font(c, code, kana),
        };
        if !font.is_empty() {
            fonts.insert(font);
        }
        if runs.is_empty() || last != font {
            runs.push((font, String::new()));
        }
        let out = &mut runs.last_mut().expect("a run").1;
        // Keep `--`, `''`, `<<` and the like from being joined into one sign, and give long
        // strings and East Asian text places to break the line.
        if c == prev && matches!(c, '-' | '\'' | '`' | ',' | '<' | '>') || c == '`' && matches!(prev, '?' | '!') {
            out.push_str("{}");
        }
        if is_wide(c) && is_wide(prev) && !"、。，．！？）」』】》〉：；ー".contains(c) {
            out.push_str("\\ndbreak{}");
        }
        unbroken = if c.is_whitespace() || is_wide(c) { 0 } else { unbroken + 1 };
        if unbroken > 24 && matches!(prev, '/' | '.' | '-' | '_' | '&' | '=' | ',' | ';') || unbroken > 48 {
            out.push_str("\\allowbreak{}");
            unbroken = 1;
        }
        match c {
            '\\' => out.push_str("\\textbackslash{}"),
            '&' | '%' | '$' | '#' | '_' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            '~' => out.push_str("\\textasciitilde{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            '"' => out.push_str("\\textquotedbl{}"),
            '\u{a0}' => out.push_str("\\nobreakspace{}"),
            '\u{ad}' => out.push_str("\\-"),
            '\u{200b}' => out.push_str("\\allowbreak{}"),
            c if c.is_whitespace() && code => out.push_str("\\ "),
            c if c.is_whitespace() => out.push(' '),
            c => out.push(c),
        }
        prev = c;
    }
    let mut out = String::new();
    for (font, s) in runs {
        match TEX_FONTS.iter().find(|f| f.0 == font) {
            None => out.push_str(&s),
            Some(f) => {
                // A space at the end belongs outside of the group.
                let t = s.trim_end_matches(' ');
                let _ = if f.3 { write!(out, "{{\\{font}\\ndrtl{{{t}}}}}") } else { write!(out, "{{\\{font}{{}}{t}}}") };
                out.push_str(&s[t.len()..]);
            }
        }
    }
    out
}

/// A checked link target (`link_target`) as an argument of `\href`.
fn tex_url(url: &str) -> String {
    let mut out = String::new();
    for b in percent(url).bytes() {
        match b {
            b'%' | b'#' | b'&' => {
                out.push('\\');
                out.push(b as char);
            }
            b'$' | b'_' | b'~' | b'\'' => {
                let _ = write!(out, "\\%{b:02X}");
            }
            b => out.push(b as char),
        }
    }
    out
}

/// Commands allowed in a formula. TeX has too many ways to build a command name to list the bad
/// ones, so a formula with anything else is printed as its source.
const MATH_COMMANDS: &str = "
alpha beta gamma delta epsilon varepsilon zeta eta theta vartheta iota kappa lambda mu nu xi pi varpi rho varrho sigma
varsigma tau upsilon phi varphi chi psi omega Gamma Delta Theta Lambda Xi Pi Sigma Upsilon Phi Psi Omega varkappa
frac dfrac tfrac cfrac binom dbinom tbinom sqrt overline underline widehat widetilde hat tilde bar vec dot ddot dddot acute grave
breve check mathring overbrace underbrace overrightarrow overleftarrow overleftrightarrow stackrel overset underset substack
prime backprime mathrm mathbf mathit mathsf mathtt mathcal mathbb mathfrak mathscr boldsymbol operatorname text textrm
textbf textit textsf texttt mbox displaystyle textstyle scriptstyle scriptscriptstyle limits nolimits
sum prod coprod int iint iiint oint bigcup bigcap bigsqcup bigvee bigwedge bigoplus bigotimes bigodot biguplus
sin cos tan cot sec csc arcsin arccos arctan sinh cosh tanh coth log ln lg exp lim limsup liminf max min sup inf arg deg det dim gcd
hom ker Pr bmod pmod pod mod
left right middle big Big bigg Bigg bigl bigr Bigl Bigr biggl biggr Biggl Biggr bigm Bigm biggm Biggm
lvert rvert lVert rVert vert Vert langle rangle lfloor rfloor lceil rceil lbrace rbrace lbrack rbrack ulcorner urcorner llcorner lrcorner
le leq ge geq ne neq equiv sim simeq approx cong propto ll gg lll ggg leqslant geqslant lesssim gtrsim lessgtr gtrless prec succ
preceq succeq subset supset subseteq supseteq subsetneq supsetneq nsubseteq nsupseteq sqsubseteq sqsupseteq in ni notin owns
mid nmid parallel nparallel perp models vdash dashv vDash Vdash asymp doteq bowtie smile frown triangleq approxeq not
nless ngtr nleq ngeq nsim ncong
pm mp times div cdot ast star circ bullet cap cup uplus sqcap sqcup vee wedge land lor lnot neg setminus smallsetminus wr oplus
ominus otimes oslash odot amalg dagger ddagger ltimes rtimes boxplus boxminus boxtimes boxdot diamond bigcirc
bigtriangleup bigtriangledown triangleleft triangleright
to gets leftarrow rightarrow leftrightarrow Leftarrow Rightarrow Leftrightarrow longleftarrow longrightarrow longleftrightarrow
Longleftarrow Longrightarrow Longleftrightarrow mapsto longmapsto hookleftarrow hookrightarrow uparrow downarrow updownarrow
Uparrow Downarrow Updownarrow nearrow searrow swarrow nwarrow leftharpoonup leftharpoondown rightharpoonup rightharpoondown
rightleftharpoons leftrightharpoons rightsquigarrow twoheadrightarrow twoheadleftarrow implies impliedby iff xrightarrow xleftarrow
nleftarrow nrightarrow nLeftarrow nRightarrow circlearrowleft circlearrowright curvearrowleft curvearrowright upharpoonright
infty partial nabla forall exists nexists emptyset varnothing Re Im wp ell hbar hslash imath jmath aleph beth gimel angle
measuredangle sphericalangle triangle square blacksquare Box Diamond lozenge top bot flat natural sharp clubsuit diamondsuit
heartsuit spadesuit surd complement eth checkmark therefore because degree S P colon coloneqq
ldots cdots vdots ddots dots dotsc dotsb dotsm dotsi quad qquad thinspace medspace thickspace negthinspace enspace
phantom hphantom vphantom boxed tag notag nonumber hline
";

/// Commands of the list that the symbol packages don't have (unicode-math has other names for
/// some), and some that its font has no sign for.
const MATH_ALIASES: &str = "\\AtBeginDocument{\\providecommand\\degree{^\\circ}\\providecommand\\mathscr{\\mathcal}\\providecommand\\coloneqq{\\mathrel{:=}}\\providecommand\\square{\\mdlgwhtsquare}\\providecommand\\blacksquare{\\mdlgblksquare}\\providecommand\\lozenge{\\mdlgwhtlozenge}\\providecommand\\circlearrowleft{\\acwopencirclearrow}\\providecommand\\circlearrowright{\\cwopencirclearrow}\\ifPDFTeX\\else\\def\\Box{\\mdlgwhtsquare}\\def\\Diamond{\\mdlgwhtlozenge}\\def\\setminus{\\smallsetminus}\\fi}
";

/// Environments allowed in a formula, and what each becomes: inside `\\[ \\]` LaTeX takes the
/// second kind only, while Markdown writers (and KaTeX) use the first.
const MATH_ENVS: &[(&str, &str)] = &[
    ("align", "aligned"), ("align*", "aligned"), ("aligned", "aligned"), ("split", "aligned"),
    ("gather", "gathered"), ("gather*", "gathered"), ("gathered", "gathered"), ("multline", "gathered"), ("multline*", "gathered"),
    ("equation", "gathered"), ("equation*", "gathered"),
    ("matrix", "matrix"), ("pmatrix", "pmatrix"), ("bmatrix", "bmatrix"), ("Bmatrix", "Bmatrix"), ("vmatrix", "vmatrix"), ("Vmatrix", "Vmatrix"),
    ("smallmatrix", "smallmatrix"), ("cases", "cases"), ("array", "array"),
];

/// A formula that may be given to TeX, or None when it holds something other than mathematics.
fn safe_math(src: &str, display: bool) -> Option<String> {
    let mut out = String::with_capacity(src.len());
    let mut envs: Vec<&str> = Vec::new();
    let mut depth = 0i32;
    let mut fences = 0i32;
    let mut chars = src.trim().char_indices().peekable();
    let src = src.trim();
    if src.is_empty() || src.len() > 20_000 {
        return None;
    }
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                let rest = &src[at + 1..];
                let name = &rest[..rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len())];
                if name.is_empty() {
                    let (_, s) = chars.next()?;
                    if !",;:!>| {}%$&#_\\\n".contains(s) {
                        return None;
                    }
                    out.push('\\');
                    out.push(if s == '\n' { ' ' } else { s });
                    continue;
                }
                for _ in 0..name.len() {
                    chars.next();
                }
                if name == "begin" || name == "end" {
                    let env = rest[name.len()..].strip_prefix('{')?.split_once('}')?.0;
                    let (_, becomes) = MATH_ENVS.iter().find(|e| e.0 == env)?;
                    if name == "begin" {
                        envs.push(env);
                    } else if envs.pop() != Some(env) {
                        return None;
                    }
                    let _ = write!(out, "\\{name}{{{becomes}}}");
                    for _ in 0..env.len() + 2 {
                        chars.next();
                    }
                    continue;
                }
                if !MATH_COMMANDS.split_ascii_whitespace().any(|m| m == name) || name == "tag" && (!display || !envs.is_empty()) || name == "hline" && envs.is_empty() {
                    return None;
                }
                fences += (name == "left") as i32 - (name == "right") as i32;
                if fences < 0 {
                    return None;
                }
                out.push('\\');
                out.push_str(name);
            }
            '{' | '}' => {
                depth += if c == '{' { 1 } else { -1 };
                if depth < 0 {
                    return None;
                }
                out.push(c);
            }
            '%' | '$' | '#' => return None,
            '&' if envs.is_empty() => return None,
            '^' if src[at + 1..].starts_with('^') => return None,
            c if c.is_whitespace() => out.push(' '),
            c if c.is_control() => return None,
            c => out.push(c),
        }
    }
    (depth == 0 && fences == 0 && envs.is_empty()).then_some(out)
}

impl Tex<'_> {
    fn text(&mut self, s: &str, code: bool) -> String {
        tex_text(s, code, self.kana, &mut self.fonts)
    }

    fn formula(&mut self, src: &str, display: bool) -> Option<String> {
        let m = safe_math(src, display).filter(|_| self.math)?;
        self.math_used = true;
        Some(m)
    }

    fn inlines(&mut self, inl: &[Inline]) -> String {
        let mut out = String::new();
        for i in inl {
            match i {
                Inline::Text(t, s) => {
                    let mut x = self.text(t, s.code);
                    for (on, cmd) in [(s.code, "texttt"), (s.sup, "textsuperscript"), (s.strike, "sout"), (s.italic, "textit"), (s.bold, "textbf")] {
                        if on {
                            x = format!("\\{cmd}{{{x}}}");
                        }
                    }
                    if let Some(url) = &s.link {
                        x = format!("\\href{{{}}}{{\\textcolor{{ndlink}}{{{x}}}}}", tex_url(url));
                    }
                    out.push_str(&x);
                }
                Inline::Break => out.push_str("\\newline{}"),
                Inline::Math { src, display } => match self.formula(src, false) {
                    Some(m) => {
                        let _ = write!(out, "${}{m}$", if *display { "\\displaystyle " } else { "" });
                    }
                    None => {
                        let x = self.text(&math_source(src, *display), true);
                        let _ = write!(out, "\\texttt{{{x}}}");
                    }
                },
                Inline::Note(n) => {
                    let _ = write!(out, "\\textsuperscript{{{n}}}");
                    if *n <= self.notes.len() && self.noted.insert(*n) {
                        self.pending.push(*n);
                    }
                }
                Inline::Image { url, alt } => match self.pics.get(url) {
                    Some(at) => {
                        let p = &self.pics.list[at];
                        let (w, h) = fit_size(p, 0.75, 440.0, 600.0);
                        // Never wider than the line, which is shorter in a list or a table.
                        let _ = write!(out, "\\ndimage{{{w:.2}bp}}{{{h:.2}bp}}{{img{}.{}}}", at + 1, p.ext);
                    }
                    None => {
                        let x = self.text(&missing_image(url, alt), false);
                        let _ = write!(out, "\\textit{{{x}}}");
                    }
                },
            }
        }
        out
    }

    /// The footnotes referred to since the last call.
    fn footnotes(&mut self) -> String {
        let mut out = String::new();
        let mut at = 0;
        while at < self.pending.len() {
            let n = self.pending[at];
            at += 1;
            let paras: Vec<String> = self.notes[n - 1].iter().map(|p| self.inlines(p)).collect();
            let _ = write!(out, "\\footnotetext[{n}]{{{}}}", paras.join("\\par{}"));
        }
        self.pending.clear();
        out
    }

    fn para(&mut self, inl: &[Inline], out: &mut String) {
        let x = self.inlines(inl);
        let notes = self.footnotes();
        let _ = write!(out, "\\leavevmode{{}}{x}{notes}\\par\n");
    }

    fn blocks(&mut self, blocks: &[Block], depth: usize, out: &mut String) {
        for b in blocks {
            self.block(b, depth, out);
        }
    }

    fn block(&mut self, b: &Block, depth: usize, out: &mut String) {
        // LaTeX only nests so many lists; deeper ones stay at the last level.
        let nested = depth < 9;
        match b {
            Block::Heading(level, inl) => {
                let mark = self.text(&clean(&text_of(inl)), false);
                self.bookmarks += 1;
                let x = self.inlines(inl);
                let notes = self.footnotes();
                let cmd = ["section*", "subsection*", "subsubsection*", "ndheading", "ndheading", "ndheading"][*level as usize - 1];
                // A bookmark is plain text: commands for fonts are left out of it (see the preamble).
                let _ = write!(out, "\\{cmd}{{{x}}}\\pdfbookmark[{level}]{{{mark}}}{{nd.{}}}{notes}\n", self.bookmarks);
            }
            Block::Para(inl) => self.para(inl, out),
            Block::Math(src) => match self.formula(src, true) {
                Some(m) => {
                    let _ = write!(out, "\\[{m}\\]\n");
                }
                None => {
                    let x = self.text(&math_source(src, true), true);
                    let _ = write!(out, "\\begin{{center}}\\texttt{{{x}}}\\end{{center}}\n");
                }
            },
            Block::Code(text) => {
                out.push_str("\\begin{ndcode}\n");
                for l in text.split('\n') {
                    let x = self.text(&code_line(l), true);
                    let _ = write!(out, "\\leavevmode\\strut{{}}{x}\\par\n");
                }
                out.push_str("\\end{ndcode}\n");
            }
            Block::Quote(inner) if nested => {
                out.push_str("\\begin{ndlist}[leftmargin=1.6em]\\item[]\\color{ndgrey}{}");
                self.blocks(inner, depth + 1, out);
                out.push_str("\\end{ndlist}\n");
            }
            Block::Quote(inner) => self.blocks(inner, depth, out),
            Block::Rule => out.push_str("\\ndrule{}\n"),
            Block::List { ordered, start, items } => {
                let last = label(*ordered, *start, items.len(), None).chars().count();
                if nested && !items.is_empty() {
                    let _ = write!(out, "\\begin{{ndlist}}[leftmargin={:.1}em]", (0.6 + last as f64 * 0.5).clamp(1.6, 8.0));
                }
                for (n, item) in items.iter().enumerate() {
                    let l = label(*ordered, *start, n, item.task);
                    let l = self.text(l.trim(), false);
                    let _ = if nested { write!(out, "\\item[{{{l}}}]{{}}") } else { write!(out, "{l} ") };
                    if item.blocks.is_empty() {
                        out.push_str("\\leavevmode\\par\n");
                    }
                    self.blocks(&item.blocks, depth + 1, out);
                }
                if nested && !items.is_empty() {
                    out.push_str("\\end{ndlist}\n");
                }
            }
            Block::Table { aligns, rows } => self.table(aligns, rows, out),
        }
    }

    fn table(&mut self, aligns: &[TableAlignment], rows: &[Vec<Inlines>], out: &mut String) {
        let shares = column_shares(rows);
        // A row can't go over a page, and very narrow columns are unreadable: write those as text.
        if shares.len() > 12 || rows.iter().flatten().any(|c| text_of(c).chars().count() > 900) {
            for p in table_text(rows) {
                self.para(&p, out);
            }
            return;
        }
        let small = if shares.len() > 6 { "\\footnotesize" } else { "\\small" };
        let _ = write!(out, "{{{small}\\begin{{longtable}}{{|");
        for (i, s) in shares.iter().enumerate() {
            let side = match aligns.get(i) {
                Some(TableAlignment::Center) => "\\centering",
                Some(TableAlignment::Right) => "\\raggedleft",
                _ => "\\raggedright",
            };
            let _ = write!(out, ">{{{side}\\arraybackslash}}p{{\\dimexpr {s:.4}\\linewidth-2\\tabcolsep-\\arrayrulewidth\\relax}}|");
        }
        out.push_str("}\\hline\n");
        for (r, row) in rows.iter().enumerate() {
            for c in 0..shares.len() {
                let cell = row.get(c).map(|c| if r == 0 { embolden(c) } else { c.clone() }).unwrap_or_default();
                let x = self.inlines(&cell);
                let _ = write!(out, "{}{{}}{x}", if c > 0 { " & " } else { "" });
            }
            out.push_str("\\tabularnewline\\hline\n");
            if r == 0 {
                out.push_str("\\endhead\n");
            }
        }
        out.push_str("\\end{longtable}}\n");
        let notes = self.footnotes();
        out.push_str(&notes);
    }
}

/// The LaTeX document for `markdown`, and its pictures (`img1.png`, …).
fn latex_source(title: &str, markdown: &str, images: Images, typeset_math: bool) -> Result<(String, Vec<Picture>), String> {
    let doc = parse(markdown)?;
    let mut t = Tex {
        pics: Pictures::new(images, &["png", "jpeg"]),
        math: typeset_math,
        math_used: false,
        fonts: BTreeSet::new(),
        kana: markdown.chars().any(|c| matches!(c, '\u{3040}'..='\u{30ff}')),
        notes: &doc.notes,
        noted: BTreeSet::new(),
        pending: Vec::new(),
        bookmarks: 0,
    };
    let mut body = String::new();
    if let Some(title) = shown_title(title, &doc) {
        let x = t.text(&clean(title), false);
        let _ = write!(body, "\\ndtitle{{{x}}}\n");
    }
    t.blocks(&doc.blocks, 0, &mut body);
    let meta = t.text(&clean(title.trim()), false);

    let mut s = String::from("\\documentclass[11pt,a4paper]{article}\n\\usepackage{iftex}\n\\usepackage[margin=2.5cm]{geometry}\n\\usepackage{amsmath}\n");
    // pdfTeX only knows Latin letters. Others print as "?" there instead of stopping the build.
    s.push_str("\\ifPDFTeX\n\\usepackage[T1]{fontenc}\\usepackage[utf8]{inputenc}\\usepackage{lmodern}\\usepackage{textcomp}\\usepackage{amssymb}\n\\makeatletter\\def\\UTFviii@undefined@err#1{?}\\makeatother\n\\else\n\\usepackage{fontspec}\n\\setmainfont{lmroman10-regular.otf}[BoldFont=lmroman10-bold.otf,ItalicFont=lmroman10-italic.otf,BoldItalicFont=lmroman10-bolditalic.otf,Ligatures=TeXOff]\n");
    if t.math_used {
        s.push_str("\\usepackage{unicode-math}\n");
    }
    s.push_str("\\fi\n");
    if t.math_used {
        s.push_str(MATH_ALIASES);
    }
    s.push_str("\\usepackage{xcolor,graphicx,longtable,array,enumitem,framed}\n\\usepackage[normalem]{ulem}\n\\usepackage[hidelinks,unicode]{hyperref}\n");
    s.push_str("\\ifXeTeX\\TeXXeTstate=1 \\newcommand\\ndrtl[1]{\\beginR#1\\endR}\\else\\newcommand\\ndrtl[1]{#1}\\fi\n");
    for (cmd, file, options, _) in TEX_FONTS.iter().filter(|f| t.fonts.contains(f.0)) {
        let _ = write!(s, "\\ifPDFTeX\\newcommand\\{cmd}{{}}\\else\\IfFontExistsTF{{{file}}}{{\\newfontfamily\\{cmd}{{{file}}}[{options}]}}{{\\newcommand\\{cmd}{{}}}}\\fi\n");
    }
    // In PDF bookmarks the font and line-break commands do nothing.
    s.push_str("\\newcommand\\ndbreak{\\hskip0pt plus 0.4pt\\relax}\n\\pdfstringdefDisableCommands{\\let\\ndbreak\\empty\\let\\allowbreak\\empty\\def\\ndrtl#1{#1}\\def\\textquotedbl{\\string\"}");
    for f in &t.fonts {
        let _ = write!(s, "\\let\\{f}\\empty");
    }
    s.push_str("}\n");
    s.push_str(
        "\\definecolor{ndlink}{HTML}{0563C1}\\definecolor{ndgrey}{HTML}{505050}\\definecolor{shadecolor}{HTML}{F4F4F4}
\\setlistdepth{14}\\newlist{ndlist}{itemize}{14}\\setlist[ndlist]{label={},topsep=2pt,itemsep=2pt,parsep=3pt,labelsep=0.5em}
\\newenvironment{ndcode}{\\begin{snugshade}\\ttfamily\\small\\raggedright\\setlength\\parskip{0pt}}{\\end{snugshade}}
\\newcommand\\ndheading[1]{\\par\\medskip{\\bfseries#1}\\par}
\\newcommand\\ndtitle[1]{{\\raggedright\\LARGE\\bfseries#1\\par}\\bigskip}
\\newcommand\\ndrule{\\par\\medskip{\\color{gray}\\hrule height 0.4pt}\\medskip}
\\newcommand\\ndimage[3]{\\ifdim#1>\\linewidth\\includegraphics[width=\\linewidth]{#3}\\else\\includegraphics[width=#1,height=#2]{#3}\\fi}
\\setlength\\parindent{0pt}\\setlength\\parskip{6pt plus 2pt}\\setlength\\emergencystretch{3em}\\hbadness=10000 \\vbadness=10000 
",
    );
    let _ = write!(s, "\\hypersetup{{pdftitle={{{meta}}}}}\n\\begin{{document}}\n{body}\\end{{document}}\n");
    Ok((s, t.pics.list))
}

/// Removes the build folder on every way out.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The engine to ask for: pdfTeX can't print most of Unicode, so it is only used when it is the
/// only one there.
fn unicode_engine(setting: &str) -> Result<&'static str, String> {
    let found = crate::latex::pick_engine(setting, None)?.name();
    if found != "pdflatex" {
        return Ok(found);
    }
    let all = crate::latex::available_engines();
    Ok(["tectonic", "xelatex", "lualatex"].into_iter().find(|n| all.iter().any(|e| e.available && e.name == *n)).unwrap_or(found))
}

pub fn pdf(title: &str, markdown: &str, images: Images, options: PdfOptions) -> Result<Vec<u8>, String> {
    let engine = unicode_engine(options.engine_setting).map_err(|e| format!("A PDF is made with LaTeX. {e}"))?;
    let (source, pictures) = latex_source(title, markdown, images, options.typeset_math)?;
    let io = |e: std::io::Error| format!("Could not prepare the PDF: {e}");
    let dir = TempDir(options.cache_dir.join("office-pdf").join(uuid::Uuid::new_v4().to_string()));
    let library = dir.0.join("src");
    std::fs::create_dir_all(&library).map_err(io)?;
    // Resolved, as the compiler compares paths with it.
    let library = library.canonicalize().map_err(io)?;
    std::fs::write(library.join("doc.tex"), &source).map_err(io)?;
    for (i, p) in pictures.iter().enumerate() {
        std::fs::write(library.join(format!("img{}.{}", i + 1, p.ext)), &p.bytes).map_err(io)?;
    }
    // The build goes into the same folder, so that nothing is left behind.
    let cache = dir.0.join("build");
    let result = crate::latex::compile(
        &crate::latex::LatexJobs::default(),
        crate::latex::CompileRequest { library_root: &library, rel: "doc.tex", content: &source, full: true, engine_setting: engine, cache_dir: &cache, choices: &[] },
    )?;
    // A PDF made in spite of errors can lack text, and nobody would see the errors here.
    if !result.ok {
        let why = result.diagnostics.iter().find(|d| d.severity == "error").map_or("the LaTeX run failed", |d| d.message.trim());
        let hint = if source.contains("unicode-math}") { " If a formula is the cause, correct it or make the PDF without typeset formulas." } else { "" };
        return Err(format!("The PDF could not be made: {why}.{hint}").replace("..", "."));
    }
    std::fs::read(crate::latex::output_pdf(&cache, &result.job)?).map_err(|e| format!("Could not read the PDF: {e}"))
}

// ------------------------------------------------------------------ replacing text

/// Most XML read from the parts that hold text, all together, as for indexing.
const MAX_XML_BYTES: u64 = 64 * 1024 * 1024;
/// Longest paragraph searched: each of its characters is kept with its place.
const MAX_PARAGRAPH: usize = 4_000_000;
/// Largest text the replacements may add, so that a short pattern can't fill the memory.
const MAX_ADDED: usize = 64 * 1024 * 1024;

/// Whether a zip entry holds text that `replace_text` may change.
fn is_text_part(ext: &str, name: &str) -> bool {
    let numbered = |base: &str, stem: &str| base.strip_prefix(stem).is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
    let within = |dir: &str| name.strip_prefix(dir).and_then(|n| n.strip_suffix(".xml"));
    match ext {
        "docx" => within("word/").is_some_and(|b| ["document", "header", "footer", "footnotes", "endnotes"].iter().any(|s| numbered(b, s))),
        _ => within("ppt/slides/").is_some_and(|b| numbered(b, "slide")) || within("ppt/notesSlides/").is_some_and(|b| numbered(b, "notesSlide")),
    }
}

/// One character of a paragraph and where it is in the XML.
#[derive(Clone, Copy)]
struct Ch {
    c: char,
    start: u32,
    end: u32,
    /// The text element (`w:t`, `a:t`) it is in; none for a line break or tab, which is an element.
    text: Option<u32>,
}

/// A `w:t` or `a:t` with content.
#[derive(Clone)]
struct TextEl {
    /// The start tag and the content.
    tag: Range<usize>,
    inner: Range<usize>,
    /// Properties of its run (`<a:rPr…>`), to start another one like it. Empty inside a field.
    run_props: Option<Range<usize>>,
}

struct Para {
    chars: Vec<Ch>,
    texts: Vec<TextEl>,
    /// In the copy of a text box that Word keeps for old versions: changed along with the original,
    /// but not counted.
    copy: bool,
}

/// A character that no search text matches: what is there can't be edited.
const BARRIER: char = '\u{0}';

/// The prefix that `uri` has in the root element of `xml`, with its colon.
fn ns_prefix(xml: &str, uris: &[&str], default: &str) -> String {
    let start = xml.match_indices('<').map(|m| m.0).find(|at| !xml[at + 1..].starts_with(['?', '!']));
    let root = start.map_or("", |s| &xml[s..tag_end(xml, s).unwrap_or(s)]);
    for uri in uris {
        let Some(at) = root.find(&format!("\"{uri}\"")) else { continue };
        let name = root[..at].trim_end_matches('=').rsplit(|c: char| c.is_whitespace()).next().unwrap_or("");
        match name.strip_prefix("xmlns") {
            Some("") => return String::new(),
            Some(p) => return format!("{}:", p.trim_start_matches(':')),
            None => {}
        }
    }
    default.to_string()
}

/// The end (after `>`) of the tag that starts at `at`; a `>` in a quoted value doesn't count.
fn tag_end(xml: &str, at: usize) -> Option<usize> {
    let mut quote = None;
    for (i, b) in xml.as_bytes()[at..].iter().enumerate() {
        match (quote, b) {
            (None, b'"' | b'\'') => quote = Some(*b),
            (Some(q), b) if q == *b => quote = None,
            (None, b'>') => return Some(at + i + 1),
            _ => {}
        }
    }
    None
}

/// Call `found` with every paragraph of a part, in order of their ends.
fn paragraphs(xml: &str, word: bool, found: &mut dyn FnMut(Para) -> Result<(), String>) -> Result<(), String> {
    const BAD: &str = "The file is damaged: its XML can't be read.";
    let prefix = if word {
        ns_prefix(xml, &[NS_W, "http://purl.oclc.org/ooxml/wordprocessingml/main"], "w:")
    } else {
        ns_prefix(xml, &[NS_A, "http://purl.oclc.org/ooxml/drawingml/main"], "a:")
    };
    let mut stack: Vec<&str> = Vec::new();
    let mut open: Vec<Para> = Vec::new();
    let mut run_props: Option<Range<usize>> = None;
    let mut props_start = 0;
    // Depth in a fallback copy and in text that was moved away.
    let (mut copies, mut moved) = (0, 0);
    let mut at = 0;
    while let Some(p) = xml[at..].find('<') {
        at += p;
        let rest = &xml[at..];
        if rest.starts_with("<!--") {
            at += rest.find("-->").ok_or(BAD)? + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            at += rest.find("]]>").ok_or(BAD)? + 3;
            continue;
        }
        let end = tag_end(xml, at).ok_or(BAD)?;
        if rest.starts_with("<?") || rest.starts_with("<!") {
            at = end;
            continue;
        }
        let tag = &xml[at + 1..end - 1];
        let closing = tag.starts_with('/');
        let empty = tag.ends_with('/');
        let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        let local = name.strip_prefix(prefix.as_str()).filter(|n| !n.contains(':'));
        let any = name.rsplit(':').next().unwrap_or(name);
        if closing {
            if stack.pop() != Some(name) {
                return Err(BAD.into());
            }
            match local {
                Some("p") => {
                    if let Some(p) = open.pop() {
                        found(p)?;
                    }
                }
                Some("rPr") if !word => run_props = Some(props_start..end),
                Some("moveFrom") if word => moved -= 1,
                _ if any == "Fallback" => copies -= 1,
                _ => {}
            }
            at = end;
            continue;
        }
        let parent = stack.last().copied().unwrap_or("");
        let in_run = parent.strip_prefix(prefix.as_str()) == Some("r");
        let mut next = end;
        match local {
            Some("p") if !empty => open.push(Para { chars: Vec::new(), texts: Vec::new(), copy: copies > 0 }),
            Some("r" | "fld") if !word => run_props = Some(at..at),
            Some("rPr") if !word => {
                props_start = at;
                if empty && in_run {
                    run_props = Some(at..end);
                }
            }
            Some("moveFrom") if word && !empty => moved += 1,
            Some("t") if !empty && moved == 0 => {
                if let Some(para) = open.last_mut() {
                    let close = xml[end..].find("</").map(|p| end + p).ok_or(BAD)?;
                    let inner = &xml[end..close];
                    let id = para.texts.len() as u32;
                    if inner.contains('<') {
                        // Comments or CDATA in the text: leave it alone.
                        para.chars.push(Ch { c: BARRIER, start: at as u32, end: at as u32, text: None });
                    } else {
                        para.texts.push(TextEl { tag: at..end, inner: end..close, run_props: run_props.clone().filter(|_| in_run && !word) });
                        let mut i = 0;
                        while let Some(c) = inner[i..].chars().next() {
                            let (c, len) = if c == '&' { entity(&inner[i..]) } else { (c, c.len_utf8()) };
                            para.chars.push(Ch { c, start: (end + i) as u32, end: (end + i + len) as u32, text: Some(id) });
                            i += len;
                        }
                        next = close;
                    }
                    if para.chars.len() > MAX_PARAGRAPH {
                        return Err("The file has a paragraph that is too long to edit.".into());
                    }
                }
            }
            Some(kind @ ("br" | "cr" | "tab" | "noBreakHyphen")) if word && in_run && moved == 0 || !word && kind == "br" => {
                // Page and column breaks are not text.
                let c = match kind {
                    "tab" => '\t',
                    "noBreakHyphen" => '\u{2011}',
                    _ if word && (tag.contains("\"page\"") || tag.contains("\"column\"")) => BARRIER,
                    _ => '\n',
                };
                let stop = if empty { end } else { element_end(xml, end, name).ok_or(BAD)? };
                if let Some(para) = open.last_mut() {
                    para.chars.push(Ch { c, start: at as u32, end: stop as u32, text: None });
                }
                at = stop;
                continue;
            }
            _ if any == "Fallback" && !empty => copies += 1,
            _ => {}
        }
        if !empty {
            stack.push(name);
        }
        at = next;
    }
    if stack.is_empty() { Ok(()) } else { Err(BAD.into()) }
}

/// The end of the element `name` whose content starts at `from` (it doesn't hold its own kind).
fn element_end(xml: &str, from: usize, name: &str) -> Option<usize> {
    let close = from + xml[from..].find(&format!("</{name}"))?;
    tag_end(xml, close)
}

/// The character an entity at the start of `s` stands for, and the entity's length.
fn entity(s: &str) -> (char, usize) {
    let Some(end) = s.as_bytes().iter().take(12).position(|b| *b == b';') else { return (BARRIER, 1) };
    let name = &s[1..end];
    let c = match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        n => match n.strip_prefix("#x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => n.strip_prefix('#').and_then(|d| d.parse().ok()),
        }
        .and_then(char::from_u32),
    };
    (c.unwrap_or(BARRIER), end + 1)
}

/// Places in `chars` where `old` stands, not overlapping.
fn matches(chars: &[Ch], old: &[char]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + old.len() <= chars.len() {
        if chars[i..i + old.len()].iter().zip(old).all(|(a, b)| a.c == *b) {
            out.push(i);
            i += old.len();
        } else {
            i += 1;
        }
    }
    out
}

/// `new` as XML inside the text element of `prefix`: line breaks and tabs are elements of their own.
fn replacement(new: &str, prefix: &str, word: bool, props: Option<&str>) -> String {
    let text = xml(new);
    if word {
        let again = format!("<{prefix}t xml:space=\"preserve\">");
        text.replace('\n', &format!("</{prefix}t><{prefix}br/>{again}")).replace('\t', &format!("</{prefix}t><{prefix}tab/>{again}"))
    } else {
        match props {
            Some(props) => text.replace('\n', &format!("</{prefix}t></{prefix}r><{prefix}br/><{prefix}r>{props}<{prefix}t>")),
            // Not possible inside a field.
            None => text.replace('\n', " "),
        }
    }
}

/// Changes to one part: ranges of its XML and what replaces them.
type Splices = Vec<(Range<usize>, String)>;

fn replace_in_para(xml: &str, para: &Para, found: &[usize], len: usize, new: &str, word: bool, out: &mut Splices) {
    // New content per text element: ranges (in the XML) to take out, and what comes instead.
    let mut inner: HashMap<u32, Splices> = HashMap::new();
    for at in found {
        let chars = &para.chars[*at..*at + len];
        let mut pending = Some(new);
        let mut i = 0;
        // The new text goes where the first matched text is.
        let only_breaks = chars.iter().all(|c| c.text.is_none());
        while i < chars.len() {
            let c = chars[i];
            let Some(id) = c.text else {
                let mut with = String::new();
                if only_breaks {
                    if let Some(new) = pending.take().filter(|n| !n.is_empty()) {
                        // Nothing but breaks: an element for the new text stands in for the first.
                        let name = xml[c.start as usize + 1..].split(|c: char| c.is_whitespace() || matches!(c, '/' | '>')).next().unwrap_or("");
                        let prefix = &name[..name.find(':').map_or(0, |p| p + 1)];
                        let text = replacement(new, prefix, word, Some(""));
                        with = if word { format!("<{prefix}t xml:space=\"preserve\">{text}</{prefix}t>") } else { format!("<{prefix}r><{prefix}t>{text}</{prefix}t></{prefix}r>") };
                    }
                }
                out.push((c.start as usize..c.end as usize, with));
                i += 1;
                continue;
            };
            let mut end = i;
            while end + 1 < chars.len() && chars[end + 1].text == Some(id) {
                end += 1;
            }
            let el = &para.texts[id as usize];
            let with = pending.take().map_or(String::new(), |new| {
                let tag = &xml[el.tag.start + 1..el.tag.end];
                let prefix = &tag[..tag.find(':').filter(|p| tag[..*p].bytes().all(|b| b.is_ascii_alphanumeric())).map_or(0, |p| p + 1)];
                replacement(new, prefix, word, el.run_props.clone().map(|r| &xml[r]))
            });
            inner.entry(id).or_default().push((c.start as usize..chars[end].end as usize, with));
            i = end + 1;
        }
    }
    for (id, splices) in inner {
        let el = &para.texts[id as usize];
        let text = splice(xml, el.inner.clone(), &splices);
        let mut tag = xml[el.tag.clone()].to_string();
        // Without the attribute Word drops spaces at the ends. New elements in it have their own.
        let first = text.split('<').next().unwrap_or("");
        let edge = first.starts_with(char::is_whitespace) || first.ends_with(char::is_whitespace);
        if word && edge && !tag.contains("\"preserve\"") && !tag.contains("'preserve'") {
            tag = tag.replace(" xml:space=\"default\"", "").replace(" xml:space='default'", "");
            tag.insert_str(tag.len() - 1, " xml:space=\"preserve\"");
        }
        out.push((el.tag.start..el.inner.end, tag + &text));
    }
}

/// `range` of `xml` with the splices applied. They must be in order and apart.
fn splice(xml: &str, range: Range<usize>, splices: &Splices) -> String {
    let mut out = String::with_capacity(range.len());
    let mut at = range.start;
    for (r, with) in splices {
        out.push_str(&xml[at..r.start]);
        out.push_str(with);
        at = r.end;
    }
    out.push_str(&xml[at..range.end]);
    out
}

/// `ext` is "docx" or "pptx". Returns the new file and how many replacements were made.
pub fn replace_text(ext: &str, bytes: &[u8], edits: &[Replace]) -> Result<(Vec<u8>, usize), String> {
    let ext = ext.trim_start_matches('.').to_ascii_lowercase();
    if ext != "docx" && ext != "pptx" {
        return Err(format!("Text can be replaced in .docx and .pptx files, not in .{ext}"));
    }
    if edits.is_empty() {
        return Err("There is nothing to replace: no edits were given.".into());
    }
    if edits.iter().any(|e| e.old.is_empty()) {
        return Err("The text to replace is empty.".into());
    }
    let word = ext == "docx";
    let bad = |e: zip::result::ZipError| format!("Not a valid .{ext} file: {e}");
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(bad)?;
    // The parts with text, by their place in the zip.
    let mut parts: Vec<(usize, String, bool)> = Vec::new();
    let mut left = MAX_XML_BYTES;
    for i in 0..zip.len() {
        let name = zip.by_index_raw(i).map_err(bad)?.name().map(|n| n.into_owned()).unwrap_or_default();
        if !is_text_part(&ext, &name) {
            continue;
        }
        let mut data = Vec::new();
        zip.by_index(i).map_err(bad)?.take(left + 1).read_to_end(&mut data).map_err(|e| format!("“{name}” in the file can't be read: {e}"))?;
        left = left.checked_sub(data.len() as u64).ok_or("The file holds too much text to edit.")?;
        parts.push((i, String::from_utf8(data).map_err(|_| format!("“{name}” in the file is not UTF-8 text."))?, false));
    }
    if parts.is_empty() {
        return Err(format!("This is not a .{ext} file: it has no text part."));
    }

    let mut total = 0;
    let mut added = 0usize;
    for edit in edits {
        let old: Vec<char> = edit.old.replace("\r\n", "\n").chars().collect();
        let new = edit.new.replace("\r\n", "\n");
        if old.contains(&BARRIER) {
            return Err("The text to replace has a character that can't be in a file.".into());
        }
        let mut count = 0;
        let mut changes: Vec<Splices> = Vec::with_capacity(parts.len());
        for (_, xml, _) in &parts {
            let mut out = Splices::new();
            paragraphs(xml, word, &mut |para| {
                let found = matches(&para.chars, &old);
                if found.is_empty() {
                    return Ok(());
                }
                if !para.copy {
                    count += found.len();
                }
                added = added.saturating_add(found.len().saturating_mul(new.len()));
                if added > MAX_ADDED {
                    return Err("The replacements would make the file too large.".into());
                }
                replace_in_para(xml, &para, &found, old.len(), &new, word, &mut out);
                Ok(())
            })?;
            changes.push(out);
        }
        let shown: String = edit.old.chars().take(80).collect::<String>() + if edit.old.chars().count() > 80 { "…" } else { "" };
        if count == 0 {
            return Err(format!("“{shown}” was not found. The text must be exactly as in the file and within one paragraph. Nothing was changed."));
        }
        if count > 1 && !edit.all {
            return Err(format!("“{shown}” was found {count} times. Give more of the text around it, or replace all of them. Nothing was changed."));
        }
        for ((_, xml, changed), mut splices) in parts.iter_mut().zip(changes) {
            if !splices.is_empty() {
                splices.sort_by_key(|s| s.0.start);
                *xml = splice(xml, 0..xml.len(), &splices);
                *changed = true;
            }
        }
        total += count;
    }

    let mut out = ZipWriter::new(Cursor::new(Vec::with_capacity(bytes.len())));
    let _ = out.set_raw_comment(zip.comment().into());
    let mut parts = parts.into_iter().peekable();
    for i in 0..zip.len() {
        let part = parts.next_if(|p| p.0 == i).filter(|p| p.2);
        let file = zip.by_index_raw(i).map_err(bad)?;
        match part {
            None => out.raw_copy_file(file).map_err(bad)?,
            Some((_, xml, _)) => {
                let mut opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
                if let Some(t) = file.last_modified() {
                    opts = opts.last_modified_time(t);
                }
                let name = file.name().map_err(bad)?.into_owned();
                out.start_file(name, opts).map_err(bad)?;
                out.write_all(xml.as_bytes()).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok((out.finish().map_err(bad)?.into_inner(), total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;

    const NO_IMAGES: Images = &|_| None;

    /// A 4×2 pixel PNG.
    fn png() -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], data: &[u8]| {
            out.extend((data.len() as u32).to_be_bytes());
            let body = [kind, data].concat();
            out.extend(&body);
            let mut crc = flate2::Crc::new();
            crc.update(&body);
            out.extend(crc.sum().to_be_bytes());
        };
        chunk(b"IHDR", &[0, 0, 0, 4, 0, 0, 0, 2, 8, 2, 0, 0, 0]);
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&[[0u8].as_slice(), &[200, 30, 30].repeat(4)].concat().repeat(2)).unwrap();
        chunk(b"IDAT", &z.finish().unwrap());
        chunk(b"IEND", &[]);
        out
    }

    const SAMPLE: &str = "---\ntags: [secretfront]\n---\n# Report & <results>\n\nIntro with **bold**, *italic*, ~~gone~~, `code <x>` and a [link](https://example.org/a_b?x=1&y=2#z).\nSame paragraph, [[Other note|the label]] and ==marked== it's \"quoted\".\n\n## Lists\n\n- one\n  - nested\n    1. deep\n- two\n\n  more of two\n\n3. three\n4. four\n\n- [x] done ^gt-abc123\n- [ ] open\n\n## Rest\n\n> [!warning] Mind the gap\n> quoted text\n\n```rust\nfn main() {\n    let a = \"x\";\n}\n```\n\n| Name | Value |\n|:-----|------:|\n| alpha | 1 |\n| beta \\| b | 2 |\n\n---\n\n![A picture](pic.png) and ![lost](lost.png)\n\n<div>Raw <b>html</b> &amp; text</div>\n\nA note[^1] and $x^2$.\n\n$$\\frac{a}{b}$$\n\n[^1]: The footnote text.\n";
    const WORDS: &[&str] = &[
        "Report & <results>", "bold", "italic", "gone", "code <x>", "link", "the label", "marked", "it's \"quoted\"", "nested", "deep", "more of two", "three", "done", "open",
        "Warning: Mind the gap", "quoted text", "let a = \"x\";", "alpha", "beta | b", "[Image: lost]", "Raw html & text", "The footnote text.", "x^2", "\\frac{a}{b}",
    ];

    fn sample_images(url: &str) -> Option<Vec<u8>> {
        (url == "pic.png").then(png)
    }

    fn entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
        (0..zip.len())
            .map(|i| {
                let mut f = zip.by_index(i).unwrap();
                let mut v = Vec::new();
                f.read_to_end(&mut v).unwrap();
                (f.name().unwrap().into_owned(), v)
            })
            .collect()
    }

    fn part(bytes: &[u8], name: &str) -> String {
        String::from_utf8(entries(bytes).into_iter().find(|e| e.0 == name).unwrap_or_else(|| panic!("no {name}")).1).unwrap()
    }

    /// Every XML part parses strictly, every relationship leads somewhere, every part has a type.
    fn check_package(bytes: &[u8]) {
        let all = entries(bytes);
        let types = part(bytes, "[Content_Types].xml");
        for (name, data) in &all {
            if name.ends_with(".xml") || name.ends_with(".rels") {
                let text = std::str::from_utf8(data).unwrap();
                let mut r = quick_xml::Reader::from_str(text);
                r.config_mut().check_end_names = true;
                loop {
                    match r.read_event() {
                        Ok(quick_xml::events::Event::Eof) => break,
                        Ok(quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e)) => e.attributes().for_each(|a| {
                            a.unwrap_or_else(|e| panic!("{name}: {e}"));
                        }),
                        Ok(_) => {}
                        Err(e) => panic!("{name}: {e}"),
                    }
                }
            }
            if name.ends_with(".xml") && name != "[Content_Types].xml" {
                assert!(types.contains(&format!("PartName=\"/{name}\"")), "{name} has no type");
            }
            if let Some((dir, _)) = name.split_once("_rels/") {
                let text = String::from_utf8_lossy(data);
                for rel in text.split("<Relationship ").skip(1).filter(|r| !r.contains("External")) {
                    let target = rel.split("Target=\"").nth(1).unwrap().split('"').next().unwrap();
                    let mut path: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
                    for seg in target.split('/') {
                        if seg == ".." { path.pop(); } else { path.push(seg) }
                    }
                    assert!(all.iter().any(|e| e.0 == path.join("/")), "{name}: {target}");
                }
            }
        }
    }

    fn unescape(html: &str) -> String {
        let mut out = String::new();
        let mut tag = false;
        for c in html.chars() {
            match c {
                '<' => tag = true,
                '>' if tag => tag = false,
                c if !tag => out.push(c),
                _ => {}
            }
        }
        crate::indexer::decode_entities(&out).replace("&#x27;", "'")
    }

    #[test]
    fn a_word_file_opens_and_holds_the_text() {
        let bytes = docx("Meta <title>", SAMPLE, &sample_images).unwrap();
        check_package(&bytes);
        let path = temp_dir("office-docx").join("a.docx");
        std::fs::write(&path, &bytes).unwrap();
        let text = crate::indexer::extract_text(&path);
        let shown = crate::docx::render(&path, "t", "/").unwrap();
        let html = unescape(&shown.preview.html);
        for w in WORDS {
            assert!(text.contains(w), "{w} not in {text}");
            assert!(html.contains(w), "{w} not in {html}");
        }
        assert!(!text.contains("secretfront") && !text.contains("gt-abc123") && !text.contains("Meta"), "{text}");
        assert_eq!(shown.media.len(), 1);
        let doc = part(&bytes, "word/document.xml");
        for want in ["w:val=\"Heading1\"", "w:val=\"Heading2\"", "<w:tbl>", "<w:numPr><w:ilvl w:val=\"1\"/>", "<w:footnoteReference w:id=\"1\"/>", "<w:hyperlink r:id="] {
            assert!(doc.contains(want), "{want}");
        }
        assert!(part(&bytes, "word/numbering.xml").contains("<w:startOverride w:val=\"3\"/>"));
        assert!(part(&bytes, "docProps/core.xml").contains("Meta &lt;title&gt;"));
        // Without a heading at the start the title is printed.
        let bytes = docx("My title", "Only text", NO_IMAGES).unwrap();
        assert!(part(&bytes, "word/document.xml").contains("My title"));
    }

    #[test]
    fn a_powerpoint_file_opens_and_holds_the_text() {
        let bytes = pptx("Meta", SAMPLE, &sample_images).unwrap();
        check_package(&bytes);
        let path = temp_dir("office-pptx").join("a.pptx");
        std::fs::write(&path, &bytes).unwrap();
        let text = crate::indexer::extract_text(&path);
        let shown = crate::pptx::render(&path, "t", "/").unwrap();
        let html = unescape(&shown.preview.slides.join(""));
        for w in WORDS {
            assert!(text.contains(w), "{w} not in {text}");
            assert!(html.contains(w), "{w} not in {html}");
        }
        assert_eq!(shown.media.len(), 1);
        // Title slide, "Lists", "Rest" and the footnotes at least.
        assert!(shown.preview.slides.len() >= 4);
        assert!(part(&bytes, "ppt/slides/slide2.xml").contains("startAt=\"3\""));
    }

    #[test]
    fn long_slides_go_on_on_further_ones() {
        let mut md = String::from("# Deck\n\nBy me\n\n## Many\n\n");
        for i in 0..60 {
            let _ = write!(md, "{}. item number {i}\n", i + 1);
        }
        let _ = write!(md, "\n## Wall\n\n{}\n\n## Table\n\n| a | b |\n|---|---|\n", "many words here ".repeat(400));
        for i in 0..50 {
            let _ = write!(md, "| row{i} | x |\n");
        }
        let _ = write!(md, "\n## Cell\n\n| a | b |\n|---|---|\n| {} | end |\n\n## Code\n\n```\n{}\n```\n", "long cell ".repeat(900), "x".repeat(9000));
        let bytes = pptx("Deck", &md, NO_IMAGES).unwrap();
        check_package(&bytes);
        let slides: Vec<String> = entries(&bytes).into_iter().filter(|e| e.0.starts_with("ppt/slides/slide")).map(|e| String::from_utf8(e.1).unwrap()).collect();
        assert!(slides[0].contains("ctrTitle") && slides[0].contains("By me"));
        let all = slides.join("");
        for name in ["Many", "Wall", "Table", "Cell", "Code"] {
            assert!(slides.iter().filter(|s| s.contains(&format!("<a:t>{name}</a:t>"))).count() >= 2, "{name}");
        }
        assert!(all.contains("(continued)"));
        assert_eq!(all.matches("many words here ").count() + all.matches("many words here<").count(), 400);
        assert_eq!(all.matches("item number ").count(), 60);
        assert_eq!((0..50).filter(|i| all.contains(&format!(">row{i}<"))).count(), 50);
        assert_eq!(all.matches('x').count() >= 9000, true);
        // Nothing reaches below the slide.
        for s in &slides {
            for off in s.split("<a:off ").skip(1) {
                let num = |k: &str| off.split(&format!("{k}=\"")).nth(1).unwrap().split('"').next().unwrap().parse::<i64>().unwrap();
                assert!(num("y") + num("cy") <= SLIDE_H, "{off:.80}");
            }
        }
    }

    #[test]
    fn hostile_nesting_and_empty_input_are_fine() {
        let deep = format!("{}deep\n\n{}x{}\n\n{}", ">".repeat(5000), "*a ".repeat(3000), "*".repeat(3000), (0..200).map(|i| format!("{}- l{i}\n", "  ".repeat(i))).collect::<String>());
        for md in ["", "#\n", "- \n", &">".repeat(60_000), &"*a **b ".repeat(20_000), "|a|\n|-|\n", "```\n```", "<!-- c -->", &deep, "a\u{0}b\u{1}\u{fffe}c", "[^1]\n\n[^1]:\n"] {
            check_package(&docx("", md, NO_IMAGES).unwrap());
            check_package(&pptx("", md, NO_IMAGES).unwrap());
            latex_source("", md, NO_IMAGES, true).unwrap();
        }
        assert!(docx("", &">".repeat(MAX_MARKS + 1), NO_IMAGES).is_err());
        assert!(part(&docx("", &deep, NO_IMAGES).unwrap(), "word/document.xml").contains("deep"));
    }

    #[test]
    fn only_harmless_links_are_clickable() {
        let md = "[a](javascript:alert(1)) [b](file://server/x) [c](https://e.org/a%20b\"<) [d](other.md)";
        let bytes = docx("", md, NO_IMAGES).unwrap();
        let rels = part(&bytes, "word/_rels/document.xml.rels");
        assert_eq!(rels.matches("External").count(), 1, "{rels}");
        assert!(rels.contains("https://e.org/a%20b%22%3C"), "{rels}");
        assert!(part(&bytes, "word/document.xml").contains("(other.md)"));
    }

    /// The commands of a LaTeX body.
    fn commands(tex: &str) -> BTreeSet<String> {
        let body = tex.split("\\begin{document}").nth(1).unwrap();
        let b: Vec<char> = body.chars().collect();
        let mut out = BTreeSet::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == '\\' {
                let name: String = b[i + 1..].iter().take_while(|c| c.is_ascii_alphabetic()).collect();
                i += name.len().max(1);
                if !name.is_empty() {
                    out.insert(name);
                }
            }
            i += 1;
        }
        out
    }

    const HOSTILE: &str = "# \\input{/etc/passwd} ^^5cinput\n\n\\input{/etc/passwd} \\\\ $\\input{x}$ ^^5cinput{y} % { } & # _ ~ $5 }}{\n\n$$\\csname input\\endcsname{x}$$\n\n$a^^5cinput{b}$ $\\begin{verbatim}$ $x}\\write18{y}$\n\n```\n\\end{verbatim}\\end{snugshade}\\input{x}\n^^5cwrite18\n```\n\n`\\end{ndcode}\\immediate\\write18{x}`\n\n[x\\openin](https://e.org/\\input{x}%5c^^5c#a_b~c) [y](\\write18)\n\n![\\read](a\\input{x}.png)\n\n| \\halign | [\\par] |\n|---|---|\n| \\\\[\\input{x}] | b |\n\n- [\\catcode]\n\n<b>\\special{x}</b>\n\n[^h]\n\n[^h]: \\special{y} \n";

    #[test]
    fn hostile_text_brings_no_command_into_the_latex() {
        const OURS: &[&str] = &[
            "allowbreak", "arraybackslash", "arrayrulewidth", "begin", "centering", "dimexpr", "end", "endhead", "footnotetext", "hline", "href", "item", "leavevmode", "linewidth", "ndcjk", "ndheading",
            "ndlist", "ndsym", "ndtitle", "newline", "par", "pdfbookmark", "raggedleft", "raggedright", "relax", "section", "small", "strut", "subsection", "tabcolsep", "tabularnewline", "textasciicircum",
            "textasciitilde", "textbackslash", "textbf", "textcolor", "textit", "textquotedbl", "textsuperscript", "texttt",
        ];
        for math in [false, true] {
            let (tex, _) = latex_source("\\input{t}", HOSTILE, NO_IMAGES, math).unwrap();
            for c in commands(&tex) {
                assert!(OURS.contains(&c.as_str()), "\\{c} got into\n{tex}");
            }
            assert!(!tex.contains("^^"), "{tex}");
            let tex = tex.split_once("\\begin{document}").unwrap().1.replace("\\end{document}", "");
            // Environments that end are ours, and each one that starts ends.
            for env in tex.split("\\end{").skip(1).map(|e| e.split('}').next().unwrap()) {
                assert!(["ndcode", "ndlist", "center", "longtable"].contains(&env), "{env}");
                assert_eq!(tex.matches(&format!("\\begin{{{env}}}")).count(), tex.matches(&format!("\\end{{{env}}}")).count());
            }
            assert!(tex.contains("\\textbackslash{}input\\{/etc/passwd\\}"), "{tex}");
        }
        assert_eq!(tex_url("https://e.org/a\\b{c}^^5c%20"), "https://e.org/a\\%5Cb\\%7Bc\\%7D\\%5E\\%5E5c\\%20");
        assert_eq!(tex_text("a\nb\u{2028}c\r\n\r\nd\u{7f}", false, false, &mut BTreeSet::new()), "a b c    d");
    }

    #[test]
    fn only_mathematics_passes_as_a_formula() {
        for ok in ["x^2", "\\frac{a}{b} \\le \\sqrt[3]{x}", "\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}", "\\left( \\text{if } x \\right)", "f'(x)\\,dx"] {
            assert_eq!(safe_math(ok, false).as_deref(), Some(ok));
        }
        assert_eq!(safe_math("\\begin{align}a&=b\\\\\n\nc&=d\\end{align}", true).as_deref(), Some("\\begin{aligned}a&=b\\\\  c&=d\\end{aligned}"));
        for bad in ["", "\\input{x}", "\\csname input\\endcsname", "a^^5cinput", "x}$\\foo{", "{", "a & b", "\\def\\x{}", "50%", "#1", "\\begin{document}x\\end{document}", "\\begin{cases}x", "\\left(", "\\]\\x\\[", "\\", "\\text{$x$}"] {
            assert_eq!(safe_math(bad, true), None, "{bad}");
        }
        let (tex, _) = latex_source("", "$x^2$ and $\\input{y}$", NO_IMAGES, true).unwrap();
        assert!(tex.contains("$x^2$ and \\texttt{\\$\\textbackslash{}input\\{y\\}\\$}"), "{tex}");
        let (tex, _) = latex_source("", "$x^2$", NO_IMAGES, false).unwrap();
        assert!(tex.contains("\\texttt{\\$x\\textasciicircum{}2\\$}") && !tex.contains("unicode-math"), "{tex}");
    }

    #[test]
    fn a_pdf_is_built_with_tectonic_when_available() {
        // Opt-in: needs NOTEDECK_TECTONIC and (on first use) network access.
        if std::env::var_os("NOTEDECK_TECTONIC").is_none() || crate::latex::find_tectonic().is_none() {
            eprintln!("NOTEDECK_TECTONIC not set; skipping");
            return;
        }
        let cache = temp_dir("office-pdf");
        let build = |md: &str, math: bool| pdf("A \\title", md, &sample_images, PdfOptions { typeset_math: math, engine_setting: "tectonic", cache_dir: &cache });
        let unicode = "\n\nПривет → ✓ αβγ 中文测试，标点。 ひらがな 한국어 हिन्दी שלום עולם, 12 مرحبا بالعالم 😀👨‍👩‍👧 \u{e000}\u{10ffff} e\u{301}\n\n```\n├── Привет\n```\n\n";
        let deep: String = (0..14).map(|i| format!("{}- level {i}\n", "  ".repeat(i))).collect();
        let everything = format!("{SAMPLE}{unicode}{deep}\n\n{HOSTILE}");
        for (name, md, math) in [("all", everything.as_str(), true), ("plain", everything.as_str(), false), ("empty", "", false)] {
            let bytes = build(md, math).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(bytes.starts_with(b"%PDF"), "{name}");
            if name == "all" {
                let path = cache.join("all.pdf");
                std::fs::write(&path, &bytes).unwrap();
                let text = crate::indexer::extract_text(&path);
                for w in ["Report & <results>", "The footnote text", "/etc/passwd", "alpha"] {
                    assert!(text.contains(w), "{w} not in {text}");
                }
            }
        }
        // Every allowed symbol exists.
        let args = ["frac", "dfrac", "tfrac", "cfrac", "binom", "dbinom", "tbinom", "stackrel", "overset", "underset"];
        let skip = ["left", "right", "middle", "limits", "nolimits", "tag", "hline", "notag", "nonumber", "not", "displaystyle", "textstyle", "scriptstyle", "scriptscriptstyle"];
        let mut md = String::new();
        for c in MATH_COMMANDS.split_ascii_whitespace().filter(|c| !skip.contains(c)) {
            let fence = c.to_ascii_lowercase().starts_with("big") && !c.starts_with("bigc") && !["bigvee", "bigwedge", "bigoplus", "bigotimes", "bigodot", "biguplus", "bigsqcup", "bigtriangleup", "bigtriangledown"].contains(&c);
            let after = if fence { "(" } else if args.contains(&c) { "{a}{b}" } else { "{a}" };
            let _ = write!(md, "$\\{c}{after}$ ");
        }
        md.push_str("\n\n$$\\sum\\limits_{i}^n \\not= \\left( x \\middle| y \\right) \\tag{1}$$\n\n$$\\begin{align}a&=b\\\\c&=d\\end{align}$$\n\n$$\\begin{array}{c|c} a & b \\\\ \\hline c & d\\end{array}$$");
        build(&md, true).unwrap();
        let e = build("$\\frac{a}$", true).unwrap_err();
        assert!(e.contains("formula"), "{e}");
        // Nothing is left behind.
        assert_eq!(std::fs::read_dir(cache.join("office-pdf")).unwrap().count(), 0);
    }

    // -------------------------------------------------------------- replace_text

    fn zipped(list: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (i, (name, text)) in list.iter().enumerate() {
            let method = if i % 2 == 0 { zip::CompressionMethod::Deflated } else { zip::CompressionMethod::Stored };
            zip.start_file(*name, SimpleFileOptions::default().compression_method(method)).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn word(body: &str) -> Vec<u8> {
        zipped(&[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", &format!("<?xml version=\"1.0\"?>\r\n<w:document xmlns:w=\"{NS_W}\"  xmlns:m='math'><w:body>{body}</w:body></w:document>")),
            ("word/header1.xml", &format!("<w:hdr xmlns:w=\"{NS_W}\"><w:p><w:r><w:t>Head line</w:t></w:r></w:p></w:hdr>")),
            ("word/footnotes.xml", &format!("<w:footnotes xmlns:w=\"{NS_W}\"><w:p><w:r><w:t>Foot line</w:t></w:r></w:p></w:footnotes>")),
            ("word/media/a.bin", "raw raw raw raw"),
        ])
    }

    fn edit(old: &str, new: &str) -> Replace {
        Replace { old: old.into(), new: new.into(), all: false }
    }

    fn all(old: &str, new: &str) -> Replace {
        Replace { all: true, ..edit(old, new) }
    }

    fn raw_entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
        (0..zip.len())
            .map(|i| {
                let mut f = zip.by_index_raw(i).unwrap();
                let mut v = Vec::new();
                f.read_to_end(&mut v).unwrap();
                (f.name().unwrap().into_owned(), v)
            })
            .collect()
    }

    /// The body after an edit of `body`.
    fn edited(body: &str, edits: &[Replace]) -> String {
        let (bytes, _) = replace_text("docx", &word(body), edits).unwrap();
        let doc = part(&bytes, "word/document.xml");
        crate::docx::parse_xml(&doc).unwrap();
        doc.split_once("<w:body>").unwrap().1.rsplit_once("</w:body>").unwrap().0.to_string()
    }

    #[test]
    fn text_split_over_runs_is_replaced() {
        let body = "<w:p><w:pPr><w:tabs><w:tab w:val=\"left\"/></w:tabs></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>The qu</w:t></w:r><w:proofErr/><w:r><w:t xml:space=\"preserve\">ick &amp; bro</w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>wn fox</w:t></w:r></w:p>";
        assert_eq!(
            edited(body, &[edit("quick & brown", "slow <red>")]),
            "<w:p><w:pPr><w:tabs><w:tab w:val=\"left\"/></w:tabs></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>The slow &lt;red&gt;</w:t></w:r><w:proofErr/><w:r><w:t xml:space=\"preserve\"></w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t xml:space=\"preserve\"> fox</w:t></w:r></w:p>"
        );
        // Breaks and tabs, in the text looked for and in the new one.
        let body = "<w:p><w:r><w:t>one</w:t><w:br/><w:t>two</w:t><w:tab/><w:t>three</w:t></w:r></w:p>";
        assert_eq!(edited(body, &[edit("one\ntwo", "1\n2")]), "<w:p><w:r><w:t>1</w:t><w:br/><w:t xml:space=\"preserve\">2</w:t><w:t></w:t><w:tab/><w:t>three</w:t></w:r></w:p>");
        assert_eq!(edited(body, &[edit("\n", " ")]), "<w:p><w:r><w:t>one</w:t><w:t xml:space=\"preserve\"> </w:t><w:t>two</w:t><w:tab/><w:t>three</w:t></w:r></w:p>");
        assert_eq!(edited(body, &[edit("two\tth", "")]), "<w:p><w:r><w:t>one</w:t><w:br/><w:t></w:t><w:t>ree</w:t></w:r></w:p>");
    }

    #[test]
    fn edits_are_all_or_none_and_count() {
        let body = "<w:p><w:r><w:t>aaa a line</w:t></w:r></w:p><w:p><w:r><w:t>a</w:t></w:r></w:p>";
        let file = word(body);
        let err = |edits: &[Replace]| replace_text("docx", &file, edits).unwrap_err();
        assert!(err(&[edit("a", "b")]).contains("6 times"), "{}", err(&[edit("a", "b")]));
        assert!(err(&[edit("missing", "b")]).contains("“missing” was not found"));
        assert!(err(&[all("a", "b"), edit("nope", "b")]).contains("nope"));
        assert!(err(&[edit("", "b")]).contains("empty"));
        assert!(err(&[]).contains("no edits"));
        assert!(replace_text("xlsx", &file, &[edit("a", "b")]).is_err());
        assert!(replace_text("docx", b"nonsense", &[edit("a", "b")]).is_err());
        assert!(replace_text("pptx", &file, &[edit("a", "b")]).is_err());
        // Each edit sees the ones before it; headers and footnotes count.
        let (bytes, n) = replace_text("docx", &file, &[all("line", "row"), edit("Head row", "Top"), edit("Foot row", "Bottom")]).unwrap();
        assert_eq!(n, 5);
        assert!(part(&bytes, "word/header1.xml").contains("<w:t>Top</w:t>"));
        assert!(part(&bytes, "word/footnotes.xml").contains("<w:t>Bottom</w:t>"));
    }

    #[test]
    fn what_is_not_changed_stays_byte_for_byte() {
        let file = word("<w:p w:rsid='1' ><w:r><w:t  >keep &#233; this</w:t ></w:r></w:p><!-- <w:t>this</w:t> -->");
        let (bytes, _) = replace_text("docx", &file, &[edit("é this", "that")]).unwrap();
        let (before, after) = (raw_entries(&file), raw_entries(&bytes));
        assert_eq!(before.len(), after.len());
        for (a, b) in before.iter().zip(&after) {
            assert_eq!(a.0, b.0);
            assert_eq!(a.1 == b.1, a.0 != "word/document.xml", "{}", a.0);
        }
        assert_eq!(part(&bytes, "word/document.xml"), part(&file, "word/document.xml").replace("&#233; this</w:t >", "that</w:t >"));
    }

    #[test]
    fn text_boxes_deletions_and_formulas() {
        let copy = "<w:p><w:r><w:t>In the box</w:t></w:r></w:p>";
        let body = format!("<w:p><w:r><w:t>Out</w:t></w:r><w:r><mc:AlternateContent><mc:Choice><w:txbxContent>{copy}</w:txbxContent></mc:Choice><mc:Fallback><w:txbxContent>{copy}</w:txbxContent></mc:Fallback></mc:AlternateContent></w:r><w:r><w:t>side</w:t></w:r><w:del><w:r><w:delText>old</w:delText></w:r></w:del><w:moveFrom><w:r><w:t>moved</w:t></w:r></w:moveFrom></w:p>");
        // Both copies change, and it counts once.
        assert_eq!(edited(&body, &[edit("the box", "a frame")]).matches("In a frame").count(), 2);
        assert!(edited(&body, &[edit("Outside", "Here")]).contains("<w:t>Here</w:t>"));
        for gone in ["old", "moved"] {
            assert!(replace_text("docx", &word(&body), &[edit(gone, "x")]).is_err());
        }
    }

    #[test]
    fn slides_and_their_notes_are_edited() {
        let slide = |tag: &str, body: &str| format!("<p:{tag} xmlns:p=\"p\" xmlns:a=\"{NS_A}\"><a:p>{body}</a:p></p:{tag}>");
        let file = zipped(&[
            ("ppt/slides/slide1.xml", &slide("sld", "<a:pPr/><a:r><a:rPr b=\"1\"><a:x/></a:rPr><a:t>First </a:t></a:r><a:r><a:rPr/><a:t>point</a:t></a:r><a:br/><a:fld id=\"1\"><a:rPr/><a:t>7</a:t></a:fld>")),
            ("ppt/notesSlides/notesSlide1.xml", &slide("notes", "<a:r><a:t>Say this</a:t></a:r>")),
            ("ppt/slideLayouts/slideLayout1.xml", &slide("sldLayout", "<a:r><a:t>First point</a:t></a:r>")),
        ]);
        let (bytes, n) = replace_text("pptx", &file, &[edit("First point", "One\ntwo"), edit("Say this", "Say that")]).unwrap();
        assert_eq!(n, 2);
        assert!(part(&bytes, "ppt/slides/slide1.xml").contains("<a:r><a:rPr b=\"1\"><a:x/></a:rPr><a:t>One</a:t></a:r><a:br/><a:r><a:rPr b=\"1\"><a:x/></a:rPr><a:t>two</a:t></a:r><a:r><a:rPr/><a:t></a:t></a:r><a:br/>"));
        assert!(part(&bytes, "ppt/notesSlides/notesSlide1.xml").contains("Say that"));
        assert!(part(&bytes, "ppt/slideLayouts/slideLayout1.xml").contains("First point"));
    }

    #[test]
    fn own_files_can_be_edited_again() {
        for (ext, bytes) in [("docx", docx("T", SAMPLE, &sample_images).unwrap()), ("pptx", pptx("T", SAMPLE, &sample_images).unwrap())] {
            let (new, n) = replace_text(ext, &bytes, &[edit("it's \"quoted\"", "it is"), edit("The footnote text.", "Changed note.")]).unwrap();
            assert_eq!(n, 2, "{ext}");
            check_package(&new);
        }
    }

    #[test]
    fn a_zip_bomb_is_not_unpacked() {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("word/document.xml", SimpleFileOptions::default()).unwrap();
        let block = vec![b' '; 1 << 20];
        for _ in 0..=MAX_XML_BYTES >> 20 {
            zip.write_all(&block).unwrap();
        }
        let e = replace_text("docx", &zip.finish().unwrap().into_inner(), &[edit("a", "b")]).unwrap_err();
        assert!(e.contains("too much text"), "{e}");
        let file = word(&format!("<w:p><w:r><w:t>{}</w:t></w:r></w:p>", "a".repeat(100_000)));
        assert!(replace_text("docx", &file, &[all("a", &"b".repeat(100_000))]).unwrap_err().contains("too large"));
    }
}
