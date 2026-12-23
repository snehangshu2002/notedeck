//! Tools for PDF files: the user's highlights and comments, and pages as images.

use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use notedeck_types::PdfAnnotation;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::defs::{def, file, Def, Does};
use super::{args, At, Ctx, Level, Part, Reply, R};
use crate::pdftext::{self, Glyph, PageLayout};
use crate::{commands, db, embeds, pdfpages};

const MAX_PDF: u64 = 100 * 1024 * 1024;
const MAX_PAGES: usize = 4;
/// In characters.
const MAX_FIND: usize = 2000;
const MAX_COMMENT: usize = 10_000;
/// On one file. The list and the file that mirrors them would grow without end.
const MAX_HIGHLIGHTS: usize = 1000;
/// Longest text of highlights and comments in one list, in characters.
const MAX_LIST: usize = 40_000;
const READING: Duration = Duration::from_secs(30);

pub fn defs() -> Vec<Def> {
    let color = json!({ "type": "string", "description": "yellow (default), green, blue, pink, or #rrggbb" });
    let comment = json!({ "type": "string", "description": "The user sees it at the highlight; empty for none" });
    let id = json!({ "type": "string", "description": "From list_highlights" });
    vec![
        def("list_highlights", "List PDF highlights", Does::Read, list_highlights,
            "List the highlights and comments the user has on a PDF: id, page, highlighted text, comment, colour.",
            &["path"], file(json!({ "page": { "type": "integer", "minimum": 1, "description": "Only this page" } }))),
        def("add_highlight", "Highlight text in a PDF", Does::Add, add_highlight,
            "Highlight text on a page of a PDF, optionally with a comment. NoteDeck finds the text on the page; take it as read_file gives it. Line breaks and spaces don't have to match, upper and lower case do. The highlight is kept by NoteDeck, the PDF file is not changed.",
            &["path", "page", "text"], file(json!({
                "page": { "type": "integer", "minimum": 1, "description": "From 1" },
                "text": { "type": "string", "description": "The words to highlight, up to 2000 characters" },
                "comment": comment,
                "color": color,
                "occurrence": { "type": "integer", "minimum": 1, "description": "Which one, if the text is on the page more than once" },
            }))),
        def("update_highlight", "Change a PDF highlight", Does::Change, update_highlight,
            "Change the comment or colour of a highlight. Only what you give changes.",
            &["path", "id"], file(json!({ "id": id, "comment": comment, "color": color }))),
        def("delete_highlight", "Delete a PDF highlight", Does::Change, delete_highlight,
            "Delete one highlight and its comment. It can't be restored.",
            &["path", "id"], file(json!({ "id": id }))),
        def("read_pdf_pages", "See PDF pages as images", Does::Read, read_pdf_pages,
            "Get pages of a PDF as images, to read scanned pages, figures, tables and formulas. For plain text use read_file, which costs less.",
            &["path", "pages"], file(json!({ "pages": { "type": "string", "description": "A page or a range of at most 4, such as \"3\" or \"2-5\"" } }))),
    ]
}

/// A PDF that is there, checked for `need`.
fn pdf(ctx: &Ctx, library: &Option<Value>, path: &str, need: Level) -> R<At> {
    let at = ctx.existing(library, path, need)?;
    if at.kind() != "pdf" || at.is_dir()? {
        return Err(format!("\u{201c}{}\u{201d} is not a PDF file.", at.rel));
    }
    Ok(at)
}

/// The PDF as a file on this computer, small enough to read.
fn local(at: &At) -> R<std::path::PathBuf> {
    if super::files::size_of(at)? > MAX_PDF {
        return Err("The PDF is larger than 100 MB, which is too much to read here.".into());
    }
    match &at.abs {
        Some(abs) => Ok(abs.clone()),
        None => at.loc.local_file(&at.rel),
    }
}

fn highlights(ctx: &Ctx, at: &At) -> R<Vec<PdfAnnotation>> {
    // Without the app, highlights may still have to follow a file that was renamed.
    ctx.refresh_index(at.root);
    let db = ctx.state.db(at.root)?;
    let conn = super::lock(&db);
    db::get_pdf_annotations(&conn, &at.rel).map_err(super::e)
}

/// The highlight `id`, if it is one of this file: an id alone could name one in a closed folder.
fn highlight(ctx: &Ctx, at: &At, id: &str) -> R<PdfAnnotation> {
    highlights(ctx, at)?.into_iter().find(|a| a.id == id).ok_or_else(|| format!("\u{201c}{}\u{201d} has no highlight with this id. Get the ids with list_highlights.", at.rel))
}

fn colour(wanted: &str) -> R<String> {
    let color = embeds::sanitize_annot_color(wanted);
    if color != wanted.trim().to_ascii_lowercase() {
        return Err("The colour has to be yellow, green, blue, pink or #rrggbb.".into());
    }
    Ok(color)
}

fn check_comment(comment: &str) -> R<()> {
    if comment.chars().count() > MAX_COMMENT {
        return Err("The comment is longer than 10000 characters.".into());
    }
    // The file that mirrors highlights holds them in a ``` block.
    if comment.contains("```") || comment.contains('\0') {
        return Err("A comment can't hold ``` or NUL characters. Leave them out.".into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    library: Option<Value>,
    path: String,
    page: Option<i64>,
}

fn list_highlights(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: List = args(v)?;
    let at = pdf(ctx, &a.library, &a.path, Level::Read)?;
    let all = highlights(ctx, &at)?;
    let mut out = Vec::new();
    let mut left = MAX_LIST;
    let mut more = None;
    for h in all.iter().filter(|h| a.page.is_none_or(|p| h.page == p)) {
        // Highlights made in the app can be of any length.
        let cut = |s: &str| if s.chars().count() > 4000 { s.chars().take(4000).chain(['\u{2026}']).collect() } else { s.to_string() };
        let (text, comment) = (cut(&h.quote), cut(&h.comment));
        let length = text.chars().count() + comment.chars().count() + 100;
        if length > left {
            more = Some(h.page);
            break;
        }
        left -= length;
        out.push(json!({ "id": h.id, "page": h.page, "text": text, "comment": comment, "color": h.color, "changed": super::files::time(h.updated) }));
    }
    let mut answer = json!({ "library": at.root, "path": at.rel, "highlights": out });
    if let Some(page) = more {
        answer["more"] = format!("There are more highlights, from page {page} on: ask for one page with `page`.").into();
    }
    Ok(Reply::json(&answer))
}

// ------------------------------------------------------------------ finding text on a page

/// A character as it is compared: ligatures written out, one kind of quote and hyphen.
fn plain(c: char) -> &'static [char] {
    match c {
        '\u{fb00}' => &['f', 'f'],
        '\u{fb01}' => &['f', 'i'],
        '\u{fb02}' => &['f', 'l'],
        '\u{fb03}' => &['f', 'f', 'i'],
        '\u{fb04}' => &['f', 'f', 'l'],
        '\u{fb05}' | '\u{fb06}' => &['s', 't'],
        '\u{2018}' | '\u{2019}' => &['\''],
        '\u{201c}' | '\u{201d}' => &['"'],
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2212}' => &['-'],
        _ => &[],
    }
}

/// White space, soft hyphens and control characters don't count.
fn counted(c: char) -> impl Iterator<Item = char> {
    let skip = c.is_whitespace() || c.is_control() || c == '\u{ad}' || c == '\u{200b}';
    let written = plain(c);
    let own = (written.is_empty() && !skip).then_some(c);
    written.iter().copied().chain(own)
}

struct Letter {
    c: char,
    /// A hyphen at the end of a line: it may be there or not.
    optional: bool,
    glyph: usize,
}

fn length(v: [f64; 2]) -> f64 {
    v[0].hypot(v[1])
}

/// The direction of the baseline, of length 1.
fn direction(g: &Glyph) -> [f64; 2] {
    let (a, u) = (length(g.along), length(g.up));
    if a > 1e-6 {
        [g.along[0] / a, g.along[1] / a]
    } else if u > 1e-6 {
        [-g.up[1] / u, g.up[0] / u]
    } else {
        [1.0, 0.0]
    }
}

/// How far `b` starts along the line of `a`, and how far beside it.
fn offset(a: &Glyph, b: &Glyph) -> (f64, f64) {
    let d = direction(a);
    let v = [b.at[0] - a.at[0], b.at[1] - a.at[1]];
    (v[0] * d[0] + v[1] * d[1], (v[1] * d[0] - v[0] * d[1]).abs())
}

fn same_line(a: &Glyph, b: &Glyph) -> bool {
    let (d, e) = (direction(a), direction(b));
    d[0] * e[0] + d[1] * e[1] > 0.98 && offset(a, b).1 < 0.6 * length(a.up).max(length(b.up))
}

fn letters(glyphs: &[Glyph]) -> Vec<Letter> {
    let mut out: Vec<Letter> = Vec::new();
    for (i, g) in glyphs.iter().enumerate() {
        for c in g.text.chars().flat_map(counted) {
            // The one before was the last of its line: a hyphen there only divides a word.
            let n = out.len();
            if n >= 2 && out[n - 1].c == '-' && out[n - 2].c.is_alphabetic() && !same_line(&glyphs[out[n - 1].glyph], g) {
                out[n - 1].optional = true;
            }
            out.push(Letter { c, optional: false, glyph: i });
        }
    }
    out
}

/// The text to look for: its letters, and whether each may be missing on the page.
fn needle(text: &str) -> Vec<(char, bool)> {
    let mut out: Vec<(char, bool)> = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        for p in counted(c) {
            let mut rest = chars.clone();
            let breaks = p == '-' && std::iter::from_fn(|| rest.next_if(|c| c.is_whitespace())).any(|c| c == '\n');
            out.push((p, breaks));
        }
    }
    out
}

/// Every place where the text is, as (first, last) letter.
fn find(hay: &[Letter], needle: &[(char, bool)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < hay.len() {
        let (mut i, mut j) = (start, 0);
        while j < needle.len() {
            if hay.get(i).is_some_and(|h| h.c == needle[j].0) {
                i += 1;
                j += 1;
            } else if needle[j].1 {
                j += 1;
            } else if j > 0 && hay.get(i).is_some_and(|h| h.optional) {
                i += 1;
            } else {
                break;
            }
        }
        if j == needle.len() && i > start {
            out.push((start, i - 1));
            start = i;
        } else {
            start += 1;
        }
    }
    out
}

/// A rectangle as the app keeps it: parts of the page's width and height, from its top left.
#[derive(Serialize, Debug, Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// One rectangle for each line of the glyphs, or why that can't be told.
fn rects(page: &PageLayout, glyphs: &[Glyph]) -> Result<Vec<Rect>, &'static str> {
    let visible: Vec<&Glyph> = glyphs.iter().filter(|g| !g.text.trim().is_empty()).collect();
    if visible.iter().any(|g| g.unsure) {
        return Err("its font does not say reliably how wide the letters are");
    }
    let flat = visible.iter().filter(|g| length(g.along) < 0.02 * length(g.up)).count();
    if visible.is_empty() || flat * 5 > visible.len() || visible.iter().any(|g| !(0.5..=2000.0).contains(&length(g.up))) {
        return Err("its letters have no usable sizes");
    }
    if visible.iter().any(|g| direction(g).iter().all(|d| d.abs() > 0.09)) {
        return Err("the text is slanted");
    }
    // [left, top, right, bottom] of each line.
    let mut lines: Vec<[f64; 4]> = Vec::new();
    // The first and the last glyph of the line that is being collected.
    let mut ends: Option<(&Glyph, &Glyph)> = None;
    for &g in &visible {
        let joins = ends.is_some_and(|(first, before)| {
            let size = length(g.up);
            let gap = offset(before, g).0 - length(before.along);
            same_line(first, g) && (-size..3.0 * size).contains(&gap)
        });
        if !joins {
            lines.push([f64::MAX, f64::MAX, f64::MIN, f64::MIN]);
        }
        ends = Some((ends.filter(|_| joins).map_or(g, |e| e.0), g));
        let Some(line) = lines.last_mut() else { continue };
        // From a little under the baseline to the top of tall letters.
        for (end, height) in [(0.0, -0.22), (0.0, 0.8), (1.0, -0.22), (1.0, 0.8)] {
            let x = g.at[0] + end * g.along[0] + height * g.up[0];
            let y = g.at[1] + end * g.along[1] + height * g.up[1];
            *line = [line[0].min(x), line[1].min(y), line[2].max(x), line[3].max(y)];
        }
    }
    let round = |n: f64| (n.clamp(0.0, 1.0) * 100_000.0).round() / 100_000.0;
    let out: Vec<Rect> = lines
        .iter()
        .map(|l| {
            let (x, y) = (round(l[0] / page.width), round(l[1] / page.height));
            Rect { x, y, w: round(l[2] / page.width - x), h: round(l[3] / page.height - y) }
        })
        .filter(|r| r.w > 0.0 && r.h > 0.0)
        .collect();
    if out.is_empty() || out.len() > 200 {
        return Err("the text is spread over the page in too many pieces");
    }
    Ok(out)
}

/// The rectangles of `text` on the page, or what to do.
fn locate(page: &PageLayout, number: u32, text: &str, occurrence: Option<usize>) -> R<Vec<Rect>> {
    let wanted = needle(text);
    if wanted.iter().all(|w| w.1) {
        return Err("Give the text to highlight.".into());
    }
    let hay = letters(&page.glyphs);
    if hay.is_empty() {
        return Err(format!("Page {number} has no text that can be read: it may be a scan. It can't be highlighted here; see it with read_pdf_pages."));
    }
    let found = find(&hay, &wanted);
    let &(first, last) = match (found.len(), occurrence) {
        (0, _) => return Err(format!("This text is not on page {number}. Copy it as read_file gives it (upper and lower case count), and check the page number.")),
        (1, None) => &found[0],
        (n, None) => return Err(format!("The text is on page {number} {n} times. Give `occurrence` (1 to {n}, in the order of the page's text) or more of the text around it.")),
        (n, Some(o)) => found.get(o.wrapping_sub(1)).ok_or(format!("`occurrence` is {o}, but the text is on page {number} {n} times."))?,
    };
    rects(page, &page.glyphs[hay[first].glyph..=hay[last].glyph]).map_err(|why| format!("The text is there, but where on the page it is can't be worked out: {why}. Nothing was highlighted."))
}

/// The text as it is kept with a highlight: on one line, divided words joined.
fn quote(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let mut out = String::new();
    for line in lines {
        let divided = out.ends_with('-') && out.chars().rev().nth(1).is_some_and(char::is_alphabetic) && line.starts_with(char::is_lowercase);
        if divided {
            out.pop();
        } else if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&line.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    out
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    library: Option<Value>,
    path: String,
    page: u32,
    text: String,
    #[serde(default)]
    comment: String,
    color: Option<String>,
    occurrence: Option<usize>,
}

fn add_highlight(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: Add = args(v)?;
    let at = pdf(ctx, &a.library, &a.path, Level::Write)?;
    let color = colour(a.color.as_deref().unwrap_or("yellow"))?;
    check_comment(&a.comment)?;
    if a.text.chars().count() > MAX_FIND {
        return Err("The text is longer than 2000 characters. Highlight it in several parts.".into());
    }
    if a.text.contains("```") {
        return Err("The text can't hold ```. Highlight the words around it.".into());
    }
    if a.page == 0 {
        return Err("Pages are counted from 1.".into());
    }
    let file = local(&at)?;
    let read = ctx.unlocked(|| pdftext::read_page(&file, a.page, READING));
    let count = read.page_count.ok_or("This file can't be read as a PDF.")?;
    let layout = read
        .layout
        .ok_or_else(|| format!("There is no page {}: the PDF has {count}.", a.page))?
        .map_err(|why| format!("Page {} can't be highlighted here: {why}.", a.page))?;
    let rects = locate(&layout, a.page, &a.text, a.occurrence)?;
    if highlights(ctx, &at)?.len() >= MAX_HIGHLIGHTS {
        return Err("This PDF has 1000 highlights already, which is the most a client may make.".into());
    }
    let rect_json = serde_json::to_string(&rects).map_err(super::e)?;
    let made = commands::add_pdf_annotation_sync(ctx.state, at.root, at.rel.clone(), a.page.into(), rect_json, quote(&a.text), a.comment, color)?;
    ctx.details_changed(at.root);
    Ok(Reply::json(&json!({ "added": made.id, "library": at.root, "path": at.rel, "page": made.page, "text": made.quote, "color": made.color, "lines": rects.len() })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    library: Option<Value>,
    path: String,
    id: String,
    comment: Option<String>,
    color: Option<String>,
}

fn update_highlight(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: Update = args(v)?;
    let at = pdf(ctx, &a.library, &a.path, Level::Write)?;
    if a.comment.is_none() && a.color.is_none() {
        return Err("Give a comment or a color.".into());
    }
    let color = a.color.as_deref().map(colour).transpose()?;
    a.comment.as_deref().map(check_comment).transpose()?;
    let old = highlight(ctx, &at, &a.id)?;
    let new = commands::update_pdf_annotation_sync(ctx.state, at.root, old.id, a.comment.unwrap_or(old.comment), color.unwrap_or(old.color))?;
    ctx.details_changed(at.root);
    Ok(Reply::json(&json!({ "updated": new.id, "library": at.root, "path": at.rel, "comment": new.comment, "color": new.color })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delete {
    library: Option<Value>,
    path: String,
    id: String,
}

fn delete_highlight(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: Delete = args(v)?;
    let at = pdf(ctx, &a.library, &a.path, Level::Write)?;
    let old = highlight(ctx, &at, &a.id)?;
    commands::delete_pdf_annotation_sync(ctx.state, at.root, old.id.clone())?;
    ctx.details_changed(at.root);
    Ok(Reply::json(&json!({ "deleted": old.id, "library": at.root, "path": at.rel, "page": old.page, "text": old.quote })))
}

// ------------------------------------------------------------------ pages as images

/// "3" or "2-4": the first and the last page.
fn page_range(text: &str) -> R<(u32, u32)> {
    let number = |s: &str| s.trim().parse::<u32>().ok().filter(|n| *n > 0);
    let (first, last) = text.split_once('-').unwrap_or((text, text));
    match (number(first), number(last)) {
        (Some(a), Some(b)) if a <= b && ((b - a) as usize) < MAX_PAGES => Ok((a, b)),
        (Some(a), Some(b)) if a <= b => Err(format!("At most {MAX_PAGES} pages in one call: ask for \"{a}-{}\", then go on.", a + MAX_PAGES as u32 - 1)),
        _ => Err("`pages` is a page number or a range, such as \"3\" or \"2-4\".".into()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadPages {
    library: Option<Value>,
    path: String,
    pages: String,
}

fn read_pdf_pages(ctx: &Ctx, v: Value) -> R<Reply> {
    show_pages(ctx, v, &pdfpages::Programs::default())
}

fn show_pages(ctx: &Ctx, v: Value, programs: &pdfpages::Programs) -> R<Reply> {
    let a: ReadPages = args(v)?;
    let at = pdf(ctx, &a.library, &a.path, Level::Read)?;
    let (first, mut last) = page_range(&a.pages)?;
    let file = local(&at)?;
    let (count, pictures) = ctx.unlocked(|| {
        let count = pdftext::read_page(&file, 0, READING).page_count;
        if let Some(count) = count {
            if first > count {
                return (Some(count), Err(format!("There is no page {first}: the PDF has {count}.")));
            }
            last = last.min(count);
        }
        let numbers: Vec<u32> = (first..=last).collect();
        (count, pdfpages::render(programs, &file, &numbers, &ctx.state.cache_dir))
    });
    let pictures = pictures?;
    let mut facts = json!({ "library": at.root, "path": at.rel, "shown": if first == last { first.to_string() } else { format!("{first}-{last}") } });
    if let Some(count) = count {
        facts["pages"] = count.into();
    }
    let mut reply = Reply::json(&facts);
    reply.parts.extend(pictures.into_iter().map(|p| Part::Image(STANDARD.encode(p.data), p.media.into())));
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::mcp::tests::Libs;

    fn stream(dict: &str, body: &str) -> String {
        format!("<<{dict}/Length {}>>\nstream\n{body}\nendstream", body.len())
    }

    /// A PDF of one page: `page` goes into its dictionary, `resources` next to the fonts F1
    /// (Helvetica) and F2 (Type3 with its own units), `more` are objects from number 6 on.
    fn pdf_with(page: &str, content: &str, resources: &str, more: &[String]) -> String {
        let mut objects = vec![
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
            format!("<</Type/Page/Parent 2 0 R{page}/Contents 4 0 R/Resources<</Font<</F1 5 0 R/F2<</Type/Font/Subtype/Type3/FontMatrix[0.01 0 0 0.01 0 0]/FirstChar 32/LastChar 122/Widths[{}]/Encoding/WinAnsiEncoding/CharProcs<<>>>>>>{resources}>>>>", "50 ".repeat(91)),
            stream("", content),
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>".to_string(),
        ];
        objects.extend_from_slice(more);
        let mut out = String::from("%PDF-1.5\n");
        let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for (i, o) in objects.iter().enumerate() {
            xref.push_str(&format!("{:010} 00000 n \n", out.len()));
            out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let start = out.len();
        out.push_str(&format!("{xref}trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF", objects.len() + 1));
        out
    }

    const LETTER: &str = "/MediaBox[0 0 612 792]";

    fn pdf(content: &str) -> String {
        pdf_with(LETTER, content, "", &[])
    }

    fn two_lines() -> String {
        pdf("BT /F1 20 Tf 100 700 Td (The quick brown fox) Tj 0 -24 Td (jumps over the quick dog, compli-) Tj 0 -24 Td (cated as it is) Tj ET")
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.001
    }

    /// The rectangles of `text` on page 1 of `file`.
    fn placed(l: &Libs, file: &str, text: &str) -> R<Vec<Rect>> {
        let read = pdftext::read_page(&l.dir.join(file), 1, READING);
        locate(&read.layout.ok_or("no page")??, 1, text, None)
    }

    #[test]
    fn highlights_are_added_listed_changed_and_deleted() {
        let l = Libs::new("mcp-pdf-crud");
        l.write("one/a.pdf", &two_lines());
        let added = l.ok("add_highlight", json!({ "library": 1, "path": "a.pdf", "page": 1, "text": "the  quick\ndog, complicated", "comment": "why?", "color": "green" }));
        assert_eq!((added["text"].as_str(), added["lines"].as_u64()), (Some("the quick dog, complicated"), Some(2)), "{added}");
        let id = added["added"].as_str().unwrap().to_string();

        let kept: Vec<Value> = serde_json::from_str(&db::get_pdf_annotations(&super::super::lock(&l.state.db(1).unwrap()), "a.pdf").unwrap()[0].rect_json).unwrap();
        // Helvetica 20: "jumps over " is 103.36 points wide, the baseline is 676 from the bottom.
        let r = &kept[0];
        assert!(close(r["x"].as_f64().unwrap(), 203.36 / 612.0), "{r}");
        assert!(close(r["y"].as_f64().unwrap(), (792.0 - 676.0 - 16.0) / 792.0), "{r}");
        assert!(close(r["h"].as_f64().unwrap(), 20.4 / 792.0), "{r}");
        assert!(l.read("one/.notedeck/sidecars/a.pdf.notes.md").contains("why?"));

        let list = l.ok("list_highlights", json!({ "library": 1, "path": "a.pdf" }));
        assert_eq!(list["highlights"][0]["comment"], "why?");
        assert_eq!(l.ok("list_highlights", json!({ "library": 1, "path": "a.pdf", "page": 2 }))["highlights"], json!([]));

        let changed = l.ok("update_highlight", json!({ "library": 1, "path": "a.pdf", "id": id, "color": "#ff0000" }));
        assert_eq!((changed["comment"].as_str(), changed["color"].as_str()), (Some("why?"), Some("#ff0000")));
        l.ok("delete_highlight", json!({ "library": 1, "path": "a.pdf", "id": id }));
        assert_eq!(l.ok("list_highlights", json!({ "library": 1, "path": "a.pdf" }))["highlights"], json!([]));
        assert!(l.err("delete_highlight", json!({ "library": 1, "path": "a.pdf", "id": id })).contains("list_highlights"));
        assert_eq!(l.read("one/a.pdf"), two_lines(), "the PDF is not changed");
    }

    #[test]
    fn text_that_is_missing_or_not_single_is_refused() {
        let l = Libs::new("mcp-pdf-refuse");
        l.write("one/a.pdf", &two_lines());
        l.write("one/a.md", "x");
        let add = |more: Value| {
            let mut a = json!({ "library": 1, "path": "a.pdf", "page": 1, "text": "quick" });
            a.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            a
        };
        assert!(l.err("add_highlight", add(json!({}))).contains("2 times"));
        assert!(l.err("add_highlight", add(json!({ "occurrence": 3 }))).contains("2 times"));
        assert!(l.err("add_highlight", add(json!({ "occurrence": 0 }))).contains("2 times"));
        assert!(l.err("add_highlight", add(json!({ "text": "Quick" }))).contains("read_file"));
        assert!(l.err("add_highlight", add(json!({ "text": " \n " }))).contains("Give the text"));
        assert!(l.err("add_highlight", add(json!({ "text": "x".repeat(2001) }))).contains("2000"));
        assert!(l.err("add_highlight", add(json!({ "page": 2 }))).contains("has 1"));
        assert!(l.err("add_highlight", add(json!({ "page": 0 }))).contains("from 1"));
        assert!(l.err("add_highlight", add(json!({ "color": "red; x" }))).contains("colour"));
        assert!(l.err("add_highlight", add(json!({ "comment": "```" }))).contains("```"));
        assert!(l.err("add_highlight", add(json!({ "comment": "x".repeat(10_001) }))).contains("10000"));
        assert!(l.err("add_highlight", add(json!({ "path": "a.md" }))).contains("not a PDF"));
        assert!(l.err("add_highlight", add(json!({ "path": "no.pdf" }))).contains("There is no"));
        assert!(l.err("update_highlight", json!({ "library": 1, "path": "a.pdf", "id": "x" })).contains("comment or a color"));
        l.ok("add_highlight", add(json!({ "occurrence": 2 })));
        assert_eq!(l.ok("list_highlights", json!({ "library": 1, "path": "a.pdf" }))["highlights"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn closed_and_read_only_folders_stay_so() {
        let l = Libs::new("mcp-pdf-closed");
        for f in ["one/a.pdf", "two/b.pdf", "three/c.pdf", "one/private/d.pdf"] {
            l.write(f, &two_lines());
        }
        let secret = commands::add_pdf_annotation_sync(&l.state, 1, "private/d.pdf".into(), 1, "[]".into(), "secretword".into(), String::new(), "yellow".into()).unwrap();
        // The id of a highlight in a closed folder, with a path that is open.
        for tool in ["update_highlight", "delete_highlight"] {
            let mut a = json!({ "library": 1, "path": "a.pdf", "id": secret.id });
            if tool == "update_highlight" {
                a["comment"] = "mine".into();
            }
            assert!(!l.err(tool, a).contains("secretword"));
        }
        assert_eq!(db::get_pdf_annotations(&super::super::lock(&l.state.db(1).unwrap()), "private/d.pdf").unwrap().len(), 1);
        assert!(l.err("list_highlights", json!({ "library": 1, "path": "private/d.pdf" })).contains("not open"));
        assert!(l.err("read_pdf_pages", json!({ "library": 1, "path": "private/d.pdf", "pages": "1" })).contains("not open"));
        assert!(l.err("list_highlights", json!({ "library": 3, "path": "c.pdf" })).contains("no open library"));
        l.ok("list_highlights", json!({ "library": 2, "path": "b.pdf" }));
        for (tool, a) in [
            ("add_highlight", json!({ "library": 2, "path": "b.pdf", "page": 1, "text": "fox" })),
            ("update_highlight", json!({ "library": 2, "path": "b.pdf", "id": "x", "comment": "" })),
            ("delete_highlight", json!({ "library": 2, "path": "b.pdf", "id": "x" })),
        ] {
            assert!(l.err(tool, a).contains("reading only"), "{tool}");
        }
    }

    #[test]
    fn places_on_turned_cropped_and_nested_pages() {
        let l = Libs::new("mcp-pdf-places");
        let line = "BT /F1 20 Tf 150 650 Td (Hello) Tj ET";
        let width = 45.56; // "Hello" in Helvetica 20
        for (turn, x, y, w, h) in [
            (0, 50.0 / 400.0, (700.0 - 666.0) / 400.0, width / 400.0, 20.4 / 400.0),
            (90, (645.6 - 300.0) / 400.0, 50.0 / 400.0, 20.4 / 400.0, width / 400.0),
            (180, (500.0 - 150.0 - width) / 400.0, (645.6 - 300.0) / 400.0, width / 400.0, 20.4 / 400.0),
            (270, (700.0 - 666.0) / 400.0, (500.0 - 150.0 - width) / 400.0, 20.4 / 400.0, width / 400.0),
        ] {
            l.write("one/p.pdf", &pdf_with(&format!("/MediaBox[0 0 612 792]/CropBox[100 300 500 700]/Rotate {turn}"), line, "", &[]));
            let r = placed(&l, "one/p.pdf", "Hello").unwrap()[0];
            assert!(close(r.x, x) && close(r.y, y) && close(r.w, w) && close(r.h, h), "{turn}: {r:?}");
        }
        // A form with its own matrix, drawn under a transformation, and the operator `'`.
        let form = stream("/Type/XObject/Subtype/Form/BBox[0 0 99 99]/Matrix[1 0 0 1 20 30]/Resources<</Font<</G 5 0 R>>>>", "BT /G 10 Tf (Inside) Tj ET");
        l.write("one/f.pdf", &pdf_with(LETTER, "q 2 0 0 2 100 200 cm /Fm Do Q BT /F1 10 Tf 12 TL 72 700 Td (above) Tj (below) ' ET", "/XObject<</Fm 6 0 R>>", &[form]));
        let r = placed(&l, "one/f.pdf", "Inside").unwrap()[0];
        assert!(close(r.x, 140.0 / 612.0) && close(r.y, (792.0 - 260.0 - 16.0) / 792.0), "{r:?}");
        let r = placed(&l, "one/f.pdf", "below").unwrap()[0];
        assert!(close(r.x, 72.0 / 612.0) && close(r.y, (792.0 - 688.0 - 8.0) / 792.0), "{r:?}");
    }

    #[test]
    fn ranges_of_widths_in_composite_fonts_are_used() {
        let l = Libs::new("mcp-pdf-cid");
        // Codes 65 to 67 are 2000 wide, as a range; the default is 500.
        let map = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfrange <0041> <0043> <0041> endbfrange endcmap end end";
        let more = [
            stream("/Type/XObject/Subtype/Form/BBox[0 0 612 792]/Resources<</Font<</C 7 0 R>>>>", "BT /C 10 Tf 100 700 Td <004100420043> Tj ET"),
            "<</Type/Font/Subtype/Type0/BaseFont/X/Encoding/Identity-H/DescendantFonts[8 0 R]/ToUnicode 10 0 R>>".to_string(),
            "<</Type/Font/Subtype/CIDFontType2/BaseFont/X/DW 500/W[65 67 2000]/FontDescriptor 9 0 R>>".to_string(),
            "<</Type/FontDescriptor/FontName/X/Flags 4>>".to_string(),
            stream("", map),
        ];
        l.write("one/c.pdf", &pdf_with(LETTER, "/Fm Do", "/XObject<</Fm 6 0 R>>", &more));
        let r = placed(&l, "one/c.pdf", "ABC").unwrap()[0];
        assert!(close(r.w, 60.0 / 612.0), "{r:?}");
    }

    #[test]
    fn hostile_and_unplaceable_pages_are_refused() {
        let l = Libs::new("mcp-pdf-hostile");
        let itself = stream("/Type/XObject/Subtype/Form/BBox[0 0 9 9]/Resources<</XObject<</F 6 0 R>>>>", "/F Do");
        l.write("one/loop.pdf", &pdf_with(LETTER, "/F Do", "/XObject<</F 6 0 R>>", &[itself]));
        let deep = format!("{}{}", "[".repeat(50_000), "]".repeat(50_000));
        l.write("one/deep.pdf", &pdf_with(&format!("{LETTER}/X {deep}"), "", "", &[]));
        l.write("one/junk.pdf", "not a PDF at all");
        l.write("one/blank.pdf", &pdf("0 0 9 9 re f"));
        l.write("one/type3.pdf", &pdf("BT /F2 20 Tf 100 700 Td (odd units) Tj ET"));
        l.write("one/slant.pdf", &pdf("BT /F1 20 Tf 0.7 0.7 -0.7 0.7 100 100 Tm (slanted) Tj ET"));
        // Wrong operands, unknown fonts and unbalanced states must not stop the good text.
        l.write("one/odd.pdf", &pdf("Q Q (a) Tj BT /No 9 Tf (b) Tj (c) cm /F1 (x) Tf /F1 20 Tf 100 700 Td 5 Tj [(fine) /x] TJ q q ET"));
        for (file, text, why) in [
            ("loop.pdf", "a", "nested too deeply"),
            ("deep.pdf", "a", ""),
            ("junk.pdf", "a", "can't be read as a PDF"),
            ("blank.pdf", "a", "read_pdf_pages"),
            ("type3.pdf", "odd units", "how wide"),
            ("slant.pdf", "slanted", "slanted"),
        ] {
            let said = l.err("add_highlight", json!({ "library": 1, "path": file, "page": 1, "text": text }));
            assert!(said.contains(why), "{file}: {said}");
        }
        l.ok("add_highlight", json!({ "library": 1, "path": "odd.pdf", "page": 1, "text": "fine" }));
    }

    #[test]
    fn matching_ignores_spaces_ligatures_and_line_hyphens() {
        let hay = |text: &str| -> Vec<Letter> {
            let glyphs: Vec<Glyph> = text
                .lines()
                .enumerate()
                .flat_map(|(row, line)| line.chars().enumerate().map(move |(i, c)| Glyph { text: c.into(), at: [i as f64, 20.0 * row as f64], along: [1.0, 0.0], up: [0.0, -10.0], unsure: false }))
                .collect();
            letters(&glyphs)
        };
        let count = |page: &str, text: &str| find(&hay(page), &needle(text)).len();
        assert_eq!(count("e\u{fb03}cient", "efficient"), 1);
        assert_eq!(count("efficient", "e\u{fb03}cient"), 1);
        assert_eq!(count("two  words", "two\nwords"), 1);
        assert_eq!(count("exam-\nple", "example"), 1);
        assert_eq!(count("exam-\nple", "exam-\nple"), 1);
        assert_eq!(count("example", "exam-\nple"), 1);
        assert_eq!(count("well-\nknown", "well-known"), 1);
        assert_eq!(count("well-known", "well-\nknown"), 1);
        assert_eq!(count("well-known", "wellknown"), 0, "a hyphen inside a line counts");
        assert_eq!(count("\u{201c}it\u{2019}s\u{201d} \u{2014}", "\"it's\" -"), 1);
        assert_eq!(count("aaaa", "aa"), 2);
        assert_eq!(quote("  an exam-\n ple of\n\nTeX -\nhere"), "an example of TeX - here");
    }

    #[test]
    fn page_ranges() {
        assert_eq!(page_range("3"), Ok((3, 3)));
        assert_eq!(page_range(" 2 - 4 "), Ok((2, 4)));
        assert!(page_range("1-5").unwrap_err().contains("1-4"));
        for bad in ["", "0", "4-2", "-1", "1-2-3", "all", "99999999999"] {
            assert!(page_range(bad).is_err(), "{bad}");
        }
    }

    fn installed(program: &str) -> bool {
        std::process::Command::new(program).arg("-v").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok()
    }

    #[test]
    fn pages_as_images() {
        let l = Libs::new("mcp-pdf-images");
        // A name that would be an option if it were not passed as an absolute path.
        l.write("one/-r.pdf", &two_lines());
        let ask = |pages: &str, programs: pdfpages::Programs| {
            let ctx = Ctx::new(&l.state, Default::default(), None);
            show_pages(&ctx, json!({ "library": 1, "path": "-r.pdf", "pages": pages }), &programs)
        };
        let nothing = pdfpages::Programs { pdftoppm: "nd-no-such-program", mutool: "nd-no-such-program-2", ..Default::default() };
        assert!(ask("1", nothing).unwrap_err().contains("poppler-utils"));
        assert!(ask("2", Default::default()).unwrap_err().contains("has 1"));
        for (name, programs) in [("pdftoppm", pdfpages::Programs::default()), ("mutool", pdfpages::Programs { pdftoppm: "nd-no-such-program", ..Default::default() })] {
            if !installed(name) {
                continue;
            }
            // A range that goes past the end stops at the last page.
            let reply = ask("1-3", programs).unwrap();
            assert_eq!(reply.parts.len(), 2, "{name}");
            let Part::Image(data, media) = &reply.parts[1] else { panic!("{name}") };
            let png = STANDARD.decode(data).unwrap();
            assert!(media == "image/png" && png.starts_with(b"\x89PNG"), "{name}");
            let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
            assert_eq!(side(16).max(side(20)), 1600, "{name}");
        }
        assert!(fs::read_dir(l.state.cache_dir.join("mcp-pdf")).map_or(true, |mut d| d.next().is_none()), "temporary files are removed");
        l.write("one/junk.pdf", "not a PDF");
        if installed("pdftoppm") {
            assert!(l.err("read_pdf_pages", json!({ "library": 1, "path": "junk.pdf", "pages": "1" })).contains("can't be shown"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_renderer_that_hangs_is_stopped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::fsutil::tests::temp_dir("mcp-pdf-slow");
        let slow = dir.join("slow");
        fs::write(&slow, "#!/bin/sh\nexec sleep 20\n").unwrap();
        fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).unwrap();
        let programs = pdfpages::Programs { pdftoppm: Box::leak(slow.to_str().unwrap().to_string().into_boxed_str()), timeout: Duration::from_millis(200), ..Default::default() };
        let start = std::time::Instant::now();
        assert!(pdfpages::render(&programs, &dir.join("a.pdf"), &[1], &dir).err().unwrap().contains("too long"));
        assert!(start.elapsed() < Duration::from_secs(10));
        let _ = fs::remove_dir_all(dir);
    }
}
