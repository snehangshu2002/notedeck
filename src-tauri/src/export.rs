//! Export and print of Markdown notes and notebooks, and writing exported files.
//!
//! The steps: `export_body` renders the note; the UI fills `![[embeds]]`; `export_clean` removes
//! everything that can run or load something and puts the pictures inline; a sandboxed frame of the
//! UI typesets math and draws diagrams; `export_html` / `export_document` wrap the result.
//!
//! An exported file is opened in an ordinary browser without the app's sandbox, so nothing of a
//! note may run there: scripts, event handlers, frames and forms are removed, and the file's own
//! Content-Security-Policy allows no script and no network at all.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::commands::blocking;
use crate::state::{to_rel, AppState};
use crate::{blocks, fsutil, library, markdown, notebook};

type R<T> = Result<T, String>;

const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_ALL_IMAGE_BYTES: usize = 40 * 1024 * 1024;
/// Largest rendered note that is exported or printed.
const MAX_BODY_BYTES: usize = 60 * 1024 * 1024;
const PANDOC_TIMEOUT: Duration = Duration::from_secs(60);
const IMAGE_TYPES: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("svg", "image/svg+xml"),
    ("bmp", "image/bmp"),
    ("ico", "image/x-icon"),
    ("avif", "image/avif"),
];
/// Shown where a picture could not be put into the file.
const NO_IMAGE: &str = "data:image/svg+xml;charset=utf-8,%3Csvg%20xmlns%3D%27http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%27%20width%3D%27220%27%20height%3D%2740%27%3E%3Crect%20width%3D%27219%27%20height%3D%2739%27%20fill%3D%27none%27%20stroke%3D%27%23999%27%2F%3E%3Ctext%20x%3D%2710%27%20y%3D%2725%27%20font-family%3D%27sans-serif%27%20font-size%3D%2713%27%20fill%3D%27%23777%27%3Eimage%20not%20included%3C%2Ftext%3E%3C%2Fsvg%3E";
const KATEX_CSS: &str = include_str!("../../ui/vendor/katex/katex.inline.css");
/// No script and no request: whatever got past the cleaning stays inert.
const EXPORT_CSP: &str = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'";

const EXPORT_CSS: &str = r#"
body { padding-bottom: 3rem; }
.nd-embed-card { max-height: none; }
.nd-nb-cell { margin: 0 0 1.2em; }
.nd-nb-out { margin: .4em 0; }
pre.nd-nb-text, pre.nd-nb-error { background: none; border-left: 3px solid var(--border); border-radius: 0; white-space: pre-wrap; }
pre.nd-nb-error { border-left-color: #dc2626; }
@media print {
  html, body { background: #fff; }
  body { max-width: none; margin: 0; padding: 0; font-size: 11pt; }
  h1, h2, h3, h4, h5, h6, .nd-callout-title, summary { break-after: avoid; page-break-after: avoid; }
  img, svg, tr, figure, .nd-math-block, .katex-display, .nd-mermaid { break-inside: avoid; page-break-inside: avoid; }
  p, li, pre { orphans: 3; widows: 3; }
  pre { white-space: pre-wrap; overflow-wrap: anywhere; overflow: visible; }
  table { display: table; width: 100%; overflow: visible; }
  thead { display: table-header-group; }
  th, td { overflow-wrap: anywhere; }
  img { max-height: 90vh; }
  .katex-display, .nd-math-block, .nd-embed-card { overflow: visible; }
}
"#;

/// For a browser that prints the exported file.
const FILE_PAGE_CSS: &str = "@page { margin: 16mm; }";
/// For the app's own printing. No `@page` margin: WebKitGTK then makes the pages too tall for the
/// paper and the last line of a page is lost. The print dialog's margins apply, and these.
const PRINT_PAGE_CSS: &str = "@media print { body { padding: 0 10mm; } }";

/// Reads a picture of the library by its relative path.
pub type ImageReader = Arc<dyn Fn(&str) -> R<Vec<u8>> + Send + Sync>;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

// ------------------------------------------------------------------ embeds

const EMBED_OPEN: &str = "<a class=\"nd-embed\" href=\"#\" data-embed=\"";

/// The targets of the `![[embeds]]` in rendered Markdown.
pub fn embeds_in(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in html.split(EMBED_OPEN).skip(1) {
        let target = unescape(part.split('"').next().unwrap_or_default());
        if !target.is_empty() && !out.contains(&target) {
            out.push(target);
        }
    }
    out
}

/// Put the UI's markup for each embed in its place. The result is cleaned like the rest.
pub fn fill_embeds(html: &str, embeds: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(EMBED_OPEN) {
        out.push_str(&rest[..at]);
        let link = &rest[at..];
        let target = unescape(link[EMBED_OPEN.len()..].split('"').next().unwrap_or_default());
        let Some(end) = link.find("</a>") else { break };
        match embeds.get(&target) {
            Some(markup) => out.push_str(markup),
            None => out.push_str(&link[..end + 4]),
        }
        rest = &link[end + 4..];
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------------ cleaning and pictures

fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

/// The library path a picture's `src` means, seen from the folder of the note. `Err`: why it
/// cannot be included.
pub fn image_path(src: &str, root: u32, note_dir: &str) -> Result<String, &'static str> {
    let src = src.trim();
    let local = [format!("notefile://localhost/{root}/"), format!("http://notefile.localhost/{root}/")];
    let (base, rest) = match local.iter().find_map(|p| src.strip_prefix(p.as_str())) {
        Some(rest) => ("", rest),
        None => {
            let scheme = src.split_once(':').is_some_and(|(s, _)| {
                !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
            });
            if src.starts_with("notefile:") || src.starts_with("http://notefile.localhost") {
                return Err("in another folder");
            }
            if scheme || src.starts_with("//") {
                return Err("not a file of this folder (pictures from the web are not downloaded)");
            }
            if src.starts_with('/') || src.starts_with('\\') {
                return Err("outside the folder");
            }
            (note_dir, src)
        }
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    if rest.is_empty() {
        return Err("no file name");
    }
    let mut parts: Vec<String> = base.split('/').filter(|p| !p.is_empty()).map(String::from).collect();
    // Decode first: `%2e%2e%2f` is `../` as much as `../` is.
    for part in percent_decode(rest).split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop().ok_or("outside the folder")?;
            }
            p => parts.push(p.to_string()),
        }
    }
    if parts.is_empty() {
        return Err("no file name");
    }
    Ok(parts.join("/"))
}

fn image_type(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    IMAGE_TYPES.iter().find(|(e, _)| *e == ext).map(|(_, m)| *m)
}

#[derive(Default)]
struct Inlined {
    problems: Vec<String>,
    total: usize,
}

impl Inlined {
    fn problem(&mut self, what: &str, why: &str) {
        let short: String = what.chars().take(120).collect();
        let line = format!("{short}: {why}");
        if !self.problems.contains(&line) && self.problems.len() < 50 {
            self.problems.push(line);
        }
    }

    /// The `data:` URL for a picture's `src`.
    fn image(&mut self, src: &str, root: u32, note_dir: &str, read: &ImageReader) -> String {
        if src.starts_with("data:") {
            if src.starts_with("data:image/") {
                return src.to_string();
            }
            self.problem("data: link", "not a picture");
            return NO_IMAGE.into();
        }
        let done = image_path(src, root, note_dir).and_then(|path| {
            let mime = image_type(&path).ok_or("not a picture file")?;
            let bytes = read(&path).map_err(|_| "cannot be read (missing, or too large)")?;
            if bytes.len() > MAX_IMAGE_BYTES || self.total + bytes.len() > MAX_ALL_IMAGE_BYTES {
                return Err("too large to include");
            }
            self.total += bytes.len();
            Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
        });
        done.unwrap_or_else(|why| {
            self.problem(src, why);
            NO_IMAGE.into()
        })
    }
}

/// The players the app draws for `![[sound and video]]`, as links to the files, and their names.
/// A link is relative to the note's folder, so it works for a file saved beside the note.
fn link_media(html: &str, root: u32, note_dir: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(html.len());
    let mut names = Vec::new();
    let mut rest = html;
    loop {
        let found = [("<video class=\"nd-video\"", "</video>"), ("<audio class=\"nd-audio\"", "</audio>")]
            .into_iter()
            .filter_map(|(open, close)| rest.find(open).map(|at| (at, close)))
            .min();
        let Some((at, close)) = found else { break };
        let Some(end) = rest[at..].find(close).map(|e| at + e + close.len()) else { break };
        let player = &rest[at..end];
        out.push_str(&rest[..at]);
        let mut end = end;
        // The card around the player goes with it: the link names the file by itself.
        if let Some(card) = out.rfind("<span class=\"nd-embed-card nd-media\">").filter(|_| out.ends_with("</header>") && rest[end..].starts_with("</span>")) {
            out.truncate(card);
            end += "</span>".len();
        }
        let src = player.split_once(" src=\"").and_then(|(_, s)| s.split_once('"')).map_or("", |(s, _)| s);
        if let Ok(path) = image_path(&unescape(src), root, note_dir) {
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            out.push_str(&format!("<a class=\"nd-media-link\" href=\"{}\">{}</a>", escape(&crate::mdlinks::encode_path(&relative(note_dir, &path))), escape(&name)));
            names.push(name);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    (out, names)
}

/// `path` as seen from the folder `dir`, both relative to the library.
fn relative(dir: &str, path: &str) -> String {
    let from: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    let to: Vec<&str> = path.split('/').collect();
    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts = vec![".."; from.len() - same];
    parts.extend(&to[same..]);
    parts.join("/")
}

/// Remove everything that can run or load something, and put the pictures of the library inline.
/// Returns the HTML and what could not be included.
pub fn clean(html: &str, root: u32, note_dir: &str, read: ImageReader) -> (String, Vec<String>) {
    let state = Arc::new(Mutex::new(Inlined::default()));
    let (html, linked) = link_media(html, root, note_dir);
    let html = html.as_str();
    for name in linked {
        state.lock().unwrap_or_else(|e| e.into_inner()).problem(&name, "can't play in the file, so it is a link to it");
    }
    for (tag, why) in [("<iframe", "embedded pages"), ("<video", "video"), ("<audio", "audio"), ("<object", "embedded objects")] {
        if html.to_ascii_lowercase().contains(tag) {
            state.lock().unwrap_or_else(|e| e.into_inner()).problem(why, "left out of the file");
        }
    }
    let dir = note_dir.to_string();
    let seen = state.clone();
    let mut b = ammonia::Builder::default();
    b.add_tags(["input", "svg", "path", "circle", "section", "mark", "details", "summary", "font"])
        .add_clean_content_tags(["iframe", "object", "noscript", "template", "textarea", "select"])
        .add_generic_attributes(["class", "id", "style", "data-math-style", "data-sourcepos", "align", "dir"])
        .add_tag_attributes("input", ["type", "checked", "disabled"])
        .add_tag_attributes("svg", ["viewBox", "aria-hidden"])
        .add_tag_attributes("path", ["d"])
        .add_tag_attributes("circle", ["cx", "cy", "r"])
        .add_tag_attributes("details", ["open"])
        .add_tag_attributes("ol", ["start"])
        .add_tag_attributes("font", ["color"])
        .url_schemes(HashSet::from(["http", "https", "mailto", "tel", "data", "notefile"]))
        .attribute_filter(move |element, attribute, value| {
            let lower = value.trim().to_ascii_lowercase();
            match (element, attribute) {
                ("img", "src") => {
                    let mut s = seen.lock().unwrap_or_else(|e| e.into_inner());
                    Some(Cow::Owned(s.image(value, root, &dir, &read)))
                }
                // Links stay links, but not to the app or into the file.
                (_, "href" | "cite") if lower.starts_with("data:") || lower.starts_with("notefile:") || lower.contains("//notefile.localhost") => None,
                // Styles can fetch too.
                (_, "style") if ["url(", "image-set", "\\", "@"].iter().any(|bad| lower.contains(bad)) => None,
                ("input", "type") if lower != "checkbox" => None,
                _ => Some(Cow::Borrowed(value)),
            }
        });
    let out = b.clean(html).to_string();
    let problems = std::mem::take(&mut state.lock().unwrap_or_else(|e| e.into_inner()).problems);
    (out, problems)
}

/// Math as `\(…\)` / `\[…\]` text, which Pandoc turns into Word equations.
pub fn math_to_tex(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find("data-math-style=\"") {
        let style = &rest[at + 17..];
        let display = style.starts_with("display");
        // The element that carries the attribute: <span …> or <code …>.
        let Some(open) = rest[..at].rfind('<') else { break };
        let tag: String = rest[open + 1..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        let Some(gt) = style.find('>') else { break };
        let body = &style[gt + 1..];
        let close = format!("</{tag}>");
        let Some(end) = body.find(&close) else { break };
        out.push_str(&rest[..open]);
        let (a, z) = if display { ("\\[", "\\]") } else { ("\\(", "\\)") };
        out.push_str(a);
        out.push_str(&body[..end]);
        out.push_str(z);
        rest = &body[end + close.len()..];
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------------ notebooks

fn joined(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

/// Terminal colour codes and other escape sequences, and `\r` progress lines.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                if chars.next() == Some('[') {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
            }
            '\r' if chars.peek() != Some(&'\n') => {
                // A carriage return starts the line again.
                out.truncate(out.rfind('\n').map_or(0, |p| p + 1));
            }
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// Highlighted code, rendered as a fenced block whose fence the code cannot end.
fn code_block(source: &str, language: &str) -> String {
    let mut longest = 2;
    let mut run = 0;
    for c in source.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    let lang: String = language.chars().filter(|c| c.is_ascii_alphanumeric() || "+-#".contains(*c)).collect();
    // `mermaid` or `math` as a kernel language must stay code.
    let lang = if matches!(lang.as_str(), "mermaid" | "math" | "html-live") { String::new() } else { lang };
    markdown::render(&format!("{fence}{lang}\n{source}\n{fence}\n"))
}

fn output_html(out: &Value, problems: &mut Vec<String>) -> String {
    let pre = |class: &str, text: &str| format!("<pre class=\"{class}\">{}</pre>\n", escape(&strip_ansi(text)));
    match out.get("output_type").and_then(Value::as_str).unwrap_or_default() {
        "stream" => pre("nd-nb-text", &joined(out.get("text"))),
        "error" => {
            let trace: Vec<&str> = out.get("traceback").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            let text = if trace.is_empty() {
                format!("{}: {}", joined(out.get("ename")), joined(out.get("evalue")))
            } else {
                trace.join("\n")
            };
            pre("nd-nb-error", &text)
        }
        "execute_result" | "display_data" => {
            let Some(data) = out.get("data").and_then(Value::as_object) else { return String::new() };
            let get = |k: &str| data.get(k).map(|v| joined(Some(v))).filter(|s| !s.is_empty());
            for mime in ["image/png", "image/jpeg"] {
                if let Some(b64) = get(mime) {
                    let b64: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
                    return format!("<img alt=\"output\" src=\"data:{mime};base64,{}\">\n", escape(&b64));
                }
            }
            if let Some(svg) = get("image/svg+xml") {
                let b64 = base64::engine::general_purpose::STANDARD.encode(svg);
                return format!("<img alt=\"output\" src=\"data:image/svg+xml;base64,{b64}\">\n");
            }
            if let Some(html) = get("text/html") {
                if html.to_ascii_lowercase().contains("<script") {
                    let line = "An interactive output: its script is not included".to_string();
                    if !problems.contains(&line) {
                        problems.push(line);
                    }
                }
                return format!("<div>{html}</div>\n");
            }
            if let Some(md) = get("text/markdown") {
                return markdown::render(&md);
            }
            if let Some(tex) = get("text/latex") {
                return format!("<div><span data-math-style=\"display\">{}</span></div>\n", escape(tex.trim().trim_matches('$')));
            }
            if data.contains_key("application/javascript") {
                problems.push("A JavaScript output is not included".into());
            }
            get("text/plain").map(|t| pre("nd-nb-text", &t)).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// The body of a notebook's page, before cleaning.
pub fn notebook_body(nb: &Value, problems: &mut Vec<String>) -> String {
    let language = nb
        .pointer("/metadata/language_info/name")
        .or_else(|| nb.pointer("/metadata/kernelspec/language"))
        .and_then(Value::as_str)
        .unwrap_or("python");
    let mut html = String::new();
    for cell in nb.get("cells").and_then(Value::as_array).into_iter().flatten() {
        let source = joined(cell.get("source"));
        html.push_str("<div class=\"nd-nb-cell\">\n");
        match cell.get("cell_type").and_then(Value::as_str).unwrap_or_default() {
            "markdown" => {
                let mut part = markdown::render(&source);
                // Pictures pasted into a cell are kept in the cell.
                for (name, data) in cell.get("attachments").and_then(Value::as_object).into_iter().flatten() {
                    let Some((mime, b64)) = data.as_object().and_then(|d| d.iter().next()) else { continue };
                    let url = format!("data:{};base64,{}", escape(mime), escape(&joined(Some(b64))));
                    let encoded = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC).to_string();
                    for n in [escape(name), name.replace(' ', "%20"), encoded] {
                        part = part.replace(&format!("src=\"attachment:{n}\""), &format!("src=\"{url}\""));
                    }
                }
                html.push_str(&part);
            }
            "code" => {
                if !source.trim().is_empty() {
                    html.push_str(&code_block(&source, language));
                }
                for out in cell.get("outputs").and_then(Value::as_array).into_iter().flatten() {
                    html.push_str("<div class=\"nd-nb-out\">");
                    html.push_str(&output_html(out, problems));
                    html.push_str("</div>\n");
                }
            }
            _ => {
                html.push_str("<pre>");
                html.push_str(&escape(&source));
                html.push_str("</pre>\n");
            }
        }
        html.push_str("</div>\n");
    }
    html
}

// ------------------------------------------------------------------ tabs

/// Calls `tag` for each `<details>` that is a tab of a `div.nd-tabs` (not a toggle inside one),
/// with its place and whether it closes. The HTML is comrak's or ammonia's, so tags are whole.
fn tab_tags(html: &str) -> Vec<(usize, bool)> {
    let mut found = Vec::new();
    // For each open `<div>`: whether it holds tabs, and how deep in `<details>` it was opened.
    let mut divs: Vec<(bool, usize)> = Vec::new();
    let mut details = 0usize;
    for (at, _) in html.match_indices('<') {
        let rest = &html[at..];
        if rest.starts_with("<div") {
            divs.push((rest.starts_with("<div class=\"nd-tabs\""), details));
        } else if rest.starts_with("</div>") {
            divs.pop();
        } else if rest.starts_with("<details") {
            if divs.last().is_some_and(|&(tabs, depth)| tabs && depth == details) {
                found.push((at, false));
            }
            details += 1;
        } else if rest.starts_with("</details>") {
            details = details.saturating_sub(1);
            if divs.last().is_some_and(|&(tabs, depth)| tabs && depth == details) {
                found.push((at, true));
            }
        }
    }
    found
}

/// Every tab of `html` open.
fn open_tabs(html: &str) -> Cow<'_, str> {
    let tags = tab_tags(html);
    if tags.is_empty() {
        return Cow::Borrowed(html);
    }
    let mut out = html.to_string();
    for (at, closes) in tags.into_iter().rev() {
        if !closes && !out[at..].starts_with("<details open") {
            out.insert_str(at + "<details".len(), " open");
        }
    }
    Cow::Owned(out)
}

/// Each tab of `html` as a heading with its name and what it holds, for Word, which has no tabs.
fn tabs_as_headings(html: &str) -> String {
    let mut out = html.to_string();
    for (at, closes) in tab_tags(html).into_iter().rev() {
        if closes {
            out.replace_range(at..at + "</details>".len(), "");
            continue;
        }
        let Some(open) = out[at..].find('>').map(|e| at + e + 1) else { continue };
        let lead = out[open..].len() - out[open..].trim_start().len();
        let Some(name) = out[open + lead..].strip_prefix("<summary>") else { continue };
        let Some(end) = name.find("</summary>") else { continue };
        let heading = format!("<h3>{}</h3>", &name[..end]);
        out.replace_range(at..open + lead + "<summary>".len() + end + "</summary>".len(), &heading);
    }
    out
}

// ------------------------------------------------------------------ the document

/// One self-contained page, always light. `for_print` leaves the policy to the app's own frame
/// (whose script has to run there) and opens folded sections.
pub fn document(title: &str, body: &str, for_print: bool) -> String {
    let csp = if for_print {
        String::new()
    } else {
        format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{EXPORT_CSP}\">\n")
    };
    let page_css = if for_print { PRINT_PAGE_CSS } else { FILE_PAGE_CSS };
    // A saved file has no script: its tabs are all open, one below another, their names above.
    let body = if for_print { Cow::Owned(body.replace("<details", "<details open")) } else { open_tabs(body) };
    let katex = if body.contains("class=\"katex") { KATEX_CSS } else { "" };
    format!(
        "<!DOCTYPE html>\n<html data-theme=\"light\">\n<head>\n<meta charset=\"utf-8\">\n{csp}<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<style>{}</style>\n<style>{EXPORT_CSS}{page_css}</style>\n<style>{katex}</style>\n</head>\n<body>\n{body}\n</body>\n</html>\n",
        escape(title),
        markdown::page_css(),
    )
}

// ------------------------------------------------------------------ writing files

/// The file a chosen name stands for: `.ext` is added unless the name ends in it, so that an
/// export never takes the place of a note. The second value says the name changed, so the
/// dialog did not ask about replacing that file.
pub fn with_extension(chosen: &Path, ext: &str) -> (PathBuf, bool) {
    let same = |e: &str| e.eq_ignore_ascii_case(ext) || (ext == "html" && e.eq_ignore_ascii_case("htm"));
    if chosen.extension().and_then(|e| e.to_str()).is_some_and(same) {
        return (chosen.to_path_buf(), false);
    }
    let mut name = chosen.as_os_str().to_os_string();
    name.push(".");
    name.push(ext);
    (PathBuf::from(name), true)
}

/// Write `bytes` to `target`. A file that is there is only replaced with `replace`, and after
/// `keep` kept its content.
pub fn write_output(target: &Path, bytes: &[u8], replace: bool, keep: impl FnOnce(&[u8]) -> R<()>) -> R<()> {
    match fsutil::read_opt(target)? {
        Some(_) if !replace => Err(format!("{} already exists, so nothing was written", target.display())),
        Some(old) => {
            if old != bytes {
                keep(&old)?;
            }
            fsutil::atomic_write(target, bytes)
        }
        None => fsutil::atomic_write(target, bytes),
    }
}

/// The library file at `path`, if it is one.
fn in_library(state: &AppState, path: &Path) -> Option<(u32, String)> {
    let roots = state.roots();
    // The deepest library, for libraries inside libraries.
    roots
        .iter()
        .filter(|r| !state.is_remote(r.id))
        .filter_map(|r| to_rel(Path::new(&r.path), path).filter(|rel| !rel.is_empty()).map(|rel| (r.id, rel)))
        .min_by_key(|(_, rel)| rel.len())
}

/// Ask where to save and write there. `None`: the user cancelled.
async fn save_with_dialog(app: AppHandle, state: &AppState, root: u32, note: &str, name: String, ext: &'static str, label: &'static str, bytes: Vec<u8>) -> R<Option<String>> {
    // Also the folder of a single file. An SSH address is no folder here.
    let folder = state.root_string(root).ok().and_then(|p| Path::new(note).parent().map(|d| Path::new(&p).join(d))).filter(|d| d.is_dir());
    let picker = app.clone();
    let chosen = tauri::async_runtime::spawn_blocking(move || {
        let mut d = picker.dialog().file().set_title("Save as").add_filter(label, &[ext]).set_file_name(name);
        if let Some(folder) = folder {
            d = d.set_directory(folder);
        }
        // The system dialog asks before a name that exists is taken.
        let Some(chosen) = d.blocking_save_file().and_then(|p| p.into_path().ok()) else { return None };
        let (target, changed) = with_extension(&chosen, ext);
        if changed && target.exists() {
            let yes = picker
                .dialog()
                .message(format!("{} already exists. Replace it?", target.display()))
                .title("Replace file")
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCancelCustom("Replace".into(), "Cancel".into()))
                .blocking_show();
            if !yes {
                return None;
            }
        }
        Some(target)
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(target) = chosen else { return Ok(None) };
    let kept = in_library(state, &target);
    write_output(&target, &bytes, true, |old| {
        let Some((id, rel)) = &kept else { return Ok(()) };
        crate::commands::keeper(state, *id)?
            .force(rel, old, "export")
            .map_err(|e| format!("The file that is there could not be kept in the history, so it was not replaced. {}", e.reason()))
    })?;
    Ok(Some(target.to_string_lossy().into_owned()))
}

/// Write the sample theme where the user chooses, to edit and import again.
#[tauri::command]
pub async fn save_theme_example(app: AppHandle, state: State<'_, AppState>) -> R<Option<String>> {
    let bytes = include_bytes!("../../themes/example.json").to_vec();
    // No library has the id `u32::MAX`, so the dialog does not start in a library folder.
    save_with_dialog(app, &state, u32::MAX, "", "my-theme.json".into(), "json", "Theme", bytes).await
}

// ------------------------------------------------------------------ Pandoc

/// Pandoc on this machine: on `PATH`, or where its Windows installer puts it.
pub fn find_pandoc(path_var: Option<&std::ffi::OsStr>, extra: &[PathBuf]) -> Option<PathBuf> {
    let name = if cfg!(windows) { "pandoc.exe" } else { "pandoc" };
    let dirs = path_var.map(|v| std::env::split_paths(v).collect::<Vec<_>>()).unwrap_or_default();
    dirs.iter()
        .chain(extra)
        // An empty or relative entry would mean the current folder.
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn pandoc() -> Option<PathBuf> {
    let extra: Vec<PathBuf> = if cfg!(windows) {
        ["LOCALAPPDATA", "ProgramFiles"]
            .iter()
            .filter_map(|v| std::env::var_os(v))
            .map(|v| PathBuf::from(v).join("Pandoc"))
            .collect()
    } else {
        Vec::new()
    };
    find_pandoc(std::env::var_os("PATH").as_deref(), &extra)
}

/// Arguments for HTML on stdin to Word on stdout. Nothing in them comes from a note.
pub fn pandoc_args(sandbox: bool) -> Vec<&'static str> {
    let mut args = vec!["--from=html+tex_math_single_backslash", "--to=docx", "--output=-"];
    if sandbox {
        args.push("--sandbox");
    }
    args
}

/// Run `program` with `input` on stdin in the folder `cwd`, for at most `timeout`.
fn run_piped(program: &Path, args: &[&str], cwd: &Path, input: Vec<u8>, timeout: Duration) -> R<Vec<u8>> {
    let mut cmd = crate::proc::command(program);
    cmd.args(args).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Cannot start Pandoc: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no input pipe")?;
    std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let drain = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    };
    let out = drain(Box::new(child.stdout.take().ok_or("no output pipe")?));
    let err = drain(Box::new(child.stderr.take().ok_or("no error pipe")?));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Pandoc took too long and was stopped".into());
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let out = out.join().unwrap_or_default();
    if !status.success() {
        let err = String::from_utf8_lossy(&err.join().unwrap_or_default()).chars().take(400).collect::<String>();
        return Err(format!("Pandoc failed: {}", err.trim()));
    }
    Ok(out)
}

/// Word file from cleaned HTML, whose pictures are all inside it.
pub fn to_docx(program: &Path, html: String) -> R<Vec<u8>> {
    // An empty folder to run in: relative names in the input lead nowhere.
    let dir = std::env::temp_dir().join(format!("notedeck-pandoc-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    let input = html.into_bytes();
    // Some distributions' Pandoc cannot write Word files with --sandbox (its templates are
    // separate files), and old ones do not know it. The input refers to nothing outside itself.
    let done = run_piped(program, &pandoc_args(true), &dir, input.clone(), PANDOC_TIMEOUT)
        .or_else(|_| run_piped(program, &pandoc_args(false), &dir, input, PANDOC_TIMEOUT));
    let _ = std::fs::remove_dir_all(&dir);
    let bytes = done?;
    if !bytes.starts_with(b"PK") {
        return Err("Pandoc did not write a Word file".into());
    }
    Ok(bytes)
}

// ------------------------------------------------------------------ commands

#[derive(Serialize)]
pub struct ExportBody {
    pub html: String,
    pub embeds: Vec<String>,
    pub problems: Vec<String>,
}

#[derive(Serialize)]
pub struct Cleaned {
    pub html: String,
    pub problems: Vec<String>,
}

fn title_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem).to_string()
}

/// The note as HTML, not yet cleaned.
#[tauri::command]
pub async fn export_body(state: State<'_, AppState>, root: u32, path: String) -> R<ExportBody> {
    let loc = state.loc(root)?;
    let folder = crate::state::folder_name(&state, root);
    let sources = blocks::Folder::of(&state, root).ok();
    blocking(move || {
        let text = String::from_utf8_lossy(&loc.read(&path)?).into_owned();
        let mut problems = Vec::new();
        let html = match library::kind_of(Path::new(&path)) {
            "markdown" => {
                let html = notedeck_types::page::fill_breadcrumb(&markdown::render(&text), &notedeck_types::page::crumbs(&folder, &path));
                // Synced blocks are exported as the text they show.
                match &sources {
                    Some(folder) => blocks::Copies::new(folder, &path, markdown::render).fill(&html, &path),
                    None => html,
                }
            }
            _ if path.to_ascii_lowercase().ends_with(".ipynb") => notebook_body(&notebook::load_str(&text)?, &mut problems),
            _ => return Err("Only Markdown notes and notebooks can be exported".into()),
        };
        Ok(ExportBody { embeds: embeds_in(&html), html, problems })
    })
    .await
}

fn image_reader(state: &AppState, root: u32) -> R<ImageReader> {
    if let Some(lib) = state.remote(root) {
        return Ok(Arc::new(move |rel: &str| {
            crate::remote::rel_parts(rel)?;
            lib.read(rel)
        }));
    }
    let loc = state.loc(root)?;
    Ok(Arc::new(move |rel: &str| {
        // Refuses `..` and links that lead out of the folder.
        let abs = loc.shown_file(rel)?;
        let meta = std::fs::metadata(&abs).map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > MAX_IMAGE_BYTES as u64 {
            return Err("not a file, or too large".into());
        }
        std::fs::read(&abs).map_err(|e| e.to_string())
    }))
}

#[tauri::command]
pub async fn export_clean(state: State<'_, AppState>, root: u32, path: String, html: String, embeds: HashMap<String, String>, word: bool) -> R<Cleaned> {
    let read = image_reader(&state, root)?;
    blocking(move || {
        let filled = fill_embeds(&html, &embeds);
        if filled.len() > MAX_BODY_BYTES {
            return Err("This note is too large to export or print".into());
        }
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        let (html, mut problems) = clean(&filled, root, dir, read);
        let mut html = html;
        if word && (html.contains("class=\"nd-columns\"") || html.contains("class=\"nd-tabs\"")) {
            html = tabs_as_headings(&html);
            problems.push("Columns and tabs are put one below another in Word files".into());
        }
        if word && (html.contains("class=\"nd-c-") || html.contains("class=\"nd-bg-")) {
            problems.push("Text and background colours are not kept in Word files".into());
        }
        if html.len() > MAX_BODY_BYTES {
            return Err("With its pictures this note is too large to export or print".into());
        }
        let html = if word { math_to_tex(&html) } else { html };
        Ok(Cleaned { html, problems })
    })
    .await
}

/// The page to print.
#[tauri::command]
pub async fn export_document(path: String, body: String) -> R<String> {
    blocking(move || Ok(document(&title_of(&path), &body, true))).await
}

#[tauri::command]
pub async fn export_html(app: AppHandle, state: State<'_, AppState>, root: u32, path: String, body: String) -> R<Option<String>> {
    let title = title_of(&path);
    let page = document(&title, &body, false);
    save_with_dialog(app, &state, root, &path, format!("{title}.html"), "html", "Web page", page.into_bytes()).await
}

#[tauri::command]
pub async fn export_pandoc() -> bool {
    pandoc().is_some()
}

#[tauri::command]
pub async fn export_docx(app: AppHandle, state: State<'_, AppState>, root: u32, path: String, body: String) -> R<Option<String>> {
    let program = pandoc().ok_or("Pandoc is not installed")?;
    let title = title_of(&path);
    let page = format!("<!DOCTYPE html><html><head><meta charset=\"utf-8\"></head><body>{body}</body></html>");
    let bytes = blocking(move || to_docx(&program, page)).await?;
    save_with_dialog(app, &state, root, &path, format!("{title}.docx"), "docx", "Word document", bytes).await
}

/// Save the PNG of a diagram, made by the UI.
#[tauri::command]
pub async fn export_png(app: AppHandle, state: State<'_, AppState>, root: u32, path: String, data: String) -> R<Option<String>> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())?;
    if !bytes.starts_with(b"\x89PNG") {
        return Err("Not a PNG picture".into());
    }
    let name = format!("{} diagram.png", title_of(&path));
    save_with_dialog(app, &state, root, &path, name, "png", "PNG picture", bytes).await
}

#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;
