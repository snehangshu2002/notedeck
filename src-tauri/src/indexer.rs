//! Text extraction, structural metadata, YAML frontmatter, links, tags, and background indexing.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use walkdir::WalkDir;
use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::{Yaml, YamlLoader};

use crate::db::{self, FileMeta, LinkRow, PropRow};
use crate::library::{is_skipped, kind_of, stamp};
use crate::keep;
use crate::mem;
use crate::meta_sync;
use crate::pdftext;
use crate::state::{to_rel, Db};
use crate::tasks;

const MAX_TEXT: usize = 2_000_000; // chars stored per file
// Files are parsed in memory, so the index only looks at this much of them.
/// Text formats: the rest of a longer file is not indexed.
const MAX_TEXT_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Workbooks above this are indexed by name only.
const MAX_SHEET_BYTES: u64 = 20 * 1024 * 1024;
/// PDFs above this are indexed by name only (pdf-extract needs 5 to 10 times the file size).
const MAX_PDF_BYTES: u64 = 25 * 1024 * 1024;

/// Unpacked size read of each XML part of an Office file, and of all parts together. A small zip
/// can hold gigabytes.
const MAX_XML_BYTES: u64 = 64 * 1024 * 1024;

type Job = Box<dyn FnOnce() + Send>;

/// Run an indexing job on the one background indexing thread. Libraries are indexed one after
/// another, so their peak memory doesn't add up.
pub fn run_in_background(job: impl FnOnce() + Send + 'static) {
    static QUEUE: OnceLock<Sender<Job>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        std::thread::spawn(move || {
            lower_priority();
            for job in rx {
                // A panic must not stop the indexing of the other libraries.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                mem::trim_heap();
            }
        });
        tx
    });
    let _ = queue.send(Box::new(job));
}

/// The indexing thread (and the helpers it starts) takes the processor after everything else.
fn lower_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: a plain system call; on Linux it changes only the calling thread.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

/// How long after the window is up the first full index begins.
const AFTER_UI: Duration = Duration::from_secs(3);
/// It begins at the latest this long after the start, also when no window ever says it is up.
const AT_LATEST: Duration = Duration::from_secs(20);

/// Holds the first full index back until the app is up.
pub struct Gate {
    opens: Mutex<Instant>,
    changed: Condvar,
}

impl Gate {
    pub fn closed_for(limit: Duration) -> Self {
        Gate { opens: Mutex::new(Instant::now() + limit), changed: Condvar::new() }
    }

    /// Open after `delay`, unless it opens earlier anyway.
    pub fn open_in(&self, delay: Duration) {
        let mut at = self.opens.lock().unwrap_or_else(|e| e.into_inner());
        *at = (*at).min(Instant::now() + delay);
        self.changed.notify_all();
    }

    pub fn wait(&self) {
        let mut at = self.opens.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let left = at.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            at = self.changed.wait_timeout(at, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

fn start_gate() -> &'static Gate {
    static GATE: OnceLock<Gate> = OnceLock::new();
    GATE.get_or_init(|| Gate::closed_for(AT_LATEST))
}

/// Jobs queued from here on wait until the app is up. Called once, at start.
pub fn hold_until_ui_is_up() {
    run_in_background(|| start_gate().wait());
}

/// The window has shown what it opens with.
pub fn ui_is_up() {
    start_gate().open_in(AFTER_UI);
}

/// The user asked for something that is to be indexed: no more waiting.
pub fn index_now() {
    start_gate().open_in(Duration::ZERO);
}

/// When the user last asked for something, in milliseconds since the first such moment.
static LAST_ACTION: AtomicU64 = AtomicU64::new(0);
/// A full index pauses until the user has been quiet this long ...
const QUIET_MS: u64 = 150;
/// ... but not longer than this at a time, so constant typing cannot stop it.
const GIVE_WAY_MS: u64 = 1_000;

fn millis() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// A command the user is waiting for is running: full indexes step aside.
pub fn user_is_waiting() {
    LAST_ACTION.store(millis(), Ordering::Relaxed);
}

fn give_way() {
    let began = millis();
    loop {
        let (now, last) = (millis(), LAST_ACTION.load(Ordering::Relaxed));
        if last == 0 || now.saturating_sub(last) >= QUIET_MS || now - began >= GIVE_WAY_MS {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Full scan: index new/changed files, drop deleted ones, and resolve link targets. Tags and
/// notes follow files that were renamed outside, or put back from the trash, since the last scan.
///
/// Returns the files that vanished and appeared since the last index, for the version history.
pub fn index_root(root: &Path, db: &Db, adjacent: bool) -> (Vec<keep::Stamped>, Vec<keep::Stamped>) {
    let known: HashSet<String> = {
        let conn = db.lock().unwrap_or_else(|e| e.into_inner());
        db::all_indexed_paths(&conn).unwrap_or_default().into_iter().collect()
    };
    let mut seen = HashSet::new();
    let mut fresh = Vec::new();
    let walker = WalkDir::new(root).follow_links(false).into_iter().filter_entry(|e| {
        e.depth() == 0 || !is_skipped(e.path(), &e.file_name().to_string_lossy())
    });
    for entry in walker.filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        if meta_sync::is_adjacent_sidecar(entry.path()) {
            continue;
        }
        let Some(rel) = to_rel(root, entry.path()) else { continue };
        if !known.contains(&rel) {
            if let Some((mtime, size)) = stamp(entry.path()) {
                fresh.push((rel.clone(), mtime, size));
            }
        }
        seen.insert(rel);
        give_way();
        index_file_inner(root, db, entry.path(), false);
    }
    // The lock is taken for one step at a time, so that a click in between is not held up.
    let lock = || db.lock().unwrap_or_else(|e| e.into_inner());
    let mut gone = Vec::new();
    for path in known.difference(&seen) {
        let conn = lock();
        gone.extend(db::file_stamp(&conn, path).map(|(m, s)| (path.clone(), m, s)));
        let _ = db::remove_index(&conn, path);
    }
    {
        let mut conn = lock();
        let _ = keep::follow_moves(&mut conn, root, adjacent, &gone, &fresh);
        let _ = keep::restore_returned(&mut conn, root, adjacent, |p| keep::local_stamp(root, p));
    }
    give_way();
    resolve_all_links(&mut lock());
    (gone, fresh)
}

/// Index one file if it changed since it was last indexed (and re-resolve links).
pub fn index_file(root: &Path, db: &Db, abs: &Path) {
    if meta_sync::is_adjacent_sidecar(abs) {
        return;
    }
    if index_file_inner(root, db, abs, true) {
        resolve_all_links(&mut db.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

/// `index_file` for one of the files an event told of. True: resolve the links at the end.
pub fn index_changed(root: &Path, db: &Db, abs: &Path) -> bool {
    !meta_sync::is_adjacent_sidecar(abs) && index_file_inner(root, db, abs, true)
}

/// `index_file` for one of many files: the caller resolves the links once, at the end.
pub fn index_file_unresolved(root: &Path, db: &Db, abs: &Path) {
    if !meta_sync::is_adjacent_sidecar(abs) {
        index_file_inner(root, db, abs, false);
    }
}

/// The Markdown note's tasks, when they were never looked for or the file may have changed.
fn index_tasks(db: &Db, abs: &Path, rel: &str) {
    if kind_of(abs) == "markdown" {
        tasks::index_note(db, rel, abs);
    }
}

/// `event`: this very file was reported as changed. True when the index of its content is new.
fn index_file_inner(root: &Path, db: &Db, abs: &Path, event: bool) -> bool {
    let Some(rel) = to_rel(root, abs) else { return false };
    let Some((mtime, size)) = stamp(abs) else { return false };
    {
        let conn = db.lock().unwrap_or_else(|e| e.into_inner());
        if db::file_stamp(&conn, &rel) == Some((mtime, size)) && db::has_file_meta(&conn, &rel) {
            // An event for this very file, or a library indexed before tasks were: look at the
            // tasks all the same (a quick rewrite can keep the size and the time).
            let tasks_due = event || !tasks::scanned(&conn, &rel);
            drop(conn);
            if tasks_due {
                index_tasks(db, abs, &rel);
            }
            return false;
        }
    }
    // Extract outside the lock: it can be slow for big PDFs.
    let kind = kind_of(abs);
    // The parsers of other people's formats can panic. That file is then indexed by name only;
    // the thread, which may be the one watching the library, must go on.
    let content = std::panic::catch_unwind(|| read_content(&rel, abs, kind)).unwrap_or_else(|_| Content::named(&rel, abs));
    let Content { props, links, inline_tags, body, file_meta } = content;
    let name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();

    // Before the stamp is stored: a note with a current stamp has its tasks looked for.
    index_tasks(db, abs, &rel);
    let conn = db.lock().unwrap_or_else(|e| e.into_inner());
    let _ = db::upsert_file(&conn, &rel, mtime, size, &name, &body);
    let _ = db::upsert_file_meta(&conn, &file_meta);
    if kind == "markdown" {
        let _ = db::replace_note_props(&conn, &rel, &props);
        let _ = db::replace_links(&conn, &rel, &links);
        let _ = db::set_inline_tags(&conn, &rel, &inline_tags);
    } else if kind == "latex" {
        let _ = db::replace_links(&conn, &rel, &links);
    }
    true
}

/// What the index stores about a file besides its name and stamp.
struct Content {
    props: Vec<PropRow>,
    links: Vec<LinkRow>,
    inline_tags: Vec<String>,
    body: String,
    file_meta: FileMeta,
}

impl Content {
    /// For a file whose contents can't be read.
    fn named(rel: &str, abs: &Path) -> Self {
        let ext = abs.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let file_meta = FileMeta { path: rel.to_string(), ext, page_count: None, sheet_names: None, slide_count: None };
        Content { props: Vec::new(), links: Vec::new(), inline_tags: Vec::new(), body: String::new(), file_meta }
    }
}

fn read_content(rel: &str, abs: &Path, kind: &str) -> Content {
    let is_text = matches!(kind, "markdown" | "text" | "latex");
    #[cfg(test)]
    assert!(!rel.ends_with("panics-in-tests.txt"));
    let mut raw_text = if is_text { read_string(abs) } else { String::new() };
    let (props, links, inline_tags) = match kind {
        "markdown" => {
            let (props, fm_tags, md_body) = parse_frontmatter(&raw_text);
            let (links, mut tags) = extract_markdown_links_and_tags(rel, md_body);
            for t in fm_tags {
                if !tags.contains(&t) {
                    tags.push(t);
                }
            }
            // Search and its snippets see the words, not the underline and colour tags.
            if let std::borrow::Cow::Owned(plain) = notedeck_types::page::strip_format_tags(&raw_text) {
                raw_text = plain;
            }
            if let std::borrow::Cow::Owned(plain) = notedeck_types::page::strip_block_ids(&raw_text) {
                raw_text = plain;
            }
            (props, links, tags)
        }
        "latex" => (Vec::new(), extract_latex_links(rel, &raw_text), Vec::new()),
        _ => (Vec::new(), Vec::new(), Vec::new()),
    };
    let (body, file_meta) = if kind == "pdf" {
        // One read for both.
        let (text, page_count) = read_pdf(abs);
        (truncate(text), FileMeta { path: rel.to_string(), ext: "pdf".into(), page_count, sheet_names: None, slide_count: None })
    } else {
        (if is_text { truncate(raw_text) } else { extract_text(abs) }, extract_file_meta(rel, abs))
    };
    Content { props, links, inline_tags, body, file_meta }
}

fn is_docx_text_part(name: &str) -> bool {
    name == "word/document.xml"
        || name == "word/footnotes.xml"
        || (name.starts_with("word/header") && name.ends_with(".xml"))
        || (name.starts_with("word/footer") && name.ends_with(".xml"))
}

fn is_pptx_text_part(name: &str) -> bool {
    (name.starts_with("ppt/slides/slide") && name.ends_with(".xml"))
        || (name.starts_with("ppt/notesSlides/notesSlide") && name.ends_with(".xml"))
}

/// First line (text formats) or page (PDF) containing every term, else any term.
/// `terms` must be lowercase.
pub fn locate_terms(path: &Path, terms: &[String]) -> (Option<u32>, Option<u32>) {
    if terms.is_empty() {
        return (None, None);
    }
    fn first<'a>(parts: impl Iterator<Item = &'a str>, terms: &[String]) -> Option<u32> {
        let mut any = None;
        for (i, part) in parts.enumerate() {
            let low = part.to_lowercase();
            if terms.iter().all(|t| low.contains(t.as_str())) {
                return Some(i as u32 + 1);
            }
            if any.is_none() && terms.iter().any(|t| low.contains(t.as_str())) {
                any = Some(i as u32 + 1);
            }
        }
        any
    }
    match kind_of(path) {
        "markdown" => {
            let text = read_string(path);
            let plain = notedeck_types::page::strip_format_tags(&text);
            (None, first(notedeck_types::page::strip_block_ids(&plain).lines(), terms))
        }
        "text" | "latex" => (None, first(read_string(path).lines(), terms)),
        "pdf" => {
            let pages = crate::ocr::with_recognized(path, pdftext::read(path).pages);
            (first(pages.iter().map(String::as_str), terms), None)
        }
        _ => (None, None),
    }
}

pub fn extract_text(path: &Path) -> String {
    let text = match kind_of(path) {
        "markdown" | "text" | "latex" => read_string(path),
        "html" => strip_html(&read_string(path)),
        "pdf" => read_pdf(path).0,
        "notebook" => crate::notebook::extract_text(path),
        "canvas" => extract_canvas_text(&read_string(path)),
        "docx" => zip_xml_text(path, is_docx_text_part),
        "pptx" => zip_xml_text(path, is_pptx_text_part),
        "office" => {
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if ext == "odt" || ext == "odp" {
                zip_xml_text(path, |n| n == "content.xml")
            } else {
                String::new()
            }
        }
        "sheet" => sheet_text(path),
        _ => String::new(),
    };
    truncate(text)
}

/// Extract searchable text from a `.canvas` JSON document (text and sticky note items).
pub fn extract_canvas_text(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return String::new();
    };
    let Some(items) = val.get("items").and_then(|v| v.as_array()) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for item in items {
        let ty = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if matches!(ty, "text" | "sticky") {
            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed);
                }
            }
        }
    }
    collapse_ws(&parts.join(" "))
}

fn truncate(mut s: String) -> String {
    if s.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    s
}

/// The first `MAX_TEXT_FILE_BYTES` of a file as text.
fn read_string(path: &Path) -> String {
    let mut bytes = Vec::new();
    let read = fs::File::open(path).and_then(|f| f.take(MAX_TEXT_FILE_BYTES).read_to_end(&mut bytes));
    if read.is_err() {
        return String::new();
    }
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn larger_than(path: &Path, max: u64) -> bool {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0) > max
}

/// Very small HTML-to-text: drops tags, <script>/<style> content and decodes common entities.
pub fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    // With the last place each one ends: after it, looking for the end is pointless (and slow).
    let skipped = ["script", "style", "head"].map(|tag| (tag, lower.rfind(&format!("</{tag}"))));
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            for (skip, last_end) in skipped {
                let after = lower.as_bytes().get(i + 1 + skip.len()).copied().unwrap_or(b'>');
                if lower[i + 1..].starts_with(skip) && !after.is_ascii_alphanumeric() {
                    let end_tag = format!("</{skip}");
                    if let Some(end) = last_end.filter(|last| i <= *last).and_then(|_| lower[i..].find(&end_tag)) {
                        i += end;
                    }
                    break;
                }
            }
            match html[i..].find('>') {
                Some(end) => {
                    i += end + 1;
                    out.push(' ');
                }
                None => break,
            }
        } else {
            let next = html[i..].find('<').map(|n| i + n).unwrap_or(bytes.len());
            out.push_str(&html[i..next]);
            i = next;
        }
    }
    // Keep the <title> text too.
    let title = lower
        .find("<title")
        .and_then(|s| lower[s..].find('>').map(|e| s + e + 1))
        .and_then(|s| lower[s..].find("</title").map(|e| html[s..s + e].to_string()))
        .unwrap_or_default();
    collapse_ws(&decode_entities(&format!("{title} {out}")))
}

pub(crate) fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for c in s.chars() {
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    out.trim_end().to_string()
}

/// Text and page count of a PDF.
fn read_pdf(path: &Path) -> (String, Option<i64>) {
    // Scans are often large: what was recognized in them counts all the same.
    let pdf = if larger_than(path, MAX_PDF_BYTES) { Default::default() } else { pdftext::read(path) };
    let pages = crate::ocr::with_recognized(path, pdf.pages);
    (collapse_ws(&pages.join("\n")), pdf.page_count)
}

/// Concatenate the text of XML parts inside an Office (zip) document.
fn zip_xml_text(path: &Path, want: impl Fn(&str) -> bool) -> String {
    let Ok(file) = fs::File::open(path) else { return String::new() };
    zip_xml_text_from_reader(file, want)
}

fn zip_xml_text_from_reader<R: Read + std::io::Seek>(reader: R, want: impl Fn(&str) -> bool) -> String {
    let Ok(mut zip) = zip::ZipArchive::new(reader) else { return String::new() };
    let mut names: Vec<String> = zip.file_names().flatten().filter(|n| want(n)).map(String::from).collect();
    // body / slides first, then headers, footers, footnotes / notes; slide2 before slide10
    names.sort_by_key(|n| {
        let group = if n == "word/document.xml" || n.starts_with("ppt/slides/") {
            0u8
        } else if n.starts_with("word/header") {
            1u8
        } else if n.starts_with("word/footer") {
            2u8
        } else {
            3u8
        };
        let digits: String = n.chars().filter(|c| c.is_ascii_digit()).collect();
        (group, digits.parse::<u64>().unwrap_or(0), n.clone())
    });
    let mut out = String::new();
    let mut left = MAX_XML_BYTES;
    for name in names {
        let Ok(f) = zip.by_name(&name) else { continue };
        let mut xml = Vec::new();
        let read = f.take(left).read_to_end(&mut xml).is_ok();
        left -= xml.len() as u64;
        if read {
            out.push_str(&xml_text(&String::from_utf8_lossy(&xml)));
            out.push(' ');
        }
        if out.len() > MAX_TEXT || left == 0 {
            break;
        }
    }
    collapse_ws(&out)
}

/// Text content of an XML document; paragraph ends become spaces.
fn xml_text(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len() / 4);
    let mut in_tag = false;
    let mut tag = String::new();
    for c in xml.chars() {
        match (in_tag, c) {
            (false, '<') => {
                in_tag = true;
                tag.clear();
            }
            (false, _) => out.push(c),
            (true, '>') => {
                in_tag = false;
                // paragraph / line / tab / cell boundaries
                let t = tag.trim_start_matches('/');
                if t.starts_with("w:p")
                    || t.starts_with("a:p")
                    || t.starts_with("text:p")
                    || t.starts_with("text:h")
                    || t.starts_with("w:tab")
                    || t.starts_with("w:br")
                    || t.starts_with("a:br")
                {
                    out.push(' ');
                }
            }
            (true, _) => {
                if tag.len() < 16 {
                    tag.push(c)
                }
            }
        }
    }
    decode_entities(&out)
}

/// Text of a Word, PowerPoint, OpenDocument or PDF file for reading: a line per paragraph and
/// table row, tabs between cells, and a heading for each slide or page. (`extract_text` puts
/// everything on one line, for the search index.)
pub fn readable_text(path: &Path) -> String {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let want: fn(&str) -> bool = match ext.as_str() {
        "docx" => is_docx_text_part,
        "pptx" => is_pptx_text_part,
        "odt" | "odp" => |n| n == "content.xml",
        "pdf" if !larger_than(path, MAX_PDF_BYTES) => {
            let pages = crate::ocr::with_recognized(path, pdftext::read(path).pages);
            let mut out = String::new();
            for (i, page) in pages.iter().enumerate().filter(|(_, p)| !p.trim().is_empty()) {
                out.push_str(&format!("--- page {} ---\n", i + 1));
                page.lines().map(str::trim_end).filter(|l| !l.is_empty()).for_each(|l| out.extend([l, "\n"]));
            }
            return out;
        }
        _ => return extract_text(path),
    };
    let Some(mut zip) = fs::File::open(path).ok().and_then(|f| zip::ZipArchive::new(f).ok()) else { return String::new() };
    let mut names: Vec<String> = zip.file_names().flatten().filter(|n| want(n)).map(String::from).collect();
    let number = |n: &str| n.chars().filter(char::is_ascii_digit).collect::<String>().parse::<u64>().unwrap_or(0);
    names.sort_by_key(|n| (!(n == "word/document.xml" || n.starts_with("ppt/slides/")), n.trim_end_matches(".xml").trim_end_matches(|c: char| c.is_ascii_digit()).to_string(), number(n)));
    let mut out = String::new();
    let mut left = MAX_XML_BYTES;
    for name in names {
        let Ok(f) = zip.by_name(&name) else { continue };
        let mut xml = Vec::new();
        if f.take(left).read_to_end(&mut xml).is_err() {
            continue;
        }
        left -= xml.len() as u64;
        let text = xml_lines(&String::from_utf8_lossy(&xml), ext.starts_with("od"));
        if !text.is_empty() {
            let part = name.rsplit('/').next().unwrap_or(&name).trim_end_matches(".xml");
            match part.strip_prefix("slide") {
                Some(n) => out.push_str(&format!("--- slide {n} ---\n")),
                None if name.starts_with("ppt/") => out.push_str(&format!("--- notes of slide {} ---\n", number(part))),
                None if name != "word/document.xml" && name != "content.xml" => out.push_str(&format!("--- {} ---\n", part.trim_end_matches(|c: char| c.is_ascii_digit()))),
                None => {}
            }
            out.push_str(&text);
        }
    }
    out
}

/// The paragraphs of an Office XML part, one per line. OpenDocument has its text in many
/// elements (`all`), the others only in `w:t` and `a:t`.
fn xml_lines(xml: &str, all: bool) -> String {
    let (mut out, mut line) = (String::new(), String::new());
    let mut cells = 0usize;
    let mut in_text = all;
    let mut rest = xml;
    while let Some(at) = rest.find('<') {
        if in_text {
            line.push_str(&decode_entities(&rest[..at]));
        }
        let Some(end) = rest[at..].find('>') else { break };
        let tag = &rest[at + 1..at + end];
        rest = &rest[at + end + 1..];
        let (closing, empty) = (tag.starts_with('/'), tag.ends_with('/'));
        let name = tag.trim_start_matches('/').split([' ', '/', '\t', '\r', '\n']).next().unwrap_or("");
        match name {
            "w:t" | "a:t" => in_text = !closing && !empty,
            "w:tab" | "text:tab" if !closing => line.push('\t'),
            "w:br" | "a:br" | "w:cr" | "text:line-break" if !closing => line.push(' '),
            "text:s" if !closing => line.push(' '),
            "w:tc" | "a:tc" | "table:table-cell" if !empty => {
                if closing {
                    line.truncate(line.trim_end_matches(' ').len());
                    line.push('\t');
                    cells = cells.saturating_sub(1);
                } else {
                    cells += 1;
                }
            }
            "w:p" | "a:p" | "text:p" | "text:h" if (closing || empty) && cells > 0 => line.push(' '),
            "w:p" | "a:p" | "text:p" | "text:h" | "w:tr" | "a:tr" | "table:table-row" if closing => {
                let text = line.trim_end();
                if !text.trim().is_empty() {
                    out.extend([text, "\n"]);
                }
                line.clear();
            }
            _ => {}
        }
    }
    out
}

fn sheet_text(path: &Path) -> String {
    use calamine::Reader;
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ext == "csv" || ext == "tsv" {
        return read_string(path);
    }
    if larger_than(path, MAX_SHEET_BYTES) {
        return String::new();
    }
    let Ok(mut wb) = crate::sheets::open_workbook(path) else { return String::new() };
    let mut out = String::new();
    for name in wb.sheet_names().to_owned() {
        out.push_str(&name);
        out.push(' ');
        crate::sheets::for_each_cell(&mut wb, &name, |_, _, cell| {
            let s = cell.to_string();
            if !s.is_empty() {
                out.push_str(&s);
                out.push(' ');
            }
            out.len() <= MAX_TEXT
        });
        if out.len() > MAX_TEXT {
            break;
        }
    }
    out
}

// ---------------------------------------------------------------- structural file_meta

pub fn extract_file_meta(rel: &str, abs: &Path) -> FileMeta {
    let ext = abs
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let (page_count, sheet_names, slide_count) = match ext.as_str() {
        "pdf" => (read_pdf(abs).1, None, None),
        "xlsx" | "xlsm" | "xls" | "ods" | "csv" | "tsv" => (None, sheet_names_json(abs, &ext), None),
        "pptx" => (None, None, pptx_slide_count(abs)),
        _ => (None, None, None),
    };
    FileMeta {
        path: rel.to_string(),
        ext,
        page_count,
        sheet_names,
        slide_count,
    }
}

fn sheet_names_json(path: &Path, ext: &str) -> Option<String> {
    use calamine::Reader;
    if ext == "csv" || ext == "tsv" {
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Sheet1".into());
        return serde_json::to_string(&vec![name]).ok();
    }
    if larger_than(path, MAX_SHEET_BYTES) {
        return None;
    }
    let wb = crate::sheets::open_workbook(path).ok()?;
    let names = wb.sheet_names();
    serde_json::to_string(&names).ok()
}

fn pptx_slide_count(path: &Path) -> Option<i64> {
    let file = fs::File::open(path).ok()?;
    pptx_slide_count_from_reader(file)
}

fn pptx_slide_count_from_reader<R: Read + std::io::Seek>(reader: R) -> Option<i64> {
    let zip = zip::ZipArchive::new(reader).ok()?;
    let count = zip
        .file_names()
        .flatten()
        .filter(|n| {
            n.starts_with("ppt/slides/slide")
                && n.ends_with(".xml")
                && n["ppt/slides/slide".len()..n.len() - ".xml".len()]
                    .chars()
                    .all(|c| c.is_ascii_digit())
                && n.len() > "ppt/slides/slide.xml".len()
        })
        .count();
    Some(count as i64)
}

// ---------------------------------------------------------------- YAML frontmatter

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 10 {
        return false;
    }
    if !(b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[7] == b'-'
        && b[8..10].iter().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return false;
    }
    if b.len() == 10 {
        return true;
    }
    matches!(b[10], b'T' | b't' | b' ')
        && b.len() >= 16
        && b[11..13].iter().all(|c| c.is_ascii_digit())
        && b[13] == b':'
        && b[14..16].iter().all(|c| c.is_ascii_digit())
}

fn yaml_to_json(v: &Yaml) -> serde_json::Value {
    match v {
        Yaml::Real(s) => s
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(serde_json::Value::Number)
            .unwrap_or_else(|| serde_json::Value::String(s.clone())),
        Yaml::Integer(i) => serde_json::Value::Number((*i).into()),
        Yaml::String(s) => serde_json::Value::String(s.clone()),
        Yaml::Boolean(b) => serde_json::Value::Bool(*b),
        Yaml::Array(arr) => serde_json::Value::Array(arr.iter().map(yaml_to_json).collect()),
        Yaml::Hash(map) => {
            let mut obj = serde_json::Map::new();
            for (k, val) in map {
                let key = match k {
                    Yaml::String(s) => s.clone(),
                    Yaml::Integer(i) => i.to_string(),
                    Yaml::Real(s) => s.clone(),
                    Yaml::Boolean(b) => b.to_string(),
                    _ => continue,
                };
                obj.insert(key, yaml_to_json(val));
            }
            serde_json::Value::Object(obj)
        }
        Yaml::Null | Yaml::BadValue | Yaml::Alias(_) => serde_json::Value::Null,
    }
}

fn yaml_prop(key: &str, val: &Yaml) -> PropRow {
    let (value, value_type) = match val {
        Yaml::Boolean(b) => (b.to_string(), "bool"),
        Yaml::Integer(i) => (i.to_string(), "number"),
        Yaml::Real(s) => (s.clone(), "number"),
        Yaml::String(s) => {
            let vt = if is_iso_date(s.trim()) { "date" } else { "string" };
            (s.clone(), vt)
        }
        Yaml::Array(_) => {
            let json = serde_json::to_string(&yaml_to_json(val)).unwrap_or_else(|_| "[]".into());
            (json, "list")
        }
        Yaml::Hash(_) => {
            let json = serde_json::to_string(&yaml_to_json(val)).unwrap_or_else(|_| "{}".into());
            (json, "object")
        }
        Yaml::Null | Yaml::BadValue | Yaml::Alias(_) => (String::new(), "null"),
    };
    PropRow {
        key: key.to_string(),
        value,
        value_type: value_type.to_string(),
    }
}

fn collect_frontmatter_tags(val: &Yaml, out: &mut Vec<String>) {
    match val {
        Yaml::Array(items) => {
            for item in items {
                if let Yaml::String(s) = item {
                    let t = s.trim().trim_start_matches('#').to_lowercase();
                    if !t.is_empty() {
                        out.push(t);
                    }
                }
            }
        }
        Yaml::String(s) => {
            for part in s.split(|c: char| c == ',' || c.is_whitespace()) {
                let t = part.trim().trim_start_matches('#').to_lowercase();
                if !t.is_empty() {
                    out.push(t);
                }
            }
        }
        _ => {}
    }
}

/// Whether YAML is safe to load. The loader copies what an alias stands for, so a few lines can
/// become gigabytes, and it handles nested values recursively, so deep ones overflow the stack.
fn yaml_is_tame(src: &str) -> bool {
    const MAX_EXPANDED: usize = 16 * 1024 * 1024;
    const MAX_DEPTH: usize = 100;
    const NODE: usize = 32;
    let mut parser = Parser::new_from_str(src);
    let mut anchors: HashMap<usize, usize> = HashMap::new();
    // Anchor and size of each open list or map; the first entry is the whole text.
    let mut open = vec![(0, 0usize)];
    loop {
        let Ok((event, _)) = parser.next_token() else { return false };
        let (anchor, size) = match event {
            Event::Scalar(text, _, anchor, _) => (anchor, NODE + text.len()),
            Event::Alias(id) => (0, anchors.get(&id).copied().unwrap_or(NODE)),
            Event::SequenceStart(anchor, _) | Event::MappingStart(anchor, _) => {
                open.push((anchor, NODE));
                if open.len() > MAX_DEPTH {
                    return false;
                }
                continue;
            }
            Event::SequenceEnd | Event::MappingEnd => open.pop().unwrap_or_default(),
            Event::StreamEnd => return true,
            _ => continue,
        };
        if anchor > 0 {
            anchors.insert(anchor, size);
        }
        let Some(parent) = open.last_mut() else { return false };
        parent.1 = parent.1.saturating_add(size);
        if parent.1 > MAX_EXPANDED {
            return false;
        }
    }
}

/// Split leading YAML frontmatter (`--- ... ---`) from a Markdown document.
/// Returns `(props, frontmatter_tags, body_after_frontmatter)`.
pub fn parse_frontmatter(text: &str) -> (Vec<PropRow>, Vec<String>, &str) {
    let Some(found) = notedeck_types::daily::front_matter(text) else { return (Vec::new(), Vec::new(), text) };
    let yaml_src = &text[found.open..found.close];
    let body = text[found.close..].split_once('\n').map_or("", |(_, body)| body);
    if !yaml_is_tame(yaml_src) {
        return (Vec::new(), Vec::new(), body);
    }
    let docs = match YamlLoader::load_from_str(yaml_src) {
        Ok(d) => d,
        Err(_) => return (Vec::new(), Vec::new(), body),
    };
    let Some(Yaml::Hash(map)) = docs.first() else {
        return (Vec::new(), Vec::new(), body);
    };

    let mut props = Vec::new();
    let mut tags = Vec::new();
    for (k, v) in map {
        let Some(key) = k.as_str() else { continue };
        if key.eq_ignore_ascii_case("tags") || key.eq_ignore_ascii_case("tag") {
            collect_frontmatter_tags(v, &mut tags);
        }
        props.push(yaml_prop(key, v));
    }
    (props, tags, body)
}

// ---------------------------------------------------------------- Markdown links & inline tags

fn fence_marker(line: &str) -> Option<(char, usize)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && i < 3 && bytes[i] == b' ' {
        i += 1;
    }
    let ch = *bytes.get(i)? as char;
    if ch != '`' && ch != '~' {
        return None;
    }
    let mut count = 0;
    while i + count < bytes.len() && bytes[i + count] as char == ch {
        count += 1;
    }
    if count >= 3 {
        Some((ch, count))
    } else {
        None
    }
}

fn is_md_heading_start(line: &str) -> bool {
    let s = line.trim_start_matches(' ');
    let hashes = s.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        matches!(s.as_bytes().get(hashes), Some(b' ' | b'\t') | None)
    } else {
        false
    }
}

pub fn is_valid_inline_tag(tag: &str) -> bool {
    if tag.is_empty() {
        return false;
    }
    // Must contain at least one letter (skips pure numeric tags like #123 or #2024).
    if !tag.chars().any(|c| c.is_alphabetic()) {
        return false;
    }
    // Skip CSS-style hex colors: 3, 6, or 8 ASCII hex digits.
    if matches!(tag.len(), 3 | 6 | 8) && tag.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    true
}

fn parse_wikilink_inner(src_path: &str, inner: &str, kind: &str) -> Option<LinkRow> {
    if inner.contains('\n') || inner.contains('\r') {
        return None;
    }
    let before_alias = inner.split('|').next().unwrap_or("").trim();
    let (raw_target, fragment) = match before_alias.split_once('#') {
        Some((t, f)) => {
            let f = f.trim();
            (t.trim(), if f.is_empty() { None } else { Some(f.to_string()) })
        }
        None => (before_alias, None),
    };
    if raw_target.is_empty() && fragment.is_none() {
        return None;
    }
    Some(LinkRow {
        src_path: src_path.to_string(),
        dst_path: None,
        raw_target: raw_target.to_string(),
        fragment,
        kind: kind.to_string(),
    })
}

/// Where the closing marks `]]` and `-->` are last found in a line. Looking for one beyond that
/// would read the rest of the line again for every opening mark: hours, for a long line of `[`.
pub(crate) struct LastMarks {
    link: Option<usize>,
    comment: Option<usize>,
}

impl LastMarks {
    pub(crate) fn of(line: &str) -> Self {
        LastMarks { link: line.rfind("]]"), comment: line.rfind("-->") }
    }

    /// Distance from `from` to the next `]]`.
    pub(crate) fn link_end(&self, line: &str, from: usize) -> Option<usize> {
        self.link.filter(|last| from <= *last).and_then(|_| line[from..].find("]]"))
    }

    /// Distance from `from` to the next `-->`.
    pub(crate) fn comment_end(&self, line: &str, from: usize) -> Option<usize> {
        self.comment.filter(|last| from <= *last).and_then(|_| line[from..].find("-->"))
    }
}

/// Extract `[[wikilinks]]`, `![[embeds]]`, and inline `#tags` from Markdown body text.
/// Skips fenced code blocks, inline code spans, ATX headings, URLs, HTML entities, and hex colors.
pub fn extract_markdown_links_and_tags(src_path: &str, body: &str) -> (Vec<LinkRow>, Vec<String>) {
    scan_markdown(src_path, body, &mut |_| {})
}

/// Where the inline tags of `body` are written: the byte range of each name, without `#`.
pub fn inline_tag_spans(body: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans = Vec::new();
    scan_markdown("", body, &mut |span| spans.push(span));
    spans
}

fn scan_markdown(src_path: &str, body: &str, on_tag: &mut dyn FnMut(std::ops::Range<usize>)) -> (Vec<LinkRow>, Vec<String>) {
    let mut links = Vec::new();
    let mut tags_set = BTreeSet::new();
    let mut in_fence: Option<(char, usize)> = None;

    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some((fc, flen)) = in_fence {
            if let Some((c, len)) = fence_marker(line) {
                if c == fc && len >= flen && line.trim().bytes().all(|b| b as char == fc) {
                    in_fence = None;
                }
            }
            continue;
        }
        if let Some((fc, flen)) = fence_marker(line) {
            let after_fence = line.trim_start_matches(' ').get(flen..).unwrap_or("");
            if fc == '~' || !after_fence.contains('`') {
                in_fence = Some((fc, flen));
                continue;
            }
        }

        let is_heading = is_md_heading_start(line);
        let marks = LastMarks::of(line);
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        let mut i = 0usize;

        while i < chars.len() {
            let (byte_pos, ch) = chars[i];

            // Skip inline code spans (matching backtick run length).
            if ch == '`' {
                let mut tick_len = 0;
                while i + tick_len < chars.len() && chars[i + tick_len].1 == '`' {
                    tick_len += 1;
                }
                let mut j = i + tick_len;
                let mut found_close = None;
                while j < chars.len() {
                    if chars[j].1 == '`' {
                        let mut close_len = 0;
                        while j + close_len < chars.len() && chars[j + close_len].1 == '`' {
                            close_len += 1;
                        }
                        if close_len == tick_len {
                            found_close = Some(j + close_len);
                            break;
                        }
                        j += close_len;
                    } else {
                        j += 1;
                    }
                }
                i = found_close.unwrap_or(i + tick_len);
                continue;
            }

            // Skip inline HTML comments `<!-- ... -->`.
            if ch == '<' && line[byte_pos..].starts_with("<!--") {
                if let Some(end_off) = marks.comment_end(line, byte_pos + 4) {
                    let target_byte = byte_pos + 4 + end_off + 3;
                    while i < chars.len() && chars[i].0 < target_byte {
                        i += 1;
                    }
                    continue;
                }
            }

            // Embed: ![[...]]
            if ch == '!'
                && i + 2 < chars.len()
                && chars[i + 1].1 == '['
                && chars[i + 2].1 == '['
            {
                let inner_start = chars[i + 2].0 + 1;
                if let Some(close_off) = marks.link_end(line, inner_start) {
                    let inner = &line[inner_start..inner_start + close_off];
                    if let Some(link) = parse_wikilink_inner(src_path, inner, "embed") {
                        links.push(link);
                    }
                    let target_byte = inner_start + close_off + 2;
                    while i < chars.len() && chars[i].0 < target_byte {
                        i += 1;
                    }
                    continue;
                }
            }

            // Wikilink: [[...]]
            if ch == '[' && i + 1 < chars.len() && chars[i + 1].1 == '[' {
                let inner_start = chars[i + 1].0 + 1;
                if let Some(close_off) = marks.link_end(line, inner_start) {
                    let inner = &line[inner_start..inner_start + close_off];
                    if let Some(link) = parse_wikilink_inner(src_path, inner, "wikilink") {
                        links.push(link);
                    }
                    let target_byte = inner_start + close_off + 2;
                    while i < chars.len() && chars[i].0 < target_byte {
                        i += 1;
                    }
                    continue;
                }
            }

            // Inline #tag (skip ATX heading lines and Markdown anchor link targets `](#frag)`).
            if ch == '#' && !is_heading {
                let is_md_anchor = i >= 2 && chars[i - 1].1 == '(' && chars[i - 2].1 == ']';
                let prev_ok = i == 0
                    || matches!(chars[i - 1].1, c if c.is_whitespace() || matches!(c, '(' | '[' | ',' | ';' | ':'));
                if prev_ok && !is_md_anchor {
                    let mut j = i + 1;
                    while j < chars.len() {
                        let c = chars[j].1;
                        if c.is_alphanumeric() || matches!(c, '_' | '-' | '/') {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    if j > i + 1 {
                        let end_byte = if j < chars.len() { chars[j].0 } else { line.len() };
                        let raw_tag = line[byte_pos + 1..end_byte].trim_end_matches('/');
                        if is_valid_inline_tag(raw_tag) {
                            tags_set.insert(raw_tag.to_lowercase());
                            // Lines are slices of `body`.
                            let start = line.as_ptr() as usize - body.as_ptr() as usize + byte_pos + 1;
                            on_tag(start..start + raw_tag.len());
                        }
                        i = j;
                        continue;
                    }
                }
            }

            i += 1;
        }
    }

    (links, tags_set.into_iter().collect())
}

// ---------------------------------------------------------------- LaTeX links & cites

/// Strip unescaped `% ...` comments and verbatim environments from a LaTeX document.
fn strip_tex_comments_and_verbatim(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    let mut verbatim_env: Option<&'static str> = None;
    for line in tex.lines() {
        let mut active = line;
        if let Some(env) = verbatim_env {
            let end_marker = format!("\\end{{{env}}}");
            if let Some(idx) = line.find(&end_marker) {
                verbatim_env = None;
                active = &line[idx + end_marker.len()..];
            } else {
                out.push('\n');
                continue;
            }
        }
        // Cut at first unescaped `%`.
        let bytes = active.as_bytes();
        let mut cut = bytes.len();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let mut bs = 0;
                let mut k = i;
                while k > 0 && bytes[k - 1] == b'\\' {
                    bs += 1;
                    k -= 1;
                }
                if bs % 2 == 0 {
                    cut = i;
                    break;
                }
            }
            i += 1;
        }
        let clean_line = &active[..cut];
        let mut entered_verbatim = false;
        for env in ["verbatim", "lstlisting", "minted"] {
            let begin_marker = format!("\\begin{{{env}}}");
            if let Some(idx) = clean_line.find(&begin_marker) {
                out.push_str(&clean_line[..idx]);
                let after = &clean_line[idx + begin_marker.len()..];
                let end_marker = format!("\\end{{{env}}}");
                if let Some(end_idx) = after.find(&end_marker) {
                    out.push_str(&after[end_idx + end_marker.len()..]);
                } else {
                    verbatim_env = Some(env);
                }
                out.push('\n');
                entered_verbatim = true;
                break;
            }
        }
        if !entered_verbatim {
            out.push_str(clean_line);
            out.push('\n');
        }
    }
    out
}

fn skip_tex_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Longest argument of a command looked at, so that unclosed ones aren't read to the end of the
/// file each time.
const MAX_TEX_ARG: usize = 8 * 1024;

fn skip_tex_bracket_arg(bytes: &[u8], mut i: usize) -> usize {
    i = skip_tex_ws(bytes, i);
    if i >= bytes.len() || bytes[i] != b'[' {
        return i;
    }
    let mut depth = 0usize;
    let end = bytes.len().min(i + MAX_TEX_ARG);
    while i < end {
        match bytes[i] {
            b'\\' => i += 2,
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

fn read_tex_brace_arg(s: &str, mut i: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    i = skip_tex_ws(bytes, i);
    if i >= bytes.len() || bytes[i] != b'{' {
        return None;
    }
    let start = i + 1;
    let mut depth = 1usize;
    i = start;
    let end = bytes.len().min(start + MAX_TEX_ARG);
    while i < end {
        match bytes[i] {
            b'\\' => i += 2,
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((s[start..i].to_string(), i + 1));
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Extract LaTeX `\input`, `\include`, `\includegraphics` (`tex_input`) and `\cite*` (`tex_cite`) links.
pub fn extract_latex_links(src_path: &str, tex: &str) -> Vec<LinkRow> {
    let clean = strip_tex_comments_and_verbatim(tex);
    let bytes = clean.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let cmd_start = i + 1;
        let mut cmd_end = cmd_start;
        while cmd_end < bytes.len() && bytes[cmd_end].is_ascii_alphabetic() {
            cmd_end += 1;
        }
        if cmd_end == cmd_start {
            i += 2;
            continue;
        }
        let cmd = &clean[cmd_start..cmd_end];
        let mut after_cmd = cmd_end;
        // Skip `\verb<delim>...<delim>`.
        if cmd == "verb" {
            if after_cmd < bytes.len() && bytes[after_cmd] == b'*' {
                after_cmd += 1;
            }
            if after_cmd < bytes.len() {
                let delim = bytes[after_cmd];
                after_cmd += 1;
                while after_cmd < bytes.len() && bytes[after_cmd] != delim {
                    after_cmd += 1;
                }
                i = (after_cmd + 1).min(bytes.len());
                continue;
            }
        }
        if after_cmd < bytes.len() && bytes[after_cmd] == b'*' {
            after_cmd += 1;
        }

        let kind = match cmd {
            "input" | "include" | "includegraphics" => Some("tex_input"),
            "cite" | "citet" | "citep" | "citeauthor" | "citeyear" | "autocite" | "textcite"
            | "parencite" | "nocite" => Some("tex_cite"),
            _ => None,
        };

        if let Some(kind) = kind {
            let mut pos = skip_tex_bracket_arg(bytes, after_cmd);
            pos = skip_tex_bracket_arg(bytes, pos);
            if let Some((arg, next_pos)) = read_tex_brace_arg(&clean, pos) {
                if kind == "tex_cite" {
                    for key in arg.split(',') {
                        let k = key.trim();
                        if !k.is_empty() {
                            out.push(LinkRow {
                                src_path: src_path.to_string(),
                                dst_path: None,
                                raw_target: k.to_string(),
                                fragment: None,
                                kind: "tex_cite".to_string(),
                            });
                        }
                    }
                } else {
                    let target = arg.trim();
                    if !target.is_empty() {
                        out.push(LinkRow {
                            src_path: src_path.to_string(),
                            dst_path: None,
                            raw_target: target.to_string(),
                            fragment: None,
                            kind: "tex_input".to_string(),
                        });
                    }
                }
                i = next_pos;
                continue;
            }
        }
        i = cmd_end;
    }

    out
}

// ---------------------------------------------------------------- Link target resolution

fn normalize_rel(base_dir: &str, rel: &str) -> String {
    let mut parts: Vec<&str> = if base_dir.is_empty() || rel.starts_with('/') {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    let normalized = rel.replace('\\', "/");
    for seg in normalized.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn file_name_lower(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_lowercase()
}

fn stem_lower(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name).to_lowercase()
}

/// Resolve a single `raw_target` for `kind` from `src_path` against `indexed_paths`.
pub fn resolve_link_target(
    src_path: &str,
    raw_target: &str,
    kind: &str,
    exact_lower: &HashMap<String, String>,
    by_name: &HashMap<String, Vec<String>>,
    by_stem: &HashMap<String, Vec<String>>,
) -> Option<String> {
    if kind == "tex_cite" {
        return None;
    }
    if raw_target.is_empty() {
        return (kind == "wikilink" || kind == "embed").then(|| src_path.to_string());
    }

    let base_dir = dir_of(src_path);
    let rel_norm = normalize_rel(base_dir, raw_target);
    let root_norm = normalize_rel("", raw_target);

    let exts: &[&str] = if kind == "tex_input" {
        &["", ".tex", ".pdf", ".png", ".jpg", ".jpeg", ".svg", ".eps"]
    } else {
        &["", ".md", ".markdown", ".tex"]
    };

    // 1. Relative to source directory.
    if !rel_norm.is_empty() {
        for ext in exts {
            let cand = format!("{rel_norm}{ext}").to_lowercase();
            if let Some(hit) = exact_lower.get(&cand) {
                return Some(hit.clone());
            }
        }
    }
    // 2. Root-relative match.
    if !root_norm.is_empty() && root_norm != rel_norm {
        for ext in exts {
            let cand = format!("{root_norm}{ext}").to_lowercase();
            if let Some(hit) = exact_lower.get(&cand) {
                return Some(hit.clone());
            }
        }
    }
    // 3. Basename / stem fallback for wikilinks and embeds.
    if kind == "wikilink" || kind == "embed" {
        let lower_name = file_name_lower(&root_norm);
        let pick_best = |cands: &[String]| -> Option<String> {
            cands
                .iter()
                .min_by_key(|p| {
                    let same_dir = dir_of(p) == base_dir;
                    (!same_dir, p.len(), p.as_str())
                })
                .cloned()
        };
        if let Some(cands) = by_name.get(&lower_name) {
            return pick_best(cands);
        }
        if !lower_name.contains('.') {
            if let Some(cands) = by_stem.get(&lower_name) {
                return pick_best(cands);
            }
        }
    }
    None
}

/// Resolve `dst_path` for all resolvable links in the DB against the current `files` table.
pub fn resolve_all_links(conn: &mut rusqlite::Connection) {
    let Ok(paths) = db::all_indexed_paths(conn) else {
        return;
    };
    let mut exact_lower: HashMap<String, String> = HashMap::with_capacity(paths.len());
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    let mut by_stem: HashMap<String, Vec<String>> = HashMap::new();
    for p in paths {
        let lower = p.to_lowercase();
        by_name.entry(file_name_lower(&p)).or_default().push(p.clone());
        by_stem.entry(stem_lower(&p)).or_default().push(p.clone());
        exact_lower.insert(lower, p);
    }

    let Ok(rows) = db::all_resolvable_links(conn) else {
        return;
    };
    let mut updates = Vec::new();
    for (rowid, src, raw_target, kind, cur_dst) in rows {
        let resolved = resolve_link_target(&src, &raw_target, &kind, &exact_lower, &by_name, &by_stem);
        if resolved != cur_dst {
            updates.push((rowid, resolved));
        }
    }
    let _ = db::update_link_destinations(conn, &updates);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_indexes_text_and_sticky_notes() {
        let json = r##"{
            "version": 1,
            "background": "grid",
            "items": [
                { "id": "1", "type": "rect", "x": 0, "y": 0, "w": 100, "h": 50, "color": "#111", "fill": "transparent", "strokeWidth": 2 },
                { "id": "2", "type": "sticky", "x": 10, "y": 20, "w": 160, "h": 120, "color": "#111", "fill": "#fef08a", "strokeWidth": 1, "text": "Sprint\nretrospective ideas" },
                { "id": "3", "type": "text", "x": 200, "y": 40, "w": 120, "h": 30, "color": "#111", "fill": "transparent", "strokeWidth": 1, "text": "Architecture Diagram" },
                { "id": "4", "type": "stroke", "x": 0, "y": 0, "w": 10, "h": 10, "color": "#111", "fill": "transparent", "strokeWidth": 2, "points": [[0,0],[10,10]], "text": "ignored on stroke" },
                { "id": "5", "type": "text", "x": 0, "y": 0, "w": 10, "h": 10, "text": "   " }
            ]
        }"##;
        assert_eq!(extract_canvas_text(json), "Sprint retrospective ideas Architecture Diagram");
        assert_eq!(extract_canvas_text(""), "");
        assert_eq!(extract_canvas_text("   \n "), "");
        assert_eq!(extract_canvas_text("{invalid json"), "");
        assert_eq!(extract_canvas_text(r#"{"version":1}"#), "");

        let root = std::env::temp_dir().join(format!("nd-idx-canvas-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("plan.canvas");
        fs::write(&file, json).unwrap();
        assert_eq!(extract_text(&file), "Sprint retrospective ideas Architecture Diagram");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn block_ids_and_bookmark_tags_are_not_searched() {
        let root = std::env::temp_dir().join(format!("nd-idx-ids-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.md"), "zebra ^idzzz1\n\n| okapi |\n|---|\n\n^idzzz2\n\n![[a#^idzzz1]]\n\n<div class=\"nd-bookmark\">\n\n[Quokka](https://example.com/)\n\n</div>\n").unwrap();
        let content = read_content("a.md", &root.join("a.md"), "markdown");
        assert!(content.body.contains("zebra") && content.body.contains("okapi") && content.body.contains("Quokka"), "{}", content.body);
        for gone in ["idzzz", "nd-bookmark", "^"] {
            assert!(!content.body.contains(gone), "{gone}: {}", content.body);
        }
        assert_eq!(content.links.iter().filter(|l| l.kind == "embed" && l.fragment.as_deref() == Some("^idzzz1")).count(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    /// Columns and tabs are tags around ordinary Markdown: what is in them is found as anywhere.
    #[test]
    fn what_is_in_columns_and_tabs_is_indexed() {
        let root = std::env::temp_dir().join(format!("nd-idx-panes-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("target.md"), "# Target\n").unwrap();
        fs::write(
            root.join("page.md"),
            "---\neditor: page\n---\n\n<div class=\"nd-columns\">\n\n<div class=\"nd-column nd-w-40\">\n\n- [ ] column task\n\n#column-tag [[target]]\n\n</div>\n\n<div class=\"nd-column\">\n\nzebra\n\n</div>\n\n</div>\n\n<div class=\"nd-tabs\">\n\n<details>\n<summary>Quokka</summary>\n\n- [ ] tab task\n\n#tab-tag okapi\n\n</details>\n\n</div>\n",
        )
        .unwrap();
        let db: Db = std::sync::Arc::new(std::sync::Mutex::new(db::open(&root).unwrap()));
        index_root(&root, &db, false);
        let conn = db.lock().unwrap();
        for word in ["zebra", "okapi", "Quokka", "column task"] {
            assert_eq!(db::search(&conn, 0, word, 10).unwrap().len(), 1, "{word}");
        }
        assert!(db::search(&conn, 0, "nd-column", 10).unwrap().is_empty());
        assert!(db::search(&conn, 0, "details", 10).unwrap().is_empty());
        assert_eq!(db::get_tags(&conn, "page.md").unwrap(), ["column-tag", "tab-tag"]);
        assert_eq!(db::get_backlinks(&conn, "target.md").unwrap().len(), 1);
        let text = fs::read_to_string(root.join("page.md")).unwrap();
        let tasks: Vec<_> = crate::tasks::parse("page.md", &text).into_iter().map(|(t, _)| crate::tasks::text_of(&t).to_string()).collect();
        assert_eq!(tasks, ["column task", "tab task"]);
        drop(conn);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn jobs_behind_a_closed_gate_wait_and_keep_their_order() {
        let gate = std::sync::Arc::new(Gate::closed_for(Duration::from_secs(60)));
        let (tx, rx) = channel();
        let (held, done) = (gate.clone(), tx.clone());
        let worker = std::thread::spawn(move || {
            held.wait();
            done.send("index").unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "nothing runs while it is closed");
        let began = Instant::now();
        gate.open_in(Duration::from_millis(150));
        tx.send("ui up").unwrap();
        assert_eq!(rx.recv().unwrap(), "ui up");
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), "index");
        assert!(began.elapsed() >= Duration::from_millis(150), "only after the delay");
        worker.join().unwrap();
        // A later, longer delay does not close it again.
        gate.open_in(Duration::from_secs(60));
        gate.wait();
    }

    #[test]
    fn a_gate_nobody_opens_opens_by_itself() {
        let began = Instant::now();
        Gate::closed_for(Duration::from_millis(100)).wait();
        assert!(began.elapsed() >= Duration::from_millis(100));
    }

    #[test]
    fn a_parser_that_panics_does_not_stop_the_indexing() {
        let root = crate::fsutil::tests::temp_dir("panic");
        for f in ["a.txt", "panics-in-tests.txt", "z.txt"] {
            fs::write(root.join(f), "words").unwrap();
        }
        let db: Db = std::sync::Arc::new(std::sync::Mutex::new(db::open(&root).unwrap()));
        for f in ["a.txt", "panics-in-tests.txt", "z.txt"] {
            index_file(&root, &db, &root.join(f)); // as the watcher does
        }
        let conn = db.lock().unwrap();
        assert_eq!(db::all_indexed_paths(&conn).unwrap().len(), 3, "it is there by name");
        assert_eq!(db::search(&conn, 1, "words", 9).unwrap().len(), 2);
        drop(conn);
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }

    #[test]
    fn a_full_scan_carries_notes_over_an_outside_rename() {
        let root = crate::fsutil::tests::temp_dir("scan-rename");
        fs::write(root.join("a.txt"), "some text").unwrap();
        let db: Db = std::sync::Arc::new(std::sync::Mutex::new(db::open(&root).unwrap()));
        index_root(&root, &db, false);
        db::save_file_note(&mut db.lock().unwrap(), "a.txt", "mine").unwrap();
        fs::rename(root.join("a.txt"), root.join("b.txt")).unwrap(); // while the app is closed
        index_root(&root, &db, false);
        let conn = db.lock().unwrap();
        assert_eq!(db::get_file_note(&conn, "b.txt").unwrap(), "mine");
        assert_eq!(db::get_file_note(&conn, "a.txt").unwrap(), "");
        drop(conn);
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn make_zip(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut w = ZipWriter::new(Cursor::new(&mut buf));
            let opts = SimpleFileOptions::default();
            for (name, body) in entries {
                w.start_file(*name, opts).unwrap();
                w.write_all(body.as_bytes()).unwrap();
            }
            w.finish().unwrap();
        }
        buf
    }

    #[test]
    fn frontmatter_aliases_work_but_cannot_explode() {
        let (props, _, body) = parse_frontmatter("---\na: &x [1, 2]\nb: *x\n---\nB");
        assert_eq!((props[1].value.as_str(), body), ("[1,2]", "B"));

        let mut bomb = String::from("---\na0: &a0 [x,x,x,x,x,x,x,x,x]\n");
        for i in 1..12 {
            bomb += &format!("a{i}: &a{i} [{}]\n", vec![format!("*a{}", i - 1); 9].join(","));
        }
        bomb += "---\nB";
        let (props, tags, body) = parse_frontmatter(&bomb);
        assert_eq!((props.len(), tags.len(), body), (0, 0, "B"));
        // Deep nesting must not overflow the stack either.
        parse_frontmatter(&format!("---\na: {}\n---\nB", "[".repeat(100_000)));
        parse_frontmatter(&format!("---\na: {}{}\n---\nB", "[".repeat(200_000), "]".repeat(200_000)));
        parse_frontmatter(&format!("---\n{}x\n---\nB", "- ".repeat(200_000)));
    }

    #[test]
    fn unclosed_marks_do_not_make_scans_quadratic() {
        let start = std::time::Instant::now();
        // Each took minutes when every opening mark searched the rest of the text.
        extract_markdown_links_and_tags("a.md", &"[".repeat(1_000_000));
        extract_markdown_links_and_tags("a.md", &"<!--".repeat(250_000));
        strip_html(&"<script>".repeat(125_000));
        extract_latex_links("a.tex", &"\\input{".repeat(20_000));
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());

        let (links, _) = extract_markdown_links_and_tags("a.md", "[[ [[a]] <!-- [[no]] --> ![[b]] [[c");
        assert_eq!(links.iter().map(|l| l.raw_target.as_str()).collect::<Vec<_>>(), ["[[a", "b"]);
        assert_eq!(strip_html("<script>x</script>a<style>b"), "a b");
    }

    #[test]
    fn a_zip_bomb_is_only_read_up_to_the_cap() {
        let path = crate::fsutil::tests::temp_dir("zipbomb").join("a.docx");
        let mut w = ZipWriter::new(fs::File::create(&path).unwrap());
        w.start_file("word/document.xml", SimpleFileOptions::default()).unwrap();
        w.write_all(b"<w:t>start</w:t>").unwrap();
        // Tags, so that no text piles up: only the cap can stop the reading.
        let block = "<w:r>".repeat(200_000);
        for _ in 0..2 * MAX_XML_BYTES / block.len() as u64 {
            w.write_all(block.as_bytes()).unwrap();
        }
        w.write_all(b"<w:t>end</w:t>").unwrap();
        w.finish().unwrap();
        assert_eq!(extract_text(&path), "start");
    }

    #[test]
    fn read_string_stops_at_the_cap() {
        let path = std::env::temp_dir().join(format!("notedeck-readcap-{}.txt", std::process::id()));
        // An odd offset puts the cut inside a two-byte character.
        let text = format!("x{}", "é".repeat(MAX_TEXT_FILE_BYTES as usize / 2 + 10));
        fs::write(&path, &text).unwrap();
        let got = read_string(&path);
        let _ = fs::remove_file(&path);
        assert!(got.starts_with("xéé") && got.len() < text.len());
        assert!(got.ends_with('\u{fffd}'));
    }

    #[test]
    fn background_jobs_run_in_order_and_survive_a_panic() {
        let (tx, rx) = channel();
        let tx2 = tx.clone();
        run_in_background(move || tx.send(1).unwrap());
        run_in_background(|| panic!("expected by this test"));
        run_in_background(move || tx2.send(2).unwrap());
        assert_eq!(rx.iter().take(2).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn docx_indexes_headers_footers_and_footnotes() {
        let bytes = make_zip(&[
            ("word/document.xml", "<w:document><w:body><w:p><w:r><w:t>Body text</w:t></w:r></w:p></w:body></w:document>"),
            ("word/header1.xml", "<w:hdr><w:p><w:r><w:t>Header alpha</w:t></w:r></w:p></w:hdr>"),
            ("word/footer2.xml", "<w:ftr><w:p><w:r><w:t>Footer beta</w:t></w:r></w:p></w:ftr>"),
            ("word/footnotes.xml", "<w:footnotes><w:footnote><w:p><w:r><w:t>Footnote gamma</w:t></w:r></w:p></w:footnote></w:footnotes>"),
            ("word/styles.xml", "<w:styles><w:t>Ignored style</w:t></w:styles>"),
        ]);
        let extracted = zip_xml_text_from_reader(Cursor::new(bytes), is_docx_text_part);
        assert!(extracted.contains("Body text"), "missing body: {extracted}");
        assert!(extracted.contains("Header alpha"), "missing header: {extracted}");
        assert!(extracted.contains("Footer beta"), "missing footer: {extracted}");
        assert!(extracted.contains("Footnote gamma"), "missing footnote: {extracted}");
        assert!(!extracted.contains("Ignored style"), "unexpected styles text: {extracted}");
        assert!(extracted.find("Body text").unwrap() < extracted.find("Header alpha").unwrap());
    }

    #[test]
    fn pptx_indexes_slides_and_speaker_notes() {
        let bytes = make_zip(&[
            ("ppt/slides/slide10.xml", "<p:sld><a:p><a:r><a:t>Slide ten</a:t></a:r></a:p></p:sld>"),
            ("ppt/slides/slide2.xml", "<p:sld><a:p><a:r><a:t>Slide two</a:t></a:r></a:p></p:sld>"),
            ("ppt/notesSlides/notesSlide2.xml", "<p:notes><a:p><a:r><a:t>Speaker note two</a:t></a:r></a:p></p:notes>"),
            ("ppt/notesSlides/notesSlide10.xml", "<p:notes><a:p><a:r><a:t>Speaker note ten</a:t></a:r></a:p></p:notes>"),
            ("ppt/theme/theme1.xml", "<a:theme>Ignored theme</a:theme>"),
        ]);
        let extracted = zip_xml_text_from_reader(Cursor::new(bytes), is_pptx_text_part);
        assert!(extracted.contains("Slide two"), "missing slide2: {extracted}");
        assert!(extracted.contains("Slide ten"), "missing slide10: {extracted}");
        assert!(extracted.contains("Speaker note two"), "missing note2: {extracted}");
        assert!(extracted.contains("Speaker note ten"), "missing note10: {extracted}");
        assert!(!extracted.contains("Ignored theme"), "unexpected theme text: {extracted}");
        assert!(extracted.find("Slide two").unwrap() < extracted.find("Slide ten").unwrap());
        assert!(extracted.find("Speaker note two").unwrap() < extracted.find("Speaker note ten").unwrap());
    }

    #[test]
    fn yaml_frontmatter_parses_types_and_tags() {
        let md = "\u{feff}---\ntitle: Quantum Notes\ncount: 42\nratio: 3.5\npublished: true\ncreated: 2026-12-19\nscheduled: 2026-12-19 09:30\nnote: 2025-03-14 meeting notes\ntags:\n  - Physics\n  - \"#research\"\naliases: [QN, Quantum]\nempty: null\n---\n# Heading\nBody text with #inline-tag";
        let (props, fm_tags, body) = parse_frontmatter(md);
        assert!(body.starts_with("# Heading"));
        assert_eq!(fm_tags, vec!["physics", "research"]);

        let by_key: HashMap<&str, (&str, &str)> = props
            .iter()
            .map(|p| (p.key.as_str(), (p.value.as_str(), p.value_type.as_str())))
            .collect();
        assert_eq!(by_key.get("title"), Some(&("Quantum Notes", "string")));
        assert_eq!(by_key.get("count"), Some(&("42", "number")));
        assert_eq!(by_key.get("ratio"), Some(&("3.5", "number")));
        assert_eq!(by_key.get("published"), Some(&("true", "bool")));
        assert_eq!(by_key.get("created"), Some(&("2026-12-19", "date")));
        assert_eq!(by_key.get("scheduled"), Some(&("2026-12-19 09:30", "date")));
        assert_eq!(by_key.get("note"), Some(&("2025-03-14 meeting notes", "string")));
        assert_eq!(by_key.get("tags").map(|x| x.1), Some("list"));
        assert_eq!(by_key.get("aliases").map(|x| x.1), Some("list"));
        assert_eq!(by_key.get("empty"), Some(&("", "null")));
    }

    #[test]
    fn markdown_extracts_wikilinks_embeds_and_skips_bad_tags() {
        let md = r#"# Main Heading #not-in-heading
## Subheading [[HeadingLink]]
See [[Other Note]], [[folder/Spec#Section 2|Custom Label]], and ![[diagram.png#page=2]].
Self link: [[#Local Anchor]].
Real tags: #ml/nlp, #study_2026 (#todo).
Skip hex colors: #fff #1a2b3c #deadbeef and pure numbers #123 #2026.
Skip URLs: https://example.com/page#frag and [Go to intro](#introduction) and entities &#123; and word#notatag.
Skip inline code: `[[Fake]] #fake-tag` and ``![[AlsoFake]] #nope``.
```markdown
[[CodeFenceLink]]
#code-fence-tag
```
~~~
#tilde-fence-tag
~~~
After fence: #after
"#;
        let (links, tags) = extract_markdown_links_and_tags("notes/main.md", md);
        let summary: Vec<(&str, &str, Option<&str>)> = links
            .iter()
            .map(|l| (l.kind.as_str(), l.raw_target.as_str(), l.fragment.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("wikilink", "HeadingLink", None),
                ("wikilink", "Other Note", None),
                ("wikilink", "folder/Spec", Some("Section 2")),
                ("embed", "diagram.png", Some("page=2")),
                ("wikilink", "", Some("Local Anchor")),
            ]
        );
        assert_eq!(tags, vec!["after", "ml/nlp", "study_2026", "todo"]);
    }

    #[test]
    fn latex_extracts_inputs_and_cites_skipping_comments_and_verbatim() {
        let tex = r#"
% \input{commented_out} \cite{ignored}
\input{chapters/intro}
\include{chapters/methods} % trailing comment \cite{also_ignored}
\includegraphics[width=0.8\linewidth]{figs/plot}
Cost is 50\% and \cite{smith2020, doe2021}.
\parencite[see][p.~4]{knuth1984}
\verb|\input{verb_ignored} \cite{verb_cite}|
\begin{verbatim}
\input{block_ignored}
\cite{block_cite}
\end{verbatim}
\citet{einstein1905}
"#;
        let links = extract_latex_links("paper/main.tex", tex);
        let summary: Vec<(&str, &str)> = links
            .iter()
            .map(|l| (l.kind.as_str(), l.raw_target.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("tex_input", "chapters/intro"),
                ("tex_input", "chapters/methods"),
                ("tex_input", "figs/plot"),
                ("tex_cite", "smith2020"),
                ("tex_cite", "doe2021"),
                ("tex_cite", "knuth1984"),
                ("tex_cite", "einstein1905"),
            ]
        );
    }

    #[test]
    fn link_resolution_and_file_meta_work_end_to_end() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("notedeck-idx-test-{}-{nanos}", std::process::id()));
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::create_dir_all(root.join("paper/chapters")).unwrap();
        fs::create_dir_all(root.join("paper/figs")).unwrap();

        fs::write(
            root.join("notes/index.md"),
            "---\nstatus: draft\n---\nLinks: [[target]], [[#Top]], #inline-tag\n",
        )
        .unwrap();
        fs::write(root.join("notes/target.md"), "# Target\n").unwrap();
        fs::write(
            root.join("paper/main.tex"),
            "\\input{chapters/intro}\n\\includegraphics{figs/fig1}\n\\cite{ref1}\n",
        )
        .unwrap();
        fs::write(root.join("paper/chapters/intro.tex"), "Intro\n").unwrap();
        fs::write(root.join("paper/figs/fig1.png"), b"\x89PNG").unwrap();
        fs::write(root.join("data.csv"), "a,b\n1,2\n").unwrap();

        // Build a minimal 2-page PDF via lopdf.
        {
            use lopdf::{dictionary, Document, Object};
            let mut doc = Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let p1 = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            let p2 = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            let pages = dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into()],
                "Count" => 2,
            };
            doc.objects.insert(pages_id, Object::Dictionary(pages));
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", catalog_id);
            doc.save(root.join("two_pages.pdf")).unwrap();
        }

        // Build a minimal 3-slide PPTX zip.
        let pptx_bytes = make_zip(&[
            ("ppt/slides/slide1.xml", "<p:sld/>"),
            ("ppt/slides/slide2.xml", "<p:sld/>"),
            ("ppt/slides/slide3.xml", "<p:sld/>"),
            ("ppt/slides/slideLayout1.xml", "<p:sldLayout/>"),
        ]);
        fs::write(root.join("deck.pptx"), &pptx_bytes).unwrap();

        let conn = db::open(&root).unwrap();
        // Pre-seed a manual tag on notes/index.md to prove reindexing doesn't clobber it.
        db::set_tags(&conn, "notes/index.md", &["manual-keep".into()]).unwrap();
        let db_arc = std::sync::Arc::new(std::sync::Mutex::new(conn));

        index_root(&root, &db_arc, false);

        let conn = db_arc.lock().unwrap();
        // Manual tag preserved alongside inline tag.
        assert_eq!(
            db::get_tags(&conn, "notes/index.md").unwrap(),
            vec!["inline-tag", "manual-keep"]
        );
        // Frontmatter prop stored.
        let props = db::get_note_props(&conn, "notes/index.md").unwrap();
        assert_eq!(props[0].key, "status");
        assert_eq!(props[0].value, "draft");
        // Wikilink resolved.
        let out_md = db::get_outgoing_links(&conn, "notes/index.md").unwrap();
        assert_eq!(out_md.len(), 2);
        assert_eq!(out_md[0].dst_path.as_deref(), Some("notes/target.md"));
        assert_eq!(out_md[1].dst_path.as_deref(), Some("notes/index.md"));
        assert_eq!(db::get_backlinks(&conn, "notes/target.md").unwrap().len(), 1);
        // LaTeX links resolved.
        let out_tex = db::get_outgoing_links(&conn, "paper/main.tex").unwrap();
        assert_eq!(out_tex[0].dst_path.as_deref(), Some("paper/chapters/intro.tex"));
        assert_eq!(out_tex[1].dst_path.as_deref(), Some("paper/figs/fig1.png"));
        assert_eq!(out_tex[2].kind, "tex_cite");
        assert_eq!(out_tex[2].dst_path, None);
        // File meta populated.
        assert_eq!(db::get_file_meta(&conn, "two_pages.pdf").unwrap().unwrap().page_count, Some(2));
        assert_eq!(db::get_file_meta(&conn, "deck.pptx").unwrap().unwrap().slide_count, Some(3));
        assert_eq!(
            db::get_file_meta(&conn, "data.csv").unwrap().unwrap().sheet_names.as_deref(),
            Some("[\"data\"]")
        );

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod locate_tests {
    use super::*;

    #[test]
    fn locate_terms_prefers_a_line_with_all_terms_then_any() {
        let dir = std::env::temp_dir().join(format!("nd-locate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, "one\nRed fox\nblue\nred and BLUE\n").unwrap();
        let terms = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(locate_terms(&f, &terms(&["red", "blue"])), (None, Some(4)));
        assert_eq!(locate_terms(&f, &terms(&["blue", "absent"])), (None, Some(3)));
        assert_eq!(locate_terms(&f, &terms(&["absent"])), (None, None));
        assert_eq!(locate_terms(&f, &[]), (None, None));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
