//! `notefile://` URI scheme. Serves files from a library root so HTML notes
//! can load their relative CSS, images and scripts.
//!
//! URL shape: `notefile://localhost/<rootId>/<relative/path>` on Linux/macOS,
//! `http://notefile.localhost/<rootId>/<relative/path>` on Windows.
//! A `Range: bytes=a-b` request reads only that part of the file (the PDF viewer relies on it).
//! Add `?render=md&theme=dark` to get a Markdown file rendered as HTML.
//!
//! Two internal routes support the note preview frames:
//! - `/__nd/frame-bridge.js` serves the preview bridge script, `/__nd/frame-keys.js` the one that
//!   passes on app shortcuts.
//! - `/__nd/vendor/katex/{katex.min.js,katex.inline.css}` serve KaTeX for Markdown math,
//!   `/__nd/vendor/mermaid/mermaid.min.js` serves Mermaid for diagrams.
//! - `/__preview/<token>` serves HTML the UI staged with `set_preview`.
//! - `/__docx/<token>/<zip entry>` serves an image of a Word document rendered by `render_docx`;
//!   only entries that document's HTML references are served ([`DocMediaStore`]).
//!
//! HTML responses carry their own CSP ([`NOTE_CSP`]). Notes are shown in
//! sandboxed frames loaded from this scheme rather than `srcdoc`, because a
//! `srcdoc` frame inherits the app's strict CSP, which blocks the note's own
//! scripts and `notefile:` stylesheets.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use percent_encoding::percent_decode_str;
use tauri::http::{header, HeaderValue, Method, Request, Response, StatusCode};
use tauri::{AppHandle, Manager};

use crate::{docx, library, markdown};
use crate::state::AppState;

const ALLOWED_ORIGINS: &[&str] = &[
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];

/// Policy for note documents. Notes may use inline scripts, styles and web
/// resources, as before the app CSP existed. `*` does not match the `ipc:`
/// scheme, so note scripts cannot reach the Tauri IPC endpoint on Linux/macOS.
pub const NOTE_CSP: &str = "default-src * notefile: http://notefile.localhost data: blob: 'unsafe-inline' 'unsafe-eval'";

const FRAME_BRIDGE_JS: &str = include_str!("../../ui/frame-bridge.js");
const FRAME_KEYS_JS: &str = include_str!("../../ui/frame-keys.js");

/// Files under `/__nd/vendor/katex/` that note pages may load.
const KATEX_FILES: &[&str] = &["katex.min.js", "katex.inline.css"];

/// Files under `/__nd/vendor/mermaid/` that note pages may load.
const MERMAID_FILES: &[&str] = &["mermaid.min.js"];

/// The app asset behind a `/__nd/vendor/…` path, if note pages may load it.
fn vendor_asset(path: &str) -> Option<String> {
    let allowed = |lib: &str, files: &[&str]| {
        let file = path.strip_prefix("__nd/vendor/")?.strip_prefix(lib)?.strip_prefix('/')?;
        files.contains(&file).then(|| format!("vendor/{lib}/{file}"))
    };
    allowed("katex", KATEX_FILES).or_else(|| allowed("mermaid", MERMAID_FILES))
}

/// Most staged previews kept at once; older ones are evicted first.
///
/// These two only evict documents a frame has already loaded: a notebook stages every visible
/// cell at once, and one evicted before its frame asks for it would show "preview expired".
const MAX_PREVIEWS: usize = 8;
const MAX_PREVIEW_BYTES: usize = 8 * 1024 * 1024;
/// Limits that also count documents no frame has loaded yet. The second one is the largest
/// single document too.
const MAX_STAGED: usize = 24;
const MAX_STAGED_BYTES: usize = 32 * 1024 * 1024;

/// HTML documents staged by the UI for preview frames, keyed by frame token.
#[derive(Default)]
pub struct PreviewStore {
    inner: Mutex<PreviewInner>,
}

#[derive(Default)]
struct PreviewInner {
    docs: HashMap<String, Staged>,
    order: VecDeque<String>,
}

struct Staged {
    html: String,
    /// A frame has loaded it.
    served: bool,
}

impl PreviewInner {
    /// Drop the oldest documents over the limits; the newest one always stays.
    fn evict(&mut self) {
        let mut bytes: usize = self.docs.values().map(|d| d.html.len()).sum();
        loop {
            let older = self.order.len().saturating_sub(1);
            let over = |count, size| self.order.len() > count || bytes > size;
            let victim = if over(MAX_PREVIEWS, MAX_PREVIEW_BYTES) {
                self.order.iter().take(older).position(|t| self.docs.get(t).is_some_and(|d| d.served))
            } else {
                None
            };
            let victim = victim.or((older > 0 && over(MAX_STAGED, MAX_STAGED_BYTES)).then_some(0));
            let Some(token) = victim.and_then(|i| self.order.remove(i)) else { return };
            bytes -= self.docs.remove(&token).map_or(0, |d| d.html.len());
        }
    }
}

pub fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 64
        && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl PreviewStore {
    pub fn set(&self, token: String, html: String) -> Result<(), String> {
        if !valid_token(&token) {
            return Err("invalid preview token".into());
        }
        if html.len() > MAX_STAGED_BYTES {
            return Err("preview too large".into());
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.docs.insert(token.clone(), Staged { html, served: false }).is_some() {
            g.order.retain(|t| *t != token);
        }
        g.order.push_back(token);
        g.evict();
        Ok(())
    }

    pub fn get(&self, token: &str) -> Option<String> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let doc = g.docs.get_mut(token)?;
        doc.served = true;
        let html = doc.html.clone();
        g.evict();
        Some(html)
    }

    pub fn remove(&self, token: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.docs.remove(token).is_some() {
            g.order.retain(|t| t != token);
        }
    }
}

/// Base URL of this protocol as the webview sees it (`ui-wasm/src/util.rs` picks the same one).
pub const NOTEFILE_BASE: &str = if cfg!(windows) { "http://notefile.localhost/" } else { "notefile://localhost/" };

/// Most rendered Word documents whose images stay servable.
const MAX_DOC_MEDIA: usize = 8;

/// Images of rendered Word documents: token -> (.docx path, zip entries its HTML uses).
/// Images are read from the .docx on request instead of being held in memory.
#[derive(Default)]
pub struct DocMediaStore {
    inner: Mutex<(HashMap<String, (PathBuf, HashSet<String>)>, VecDeque<String>)>,
}

impl DocMediaStore {
    pub fn set(&self, token: String, path: PathBuf, entries: HashSet<String>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.0.insert(token.clone(), (path, entries)).is_none() {
            g.1.push_back(token);
        }
        while g.1.len() > MAX_DOC_MEDIA {
            if let Some(old) = g.1.pop_front() {
                g.0.remove(&old);
            }
        }
    }

    /// The .docx holding `entry`, if `token` is live and its document uses that entry.
    pub fn lookup(&self, token: &str, entry: &str) -> Option<PathBuf> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.0.get(token).filter(|(_, set)| set.contains(entry)).map(|(p, _)| p.clone())
    }

    pub fn remove(&self, token: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.0.remove(token).is_some() {
            g.1.retain(|t| t != token);
        }
    }
}

fn serve_doc_media(app: &AppHandle, rest: &str, origin: Option<&'static str>) -> Response<Cow<'static, [u8]>> {
    let Some((token, entry)) = rest.split_once('/') else { return not_found("no such image", origin) };
    let path = app.try_state::<DocMediaStore>().and_then(|st| st.lookup(token, entry));
    let Some(bytes) = path.and_then(|p| docx::read_media(&p, entry)) else {
        return not_found("no such image", origin);
    };
    let mime = mime_guess::from_path(entry).first_or_octet_stream();
    // SVG is served as an image only (no CSP needed: <img> never runs its scripts).
    respond(StatusCode::OK, mime.essence_str(), bytes, origin)
}

fn allowed_origin(req: &Request<Vec<u8>>) -> Option<&'static str> {
    let origin = req.headers().get(header::ORIGIN)?.to_str().ok()?;
    ALLOWED_ORIGINS.iter().copied().find(|&o| o == origin)
}

fn respond(
    status: StatusCode,
    mime: &str,
    body: Vec<u8>,
    origin: Option<&'static str>,
) -> Response<Cow<'static, [u8]>> {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::VARY, "Origin");
    // Everything a frame shows as a document that can run scripts: also XHTML, SVG and other XML.
    if mime.starts_with("text/html") || mime.contains("xml") {
        builder = builder.header(header::CONTENT_SECURITY_POLICY, NOTE_CSP);
    }
    if let Some(o) = origin {
        builder = builder.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
    }
    builder.body(Cow::Owned(body)).unwrap()
}

fn not_found(msg: &str, origin: Option<&'static str>) -> Response<Cow<'static, [u8]>> {
    respond(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", msg.as_bytes().to_vec(), origin)
}

/// What a `Range` header asks of a file.
#[derive(Debug, PartialEq)]
enum ByteRange {
    /// No (usable) range: send the whole file, as RFC 9110 allows for ranges we don't support.
    Full,
    /// Inclusive first and last byte.
    Part(u64, u64),
    Unsatisfiable,
}

/// The most of a video or sound file answered at once.
const MEDIA_PIECE: u64 = 4 * 1024 * 1024;

/// Parse `bytes=a-b`, `bytes=a-` and `bytes=-n` for a file of `len` bytes. Multi-part ranges
/// count as `Full`.
fn parse_range(header: Option<&str>, len: u64) -> ByteRange {
    let Some((first, last)) = header.and_then(|h| h.trim().strip_prefix("bytes=")).and_then(|s| s.split_once('-')) else {
        return ByteRange::Full;
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if !digits(first) || !digits(last) {
        return ByteRange::Full;
    }
    match (first.parse::<u64>().ok(), last.parse::<u64>().ok()) {
        (Some(a), Some(b)) if a > b => ByteRange::Full,
        (Some(a), _) if a >= len => ByteRange::Unsatisfiable,
        (Some(a), b) => ByteRange::Part(a, b.unwrap_or(u64::MAX).min(len - 1)),
        (None, Some(n)) if first.is_empty() => match n.min(len) {
            0 => ByteRange::Unsatisfiable,
            n => ByteRange::Part(len - n, len - 1),
        },
        _ => ByteRange::Full,
    }
}

/// Answer a request with a `Range` header, reading only those bytes. None: send the whole file.
fn serve_range(
    abs: &Path,
    range: Option<&str>,
    mime: &str,
    origin: Option<&'static str>,
) -> Option<Response<Cow<'static, [u8]>>> {
    range?;
    let mut file = File::open(abs).ok()?;
    let len = file.metadata().ok().filter(|m| m.is_file())?.len();
    let (status, body, content_range) = match parse_range(range, len) {
        ByteRange::Full => return None,
        ByteRange::Unsatisfiable => (StatusCode::RANGE_NOT_SATISFIABLE, Vec::new(), format!("bytes */{len}")),
        ByteRange::Part(first, mut last) => {
            // A player asks for "everything from here": give it in pieces, not a whole film at once.
            if mime.starts_with("video/") || mime.starts_with("audio/") {
                last = last.min(first.saturating_add(MEDIA_PIECE - 1));
            }
            let mut buf = vec![0; usize::try_from(last - first + 1).ok()?];
            file.seek(SeekFrom::Start(first)).ok()?;
            file.read_exact(&mut buf).ok()?;
            (StatusCode::PARTIAL_CONTENT, buf, format!("bytes {first}-{last}/{len}"))
        }
    };
    let body_len = body.len();
    let mut resp = respond(status, mime, body, origin);
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body_len));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_RANGE, HeaderValue::from_str(&content_range).ok()?);
    // Lets the reader notice that the file changed between two ranges.
    let (mtime, size) = library::stamp(abs)?;
    headers.insert(header::ETAG, HeaderValue::from_str(&format!("\"{mtime:x}-{size:x}\"")).ok()?);
    if origin.is_some() {
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("Accept-Ranges, Content-Length, Content-Range, ETag"),
        );
    }
    Some(resp)
}

/// CORS preflight. The PDF viewer's `Range` header can need one; only the app's own origins pass.
fn preflight(origin: Option<&'static str>) -> Response<Cow<'static, [u8]>> {
    let mut resp = respond(StatusCode::NO_CONTENT, "text/plain", Vec::new(), origin);
    if origin.is_some() {
        let headers = resp.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET"));
        headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("Range"));
    }
    resp
}

pub fn handle(app: &AppHandle, req: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let origin = allowed_origin(req);
    if req.method() == Method::OPTIONS {
        return preflight(origin);
    }
    let uri = req.uri();
    let path = percent_decode_str(uri.path()).decode_utf8_lossy().into_owned();
    let trimmed = path.trim_start_matches('/');
    let script = match trimmed {
        "__nd/frame-bridge.js" => Some(FRAME_BRIDGE_JS),
        "__nd/frame-keys.js" => Some(FRAME_KEYS_JS),
        _ => None,
    };
    if let Some(js) = script {
        return respond(StatusCode::OK, "text/javascript; charset=utf-8", js.as_bytes().to_vec(), origin);
    }
    // KaTeX and Mermaid for Markdown notes, served from the app's embedded UI assets.
    if trimmed.starts_with("__nd/vendor/") {
        let asset = vendor_asset(trimmed).and_then(|p| app.asset_resolver().get(p));
        return match asset {
            Some(a) => respond(StatusCode::OK, &a.mime_type, a.bytes.to_vec(), origin),
            None => not_found("no such file", origin),
        };
    }
    if let Some(rest) = trimmed.strip_prefix("__docx/") {
        return serve_doc_media(app, rest, origin);
    }
    if let Some(token) = trimmed.strip_prefix("__preview/") {
        let html = app.try_state::<PreviewStore>().and_then(|st| st.get(token));
        return match html {
            Some(html) => respond(StatusCode::OK, "text/html; charset=utf-8", html.into_bytes(), origin),
            None => not_found("preview expired", origin),
        };
    }
    let mut parts = trimmed.splitn(2, '/');
    let Some(root_id) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return not_found("bad library id", origin);
    };
    let rel = parts.next().unwrap_or("");
    let state = app.state::<AppState>();
    // SSH libraries: read straight from the server (this runs on its own thread).
    if let Some(lib) = state.remote(root_id) {
        return serve_remote(&lib, rel, uri.query().unwrap_or(""), origin);
    }
    let abs = match state.resolve_shown(root_id, rel) {
        Ok(p) => p,
        Err(e) => return respond(StatusCode::FORBIDDEN, "text/plain", e.into_bytes(), origin),
    };
    let query = uri.query().unwrap_or("");
    let render_md = query.split('&').any(|kv| kv == "render=md");
    let theme = if query.split('&').any(|kv| kv == "theme=dark") { "dark" } else { "light" };

    let read = || std::fs::read(&abs);

    if render_md {
        let Ok(bytes) = read() else { return not_found("file not found", origin) };
        let html = markdown::render(&String::from_utf8_lossy(&bytes));
        return respond(
            StatusCode::OK,
            "text/html; charset=utf-8",
            markdown::page(&html, theme, None).into_bytes(),
            origin,
        );
    }

    let mime = mime_guess::from_path(&abs).first_or_octet_stream();
    let mime = match (mime.type_().as_str(), mime.subtype().as_str()) {
        ("text", _) => format!("{mime}; charset=utf-8"),
        _ => mime.to_string(),
    };
    let range = req.headers().get(header::RANGE).and_then(|v| v.to_str().ok());
    if let Some(resp) = serve_range(&abs, range, &mime, origin) {
        return resp;
    }
    let Ok(bytes) = read() else { return not_found("file not found", origin) };
    let mut resp = respond(StatusCode::OK, &mime, bytes, origin);
    resp.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    resp
}

/// A file of an SSH library, read whole over SFTP (no byte ranges).
fn serve_remote(lib: &crate::remote::RemoteLib, rel: &str, query: &str, origin: Option<&'static str>) -> Response<Cow<'static, [u8]>> {
    if let Err(e) = crate::remote::rel_parts(rel) {
        return respond(StatusCode::FORBIDDEN, "text/plain", e.into_bytes(), origin);
    }
    let Ok(bytes) = lib.read(rel) else { return not_found("file not found", origin) };
    if query.split('&').any(|kv| kv == "render=md") {
        let theme = if query.split('&').any(|kv| kv == "theme=dark") { "dark" } else { "light" };
        let html = markdown::render(&String::from_utf8_lossy(&bytes));
        return respond(StatusCode::OK, "text/html; charset=utf-8", markdown::page(&html, theme, None).into_bytes(), origin);
    }
    let mime = mime_guess::from_path(rel).first_or_octet_stream();
    let mime = match mime.type_().as_str() {
        "text" => format!("{mime}; charset=utf-8"),
        _ => mime.to_string(),
    };
    respond(StatusCode::OK, &mime, bytes, origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_vendor_files_are_served() {
        assert_eq!(vendor_asset("__nd/vendor/mermaid/mermaid.min.js").as_deref(), Some("vendor/mermaid/mermaid.min.js"));
        assert_eq!(vendor_asset("__nd/vendor/katex/katex.min.js").as_deref(), Some("vendor/katex/katex.min.js"));
        for bad in ["__nd/vendor/mermaid/LICENSE", "__nd/vendor/mermaid/../editor-bundle.js", "__nd/vendor/mermaidmermaid.min.js", "__nd/vendor/editor-bundle.js"] {
            assert_eq!(vendor_asset(bad), None, "{bad}");
        }
    }

    #[test]
    fn html_responses_get_note_csp_without_ipc() {
        let resp = respond(StatusCode::OK, "text/html; charset=utf-8", b"<p>".to_vec(), None);
        let csp = resp.headers().get(header::CONTENT_SECURITY_POLICY).unwrap().to_str().unwrap();
        assert_eq!(csp, NOTE_CSP);
        assert!(!csp.contains("ipc"));
        for file in ["a.xhtml", "a.svg", "a.xml"] {
            let mime = mime_guess::from_path(file).first_or_octet_stream();
            let r = respond(StatusCode::OK, mime.essence_str(), vec![], None);
            assert_eq!(r.headers()[header::CONTENT_SECURITY_POLICY], NOTE_CSP, "{file}");
        }
        let plain = respond(StatusCode::OK, "image/png", vec![], None);
        assert!(plain.headers().get(header::CONTENT_SECURITY_POLICY).is_none());
    }

    #[test]
    fn media_comes_in_pieces_and_other_files_as_asked() {
        let dir = crate::fsutil::tests::temp_dir("media-range");
        let file = dir.join("a.mp4");
        std::fs::write(&file, vec![7u8; MEDIA_PIECE as usize + 100]).unwrap();
        let get = |mime: &str| serve_range(&file, Some("bytes=0-"), mime, None).unwrap();
        let media = get("video/mp4");
        assert_eq!(media.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(media.body().len() as u64, MEDIA_PIECE);
        assert_eq!(media.headers()[header::CONTENT_RANGE], format!("bytes 0-{}/{}", MEDIA_PIECE - 1, MEDIA_PIECE + 100).as_str());
        assert_eq!(get("application/pdf").body().len() as u64, MEDIA_PIECE + 100);
    }

    #[test]
    fn ranges() {
        use ByteRange::*;
        let p = |h: &str| parse_range(Some(h), 100);
        assert_eq!(parse_range(None, 100), Full);
        assert_eq!(p("bytes=0-9"), Part(0, 9));
        assert_eq!(p("bytes=90-"), Part(90, 99));
        assert_eq!(p("bytes=90-500"), Part(90, 99));
        assert_eq!(p("bytes=-10"), Part(90, 99));
        assert_eq!(p("bytes=-500"), Part(0, 99));
        assert_eq!(p("bytes=100-"), Unsatisfiable);
        assert_eq!(p("bytes=-0"), Unsatisfiable);
        for bad in ["bytes=9-0", "bytes=0-1,5-6", "bytes=-", "bytes=a-b", "bytes=+1-2", "items=0-1", "bytes=5"] {
            assert_eq!(p(bad), Full, "{bad}");
        }
        assert_eq!(parse_range(Some("bytes=0-0"), 0), Unsatisfiable);
    }

    #[test]
    fn range_responses_read_only_that_part() {
        let path = std::env::temp_dir().join(format!("notedeck-range-{}.pdf", std::process::id()));
        std::fs::write(&path, b"0123456789").unwrap();
        let shell = Some("tauri://localhost");
        let r = serve_range(&path, Some("bytes=2-4"), "application/pdf", shell).unwrap();
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(&r.body()[..], b"234");
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 2-4/10");
        assert_eq!(r.headers()[header::CONTENT_LENGTH], "3");
        assert_eq!(r.headers()[header::ACCEPT_RANGES], "bytes");
        assert!(r.headers().contains_key(header::ACCESS_CONTROL_EXPOSE_HEADERS));
        let r = serve_range(&path, Some("bytes=10-"), "application/pdf", None).unwrap();
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes */10");
        assert!(!r.headers().contains_key(header::ACCESS_CONTROL_EXPOSE_HEADERS));
        assert!(!r.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
        assert!(serve_range(&path, None, "application/pdf", shell).is_none());
        let html = serve_range(&path, Some("bytes=0-1"), "text/html; charset=utf-8", None).unwrap();
        assert_eq!(html.headers()[header::CONTENT_SECURITY_POLICY], NOTE_CSP);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn preflight_allows_ranges_for_the_shell_only() {
        let ok = preflight(allowed_origin(&req_with_origin(Some("tauri://localhost"))));
        assert_eq!(ok.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS], "Range");
        for blocked in [None, Some("null"), Some("https://evil.example")] {
            let r = preflight(allowed_origin(&req_with_origin(blocked)));
            assert!(!r.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
            assert!(!r.headers().contains_key(header::ACCESS_CONTROL_ALLOW_HEADERS));
        }
    }

    #[test]
    fn preview_store_keeps_staged_documents_until_loaded() {
        let st = PreviewStore::default();
        for i in 0..MAX_STAGED {
            st.set(format!("nd-{i}"), "x".into()).unwrap();
        }
        for i in 0..MAX_STAGED {
            assert!(st.get(&format!("nd-{i}")).is_some(), "document {i} was dropped before it was loaded");
        }
        assert_eq!(st.inner.lock().unwrap().docs.len(), MAX_PREVIEWS);
        // Bytes: a big document is accepted, and goes once it was loaded and a newer one arrives.
        let st = PreviewStore::default();
        st.set("big".into(), "x".repeat(MAX_PREVIEW_BYTES + 1)).unwrap();
        assert!(st.get("big").is_some());
        assert!(st.get("big").is_some(), "the newest document stays");
        st.set("next".into(), "x".into()).unwrap();
        assert!(st.get("big").is_none());
        assert!(st.set("huge".into(), "x".repeat(MAX_STAGED_BYTES + 1)).is_err());
    }

    #[test]
    fn preview_store_validates_tokens_and_evicts_oldest() {
        let st = PreviewStore::default();
        assert!(st.set("bad/token".into(), "x".into()).is_err());
        assert!(st.set(String::new(), "x".into()).is_err());
        for i in 0..MAX_STAGED + 3 {
            st.set(format!("nd-{i}"), format!("doc{i}")).unwrap();
        }
        assert!(st.get("nd-0").is_none());
        assert_eq!(st.get(&format!("nd-{}", MAX_STAGED + 2)).as_deref(), Some(&*format!("doc{}", MAX_STAGED + 2)));
        st.set("nd-5".into(), "new".into()).unwrap();
        assert_eq!(st.get("nd-5").as_deref(), Some("new"));
        st.remove("nd-5");
        assert!(st.get("nd-5").is_none());
    }

    #[test]
    fn doc_media_store_serves_only_listed_entries() {
        let st = DocMediaStore::default();
        let entries: HashSet<String> = ["word/media/a.png".to_string()].into();
        st.set("docx-1".into(), PathBuf::from("/x/a.docx"), entries.clone());
        assert_eq!(st.lookup("docx-1", "word/media/a.png"), Some(PathBuf::from("/x/a.docx")));
        assert!(st.lookup("docx-1", "word/document.xml").is_none());
        assert!(st.lookup("docx-2", "word/media/a.png").is_none());
        st.remove("docx-1");
        assert!(st.lookup("docx-1", "word/media/a.png").is_none());
        for i in 0..MAX_DOC_MEDIA + 2 {
            st.set(format!("t{i}"), PathBuf::from("/x"), entries.clone());
        }
        assert!(st.lookup("t0", "word/media/a.png").is_none());
        assert!(st.lookup(&format!("t{}", MAX_DOC_MEDIA + 1), "word/media/a.png").is_some());
    }

    fn req_with_origin(origin: Option<&str>) -> Request<Vec<u8>> {
        let mut b = Request::builder().uri("notefile://localhost/1/note.html");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Vec::new()).unwrap()
    }

    #[test]
    fn cors_allows_only_tauri_shell_origins() {
        assert_eq!(allowed_origin(&req_with_origin(Some("tauri://localhost"))), Some("tauri://localhost"));
        assert_eq!(allowed_origin(&req_with_origin(Some("http://tauri.localhost"))), Some("http://tauri.localhost"));
        assert_eq!(allowed_origin(&req_with_origin(Some("https://tauri.localhost"))), Some("https://tauri.localhost"));

        for blocked in [
            None,
            Some("null"),
            Some("*"),
            Some("notefile://localhost"),
            Some("http://notefile.localhost"),
            Some("https://evil.example"),
        ] {
            let resp = respond(StatusCode::OK, "text/plain", b"hi".to_vec(), allowed_origin(&req_with_origin(blocked)));
            assert!(resp.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none(), "origin {blocked:?} should not receive ACAO");
        }

        let resp = respond(
            StatusCode::OK,
            "text/plain",
            b"hi".to_vec(),
            allowed_origin(&req_with_origin(Some("tauri://localhost"))),
        );
        assert_eq!(
            resp.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
            "tauri://localhost"
        );
    }
}
