//! The web clipper: a small HTTP server on this computer that the browser extension in
//! `clipper/` saves pages through. Off until the user switches it on.
//!
//! Anything on this computer can reach the port, web pages included, so every request has to
//! name it as `127.0.0.1:<port>` (no DNS rebinding), may not come from a web page, and needs the
//! pairing code from `<config folder>/clipper.json` (never in a URL). Before the extension sends
//! the code it has the app prove that it knows it, so a program that took the port first gets
//! nothing. Only the NoteDeck that holds the app lock listens.

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};

use crate::applock::{self, AppLockState};
use crate::daily;
use crate::fsutil;
use crate::library;
use crate::state::{lock, to_rel, AppDirs, AppState, Loc};
use crate::tags;

const FILE: &str = "clipper.json";
/// The extension looks here, in this order (`clipper/connect.js`).
const PORTS: [u16; 5] = [47821, 47822, 47823, 47824, 47825];
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 5 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 8;
/// For the whole request, so a slow sender can't hold a connection open.
const REQUEST: Duration = Duration::from_secs(10);
const MAX_FOLDERS: usize = 5000;
const MAX_DEPTH: usize = 32;
const MAX_TAGS: usize = 30;

type R<T> = Result<T, String>;
/// Status and JSON body.
type Answer = (u16, Value);

// ------------------------------------------------------------------ pairing

#[derive(Clone, Default, Serialize, Deserialize)]
struct Pairing {
    enabled: bool,
    #[serde(default)]
    code: String,
}

/// A missing or damaged file means off.
fn read_pairing(config_dir: &Path) -> Pairing {
    fsutil::read_opt(&config_dir.join(FILE))
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice::<Pairing>(&b).ok())
        .filter(|p| p.code.len() == 64 || !p.enabled)
        .unwrap_or_default()
}

/// Written so that no other user can read the code, not even for a moment.
fn write_pairing(config_dir: &Path, pairing: &Pairing) -> R<()> {
    let file = config_dir.join(FILE);
    let tmp = config_dir.join(format!("{FILE}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let bytes = serde_json::to_vec(pairing).map_err(|e| e.to_string())?;
    fs::create_dir_all(config_dir).map_err(|e| e.to_string())?;
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&tmp).and_then(|mut f| f.write_all(&bytes)).and_then(|_| fs::rename(&tmp, &file));
    written.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", file.display())
    })
}

/// 256 bits from the system (each v4 UUID has 122).
fn new_code() -> String {
    let mut hash = Sha256::new();
    for _ in 0..3 {
        hash.update(uuid::Uuid::new_v4().as_bytes());
    }
    hex(&hash.finalize())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// HMAC-SHA256 for a key of at most one block.
fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let pad = |x: u8| {
        let mut block = [x; 64];
        block.iter_mut().zip(key).for_each(|(b, k)| *b ^= k);
        block
    };
    let inner = Sha256::new().chain_update(pad(0x36)).chain_update(message).finalize();
    Sha256::new().chain_update(pad(0x5c)).chain_update(inner).finalize().into()
}

/// Shows that this program knows the code, for the port the extension asked on.
fn proof(code: &str, port: u16, nonce: &str) -> String {
    hex(&hmac(code.as_bytes(), format!("notedeck-clipper:{port}:{nonce}").as_bytes()))
}

// ------------------------------------------------------------------ listening

struct Listening {
    stop: Arc<AtomicBool>,
    addr: SocketAddr,
}

static LISTENING: Mutex<Option<Listening>> = Mutex::new(None);

/// Keep the server open exactly while it is wanted. Called once from `setup`.
pub fn start(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || loop {
        tend(&app);
        std::thread::sleep(Duration::from_secs(3));
    });
}

/// Open or close the server as the settings say.
fn tend(app: &AppHandle) {
    let Ok(dirs) = AppDirs::of(app) else { return };
    let mut listening = lock(&LISTENING);
    let wanted = crate::desktop::holds_app_lock(app) && read_pairing(&dirs.config).enabled;
    match (wanted, listening.is_some()) {
        (true, false) => {
            let app = app.clone();
            let api = move |call: &Call| api(&app.state::<AppState>(), &app.state::<AppLockState>(), call);
            match PORTS.iter().find_map(|&port| serve_on(port, dirs.config.clone(), api.clone()).ok()) {
                Some(l) => *listening = Some(l),
                None => eprintln!("clipper: no free port from {} to {}", PORTS[0], PORTS[PORTS.len() - 1]),
            }
        }
        (false, true) => {
            if let Some(l) = listening.take() {
                l.close();
            }
        }
        _ => {}
    }
}

impl Listening {
    fn close(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1)); // wakes `accept`
    }
}

/// An authenticated request.
struct Call<'a> {
    method: &'a str,
    path: &'a str,
    body: &'a [u8],
}

fn serve_on(port: u16, config_dir: PathBuf, api: impl Fn(&Call) -> Answer + Send + Sync + 'static) -> R<Listening> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let (stopped, shared) = (stop.clone(), Arc::new((config_dir, api)));
    std::thread::spawn(move || {
        let busy = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            if stopped.load(Ordering::SeqCst) {
                return;
            }
            let Ok(stream) = stream else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            if busy.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                continue; // closes it
            }
            busy.fetch_add(1, Ordering::SeqCst);
            let (shared, busy) = (shared.clone(), busy.clone());
            std::thread::spawn(move || {
                // A panic must not leave the slot taken.
                let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    serve(stream, addr.port(), &shared.0, &shared.1)
                }));
                if done.is_err() {
                    eprintln!("clipper: a request failed");
                }
                busy.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Ok(Listening { stop, addr })
}

// ------------------------------------------------------------------ HTTP

struct Head {
    method: String,
    path: String,
    /// Names in lower case.
    headers: Vec<(String, String)>,
}

impl Head {
    /// The value of a header that was sent exactly once. `Err` when it was repeated.
    fn one(&self, name: &str) -> Result<Option<&str>, ()> {
        let mut all = self.headers.iter().filter(|(n, _)| n == name);
        let first = all.next().map(|(_, v)| v.as_str());
        if all.next().is_some() {
            return Err(());
        }
        Ok(first)
    }
}

fn parse_head(head: &[u8]) -> Option<Head> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path, version) = (first.next()?, first.next()?, first.next()?);
    if first.next().is_some() || !version.starts_with("HTTP/1.") || !path.starts_with('/') {
        return None;
    }
    let mut headers = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':')?;
        if name.is_empty() || name.contains(char::is_whitespace) || value.contains(['\r', '\n', '\0']) {
            return None;
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
    Some(Head { method: method.into(), path: path.into(), headers })
}

/// One `read` that ends when the time for the request is up.
fn read_some(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> std::io::Result<usize> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    stream.set_read_timeout(Some(left))?;
    stream.read(buf)
}

/// Only the extension's own pages: `chrome-extension://<id>` or `moz-extension://<id>`.
fn extension_origin(origin: &str) -> bool {
    ["chrome-extension://", "moz-extension://"].iter().any(|scheme| {
        origin.strip_prefix(scheme).is_some_and(|id| {
            !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    })
}

fn failed(status: u16, message: &str) -> Answer {
    (status, json!({ "error": message }))
}

fn serve(mut stream: TcpStream, port: u16, config_dir: &Path, api: &dyn Fn(&Call) -> Answer) -> std::io::Result<()> {
    let deadline = Instant::now() + REQUEST;
    stream.set_write_timeout(Some(REQUEST))?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let end = loop {
        let found = data.windows(4).position(|w| w == b"\r\n\r\n");
        if found.unwrap_or(data.len()) > MAX_HEAD {
            return reply(&mut stream, failed(431, "The request headers are too large."), "");
        }
        if let Some(at) = found {
            break at;
        }
        match read_some(&mut stream, &mut chunk, deadline)? {
            0 => return Ok(()),
            n => data.extend_from_slice(&chunk[..n]),
        }
    };
    let mut body = data.split_off(end + 4);
    let Some(head) = parse_head(&data[..end]) else {
        return reply(&mut stream, failed(400, "Not a request NoteDeck understands."), "");
    };

    if head.one("host") != Ok(Some(format!("127.0.0.1:{port}").as_str())) {
        return reply(&mut stream, failed(403, "Wrong host."), "");
    }
    // No origin at all: browsers leave it out of some of an extension's own requests.
    let origin = match head.one("origin") {
        Ok(None) => "",
        Ok(Some(o)) if extension_origin(o) => o,
        _ => return reply(&mut stream, failed(403, "Web pages can't use the clipper."), ""),
    };
    let mut cors = String::new();
    if !origin.is_empty() {
        cors = format!("Access-Control-Allow-Origin: {origin}\r\n");
    }
    if head.method == "OPTIONS" {
        if origin.is_empty() {
            return reply(&mut stream, failed(403, "Web pages can't use the clipper."), "");
        }
        cors.push_str("Access-Control-Allow-Methods: GET, POST\r\n");
        cors.push_str("Access-Control-Allow-Headers: authorization, content-type, x-notedeck-nonce\r\n");
        cors.push_str("Access-Control-Max-Age: 600\r\n");
        if head.one("access-control-request-private-network") == Ok(Some("true")) {
            cors.push_str("Access-Control-Allow-Private-Network: true\r\n");
        }
        return reply(&mut stream, (204, Value::Null), &cors);
    }

    let pairing = read_pairing(config_dir);
    if !pairing.enabled {
        return reply(&mut stream, failed(403, "The web clipper is off."), &cors);
    }
    if head.method == "GET" && head.path == "/ping" {
        let mut answer = json!({ "app": "NoteDeck" });
        if let Ok(Some(nonce)) = head.one("x-notedeck-nonce") {
            if (16..=64).contains(&nonce.len()) && nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
                answer["proof"] = proof(&pairing.code, port, nonce).into();
            }
        }
        return reply(&mut stream, (200, answer), &cors);
    }
    let sent = head.one("authorization").ok().flatten().and_then(|a| a.strip_prefix("Bearer "));
    if !sent.is_some_and(|s| applock::constant_time_eq(s.as_bytes(), pairing.code.as_bytes())) {
        return reply(&mut stream, failed(401, "Not paired. Copy the pairing code from NoteDeck, Settings, Web clipper."), &cors);
    }

    if head.headers.iter().any(|(n, _)| n == "transfer-encoding") {
        return reply(&mut stream, failed(400, "Send the length of the request."), &cors);
    }
    let length = match head.one("content-length") {
        Ok(None) => 0,
        Ok(Some(v)) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => v.parse::<usize>().unwrap_or(usize::MAX),
        _ => return reply(&mut stream, failed(400, "The length of the request is wrong."), &cors),
    };
    if length > MAX_BODY {
        return reply(&mut stream, failed(413, "This page is too large to clip (more than 5 MB)."), &cors);
    }
    if head.method == "POST" && !head.one("content-type").ok().flatten().is_some_and(|t| t.starts_with("application/json")) {
        return reply(&mut stream, failed(415, "Send the clip as JSON."), &cors);
    }
    body.truncate(length);
    while body.len() < length {
        let want = chunk.len().min(length - body.len());
        match read_some(&mut stream, &mut chunk[..want], deadline)? {
            0 => return Ok(()),
            n => body.extend_from_slice(&chunk[..n]),
        }
    }
    let answer = api(&Call { method: &head.method, path: &head.path, body: &body });
    reply(&mut stream, answer, &cors)
}

fn reply(stream: &mut TcpStream, (status, body): Answer, extra: &str) -> std::io::Result<()> {
    let body = if body.is_null() { String::new() } else { body.to_string() };
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        _ => "Error",
    };
    let out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nVary: Origin\r\nConnection: close\r\n{extra}\r\n{body}",
        body.len()
    );
    stream.write_all(out.as_bytes())?;
    stream.shutdown(Shutdown::Write)?;
    // Closing with unread bytes would reset the connection before the answer is read.
    let deadline = Instant::now() + Duration::from_secs(2);
    let (mut sink, mut taken) = ([0u8; 8192], 0);
    while taken <= MAX_BODY * 2 {
        match read_some(stream, &mut sink, deadline) {
            Ok(n) if n > 0 => taken += n,
            _ => break,
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ what the extension can do

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clip {
    library: u32,
    /// `/`-separated in the library; "" is its top folder.
    folder: String,
    title: String,
    url: String,
    #[serde(default)]
    tags: Vec<String>,
    markdown: String,
}

fn api(state: &AppState, app_lock: &AppLockState, call: &Call) -> Answer {
    let known = matches!((call.method, call.path), ("GET", "/folders") | ("POST", "/clip"));
    if !known {
        return failed(404, "NoteDeck doesn't know this request. Update NoteDeck or the extension.");
    }
    if applock::status(app_lock).locked {
        return failed(423, "NoteDeck is locked. Unlock it, then try again.");
    }
    if call.path == "/folders" {
        return (200, folders(state));
    }
    let Ok(clip) = serde_json::from_slice::<Clip>(call.body) else {
        return failed(400, "The clip is damaged.");
    };
    match save(state, &clip) {
        Ok(done) => (200, done),
        Err(e) => failed(400, &e),
    }
}

/// The libraries on this computer and their folders.
fn folders(state: &AppState) -> Value {
    let mut left = MAX_FOLDERS;
    let libraries: Vec<Value> = state
        .roots()
        .into_iter()
        .filter_map(|root| {
            let dir = state.root_path(root.id).ok().filter(|d| d.is_dir())?;
            let mut found = vec![String::new()];
            walk(&dir, "", 0, &mut left, &mut found);
            Some(json!({ "id": root.id, "name": root.name, "folders": found }))
        })
        .collect();
    json!({ "libraries": libraries })
}

/// Links are not followed: what they lead to may be anywhere.
fn walk(dir: &Path, rel: &str, depth: usize, left: &mut usize, found: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !library::is_ignored_dir(n))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    for name in names {
        if *left == 0 || depth >= MAX_DEPTH {
            return;
        }
        *left -= 1;
        let path = daily::join(rel, &name);
        found.push(path.clone());
        walk(&dir.join(&name), &path, depth + 1, left, found);
    }
}

/// Characters that don't show, or turn the text around them.
fn unseen(c: char) -> bool {
    matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}')
}

/// One line of plain text.
fn one_line(text: &str) -> String {
    let shown: String = text.chars().filter(|c| !unseen(*c)).map(|c| if c.is_control() { ' ' } else { c }).collect();
    shown.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The file name (without `.md`) for a note called `title`, fit for every system.
fn file_stem(title: &str) -> String {
    let plain: String = title
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '^' | '[' | ']') { ' ' } else { c })
        .collect();
    let mut stem = String::new();
    for c in one_line(&plain).chars().take(100) {
        if stem.len() + c.len_utf8() > 180 {
            break;
        }
        stem.push(c);
    }
    let stem = stem.trim_start_matches(['.', '~', '$', ' ']).trim_end_matches(['.', ' ']);
    if stem.is_empty() {
        "Untitled clip".into()
    } else if library::refused_by_windows(&format!("{stem}.md")) {
        format!("Clip {stem}") // a device name of Windows, where the folder may be opened too
    } else {
        stem.to_string()
    }
}

/// The note as text. JSON strings are also YAML strings, so no value can end the front matter.
fn note_text(title: &str, url: &str, tags: &[String], clipped: &str, markdown: &str) -> String {
    let quote = |s: &str| Value::from(s).to_string();
    let mut text = format!("---\ntitle: {}\nsource: {}\nclipped: {clipped}\n", quote(title), quote(url));
    if !tags.is_empty() {
        text.push_str("tags:\n");
        for tag in tags {
            text.push_str(&format!("  - {}\n", quote(tag)));
        }
    }
    let body = markdown.replace("\r\n", "\n").replace('\0', "");
    format!("{text}---\n\n{}\n", body.trim_matches('\n'))
}

fn save(state: &AppState, clip: &Clip) -> R<Value> {
    let root = state.roots().into_iter().find(|r| r.id == clip.library).ok_or("That folder is no longer open in NoteDeck.")?;
    let dir = state.root_path(root.id)?;
    if !dir.is_dir() {
        return Err("The folder is missing.".into());
    }
    let folder = clip.folder.trim_matches('/');
    let allowed = |rel: &str| rel.is_empty() || rel.split('/').all(|p| !p.is_empty() && !p.contains('\\') && !library::is_ignored_dir(p));
    let refused = "Notes can't be saved in that folder.";
    if !allowed(folder) {
        return Err(refused.into());
    }
    let target = state.resolve(root.id, folder)?;
    if !target.is_dir() {
        return Err("That folder no longer exists.".into());
    }
    // Again for where a link leads.
    if !to_rel(&dir, &target).is_some_and(|rel| allowed(&rel)) {
        return Err(refused.into());
    }
    let url = clip.url.as_str();
    let web = url.starts_with("https://") || url.starts_with("http://");
    if !web || url.len() > 4096 || url.chars().any(|c| c.is_control() || c.is_whitespace() || unseen(c)) {
        return Err("Only web pages (http and https) can be clipped.".into());
    }
    let mut title: String = one_line(&clip.title).chars().take(300).collect();
    if title.is_empty() {
        title = "Untitled clip".into();
    }
    let mut names: Vec<String> = Vec::new();
    for raw in clip.tags.iter().filter(|t| !t.trim().is_empty()) {
        let name = tags::valid_name(raw)?;
        if !names.iter().any(|n| n.to_lowercase() == name.to_lowercase()) {
            names.push(name);
        }
    }
    if names.len() > MAX_TAGS {
        return Err(format!("Use at most {MAX_TAGS} tags."));
    }
    let clipped = chrono::Local::now().format("%Y-%m-%dT%H:%M").to_string();
    let text = note_text(&title, url, &names, &clipped, &clip.markdown);
    let stem = file_stem(&title);
    let loc = Loc::Local(dir);
    for n in 1..1000 {
        let name = if n == 1 { format!("{stem}.md") } else { format!("{stem} ({n}).md") };
        let rel = daily::join(folder, &name);
        if daily::create_new(&loc, &rel, text.as_bytes())? {
            return Ok(json!({ "library": root.name, "path": rel }));
        }
    }
    Err("There are too many notes with this title.".into())
}

// ------------------------------------------------------------------ the settings page

#[derive(Serialize)]
pub struct ClipperStatus {
    enabled: bool,
    /// The pairing code; empty while off or locked.
    code: String,
    /// The port this NoteDeck listens on.
    port: Option<u16>,
}

fn status(app: &AppHandle) -> R<ClipperStatus> {
    let pairing = read_pairing(&AppDirs::of(app)?.config);
    let locked = applock::status(&app.state::<AppLockState>()).locked;
    Ok(ClipperStatus {
        enabled: pairing.enabled,
        code: if pairing.enabled && !locked { pairing.code } else { String::new() },
        port: lock(&LISTENING).as_ref().map(|l| l.addr.port()),
    })
}

/// Save what the user chose. Switching off and asking for a new code both revoke the old one.
fn change(app: &AppHandle, enabled: bool) -> R<ClipperStatus> {
    if applock::status(&app.state::<AppLockState>()).locked {
        return Err("Unlock NoteDeck first.".into());
    }
    let code = if enabled { new_code() } else { String::new() };
    write_pairing(&AppDirs::of(app)?.config, &Pairing { enabled, code })?;
    tend(app);
    status(app)
}

#[tauri::command]
pub fn clipper_status(app: AppHandle) -> R<ClipperStatus> {
    status(&app)
}

#[tauri::command]
pub fn clipper_set(app: AppHandle, enabled: bool) -> R<ClipperStatus> {
    change(&app, enabled)
}

#[tauri::command]
pub fn clipper_new_code(app: AppHandle) -> R<ClipperStatus> {
    change(&app, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;

    struct Server {
        dir: PathBuf,
        lib: PathBuf,
        app_lock: AppLockState,
        listening: Listening,
        code: String,
    }

    impl Server {
        fn new(tag: &str) -> Server {
            let dir = temp_dir(tag);
            let lib = dir.join("lib");
            fs::create_dir_all(lib.join("Web/Deep")).unwrap();
            fs::create_dir_all(lib.join(".notedeck")).unwrap();
            fs::create_dir_all(lib.join("node_modules/x")).unwrap();
            let state = AppState::for_test(&dir, &[&lib]);
            let app_lock = AppLockState::load(&dir);
            let code = new_code();
            write_pairing(&dir, &Pairing { enabled: true, code: code.clone() }).unwrap();
            let held = app_lock.clone();
            let listening = serve_on(0, dir.clone(), move |c| api(&state, &held, c)).unwrap();
            Server { dir, lib, app_lock, listening, code }
        }

        fn port(&self) -> u16 {
            self.listening.addr.port()
        }

        /// The whole answer to the bytes of a request.
        fn raw(&self, request: &[u8]) -> (u16, String) {
            let mut s = TcpStream::connect(self.listening.addr).unwrap();
            let _ = s.write_all(request);
            let mut back = Vec::new();
            let _ = s.read_to_end(&mut back);
            let text = String::from_utf8_lossy(&back).into_owned();
            (text.get(9..12).and_then(|s| s.parse().ok()).unwrap_or(0), text)
        }

        fn send(&self, method: &str, path: &str, headers: &[&str], body: &str) -> (u16, String) {
            let mut text = format!("{method} {path} HTTP/1.1\r\n");
            if !headers.iter().any(|h| h.starts_with("Host:")) {
                text.push_str(&format!("Host: 127.0.0.1:{}\r\n", self.port()));
            }
            for h in headers {
                text.push_str(&format!("{h}\r\n"));
            }
            text.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
            self.raw(text.as_bytes())
        }

        fn auth(&self) -> String {
            format!("Authorization: Bearer {}", self.code)
        }

        fn clip(&self, value: Value) -> (u16, String) {
            self.send("POST", "/clip", &[&self.auth(), "Content-Type: application/json"], &value.to_string())
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.listening.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(self.listening.addr);
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn a_clip(title: &str) -> Value {
        json!({ "library": 1, "folder": "Web", "title": title, "url": "https://example.com/a", "tags": [], "markdown": "Body" })
    }

    fn body_of(answer: &str) -> Value {
        serde_json::from_str(answer.split("\r\n\r\n").nth(1).unwrap()).unwrap()
    }

    #[test]
    fn needs_the_code_and_says_little_without_it() {
        let s = Server::new("clip-auth");
        let (status, text) = s.send("GET", "/ping", &[], "");
        assert_eq!((status, body_of(&text)), (200, json!({ "app": "NoteDeck" })));
        for headers in [vec![], vec!["Authorization: Bearer wrong".to_string()], vec![format!("Authorization: {}", s.code)]] {
            let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
            for path in ["/folders", "/nothing", &format!("/folders?code={}", s.code)] {
                assert_eq!(s.send("GET", path, &headers, "").0, 401, "{path}");
            }
        }
        assert_eq!(s.send("GET", "/folders", &[&s.auth(), &s.auth()], "").0, 401, "sent twice");
        assert_eq!(s.send("GET", "/nothing", &[&s.auth()], "").0, 404);
        let (status, text) = s.send("GET", "/folders", &[&s.auth()], "");
        assert_eq!(status, 200);
        assert_eq!(body_of(&text), json!({ "libraries": [{ "id": 1, "name": "1", "folders": ["", "Web", "Web/Deep"] }] }));
    }

    #[test]
    fn proves_it_knows_the_code_for_this_port() {
        // The same numbers as `clipper/test/connect.test.js`.
        let code = "ab".repeat(32);
        assert_eq!(proof(&code, 47821, "00112233445566778899aabbccddeeff"), "d837304c35debe92eda09e844125ac20daf95e1686c5b62eeecbf428f7fe99e5");
        let s = Server::new("clip-proof");
        let (_, text) = s.send("GET", "/ping", &["X-NoteDeck-Nonce: 0123456789abcdef"], "");
        assert_eq!(body_of(&text)["proof"], proof(&s.code, s.port(), "0123456789abcdef"));
        assert!(!text.contains(&s.code));
    }

    #[test]
    fn web_pages_and_other_hosts_are_refused() {
        let s = Server::new("clip-origin");
        let port = s.port();
        for host in ["Host: evil.example".to_string(), format!("Host: localhost:{port}"), "Host: 127.0.0.1".into(), format!("Host: evil.example:{port}")] {
            assert_eq!(s.send("GET", "/folders", &[&host, &s.auth()], "").0, 403, "{host}");
        }
        assert_eq!(s.raw(format!("GET /ping HTTP/1.1\r\n{}\r\n\r\n", s.auth()).as_bytes()).0, 403, "no host");
        for origin in ["https://evil.example", "null", "http://127.0.0.1", "chrome-extension://", "chrome-extension://a/b", "file://"] {
            let origin = format!("Origin: {origin}");
            for method in ["GET", "OPTIONS"] {
                let (status, text) = s.send(method, "/folders", &[&origin, &s.auth()], "");
                assert_eq!(status, 403, "{origin}");
                assert!(!text.contains("Access-Control-Allow-Origin"), "{origin}");
            }
        }
        for origin in ["chrome-extension://abcdefghijklmnop", "moz-extension://1b2c3d4e-0000-1111-2222-333344445555"] {
            let (status, text) = s.send("GET", "/folders", &[&format!("Origin: {origin}"), &s.auth()], "");
            assert_eq!(status, 200);
            assert!(text.contains(&format!("Access-Control-Allow-Origin: {origin}\r\n")));
        }
    }

    #[test]
    fn answers_preflights() {
        let s = Server::new("clip-options");
        let origin = "Origin: chrome-extension://abc";
        let (status, text) = s.send("OPTIONS", "/clip", &[origin, "Access-Control-Request-Private-Network: true"], "");
        assert_eq!(status, 204);
        for part in ["Access-Control-Allow-Origin: chrome-extension://abc", "Access-Control-Allow-Private-Network: true", "Access-Control-Allow-Headers: authorization"] {
            assert!(text.contains(part), "{part}");
        }
        assert!(!s.send("OPTIONS", "/clip", &[origin], "").1.contains("Private-Network"));
        assert_eq!(s.send("OPTIONS", "/clip", &[], "").0, 403);
    }

    #[test]
    fn limits_and_bad_requests() {
        let s = Server::new("clip-limits");
        let host = format!("Host: 127.0.0.1:{}", s.port());
        assert_eq!(s.raw(format!("GET /ping HTTP/1.1\r\n{host}\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD)).as_bytes()).0, 431);
        let big = format!("POST /clip HTTP/1.1\r\n{host}\r\n{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", s.auth(), MAX_BODY + 1);
        assert_eq!(s.raw(big.as_bytes()).0, 413);
        for length in ["-1", "1e3", "abc", "99999999999999999999999"] {
            let text = format!("POST /clip HTTP/1.1\r\n{host}\r\n{}\r\nContent-Length: {length}\r\n\r\n", s.auth());
            assert!(matches!(s.raw(text.as_bytes()).0, 400 | 413), "{length}");
        }
        assert_eq!(s.send("POST", "/clip", &[&s.auth(), "Transfer-Encoding: chunked"], "").0, 400);
        assert_eq!(s.send("POST", "/clip", &[&s.auth(), "Content-Type: text/plain"], "{}").0, 415);
        for bad in ["", "{", "[]", "null", r#"{"library":1}"#] {
            assert_eq!(s.send("POST", "/clip", &[&s.auth(), "Content-Type: application/json"], bad).0, 400, "{bad}");
        }
        let mut extra = a_clip("x");
        extra["path"] = "x".into();
        assert_eq!(s.clip(extra).0, 400, "an unknown field");
        for junk in [&b"\r\n\r\n"[..], b"GET\r\n\r\n", b"\xff\xfe\r\n\r\n", b"GET / HTTP/1.1\r\nbroken\r\n\r\n"] {
            assert_eq!(s.raw(junk).0, 400);
        }
        // Still answering.
        assert_eq!(s.send("GET", "/ping", &[], "").0, 200);
    }

    #[test]
    fn cannot_write_outside_the_folders() {
        let s = Server::new("clip-traversal");
        for folder in ["..", "../..", "Web/../..", ".notedeck", "node_modules/x", "Web\\..", "C:/", "nope", "Web//Deep"] {
            let mut clip = a_clip("t");
            clip["folder"] = folder.into();
            assert_eq!(s.clip(clip).0, 400, "{folder}");
        }
        let mut clip = a_clip("t");
        clip["library"] = 9.into();
        assert_eq!(s.clip(clip).0, 400);
        for url in ["javascript:alert(1)", "file:///etc/passwd", "https://a\nb", ""] {
            let mut clip = a_clip("t");
            clip["url"] = url.into();
            assert_eq!(s.clip(clip).0, 400, "{url}");
        }
        let mut clip = a_clip("t");
        clip["tags"] = json!(["two words"]);
        assert_eq!(s.clip(clip).0, 400);
        assert_eq!(fs::read_dir(s.lib.join("Web")).unwrap().count(), 1, "nothing was written");
    }

    #[test]
    fn odd_titles_become_safe_names_and_nothing_is_replaced() {
        let s = Server::new("clip-names");
        fs::write(s.lib.join("Web/Same.md"), "mine").unwrap();
        for (title, path) in [
            ("../../evil", "Web/evil.md"),
            ("a/b\\c:d*e?f\"g<h>i|j", "Web/a b c d e f g h i j.md"),
            ("CON", "Web/Clip CON.md"),
            ("...", "Web/Untitled clip.md"),
            (".hidden.", "Web/hidden.md"),
            ("a\u{202e}b\nc", "Web/ab c.md"),
            ("Same", "Web/Same (2).md"),
            ("Same", "Web/Same (3).md"),
        ] {
            let (status, text) = s.clip(a_clip(title));
            assert_eq!((status, body_of(&text)["path"].as_str()), (200, Some(path)), "{title}");
            assert!(s.lib.join(path).is_file());
        }
        assert_eq!(fs::read_to_string(s.lib.join("Web/Same.md")).unwrap(), "mine");
        let (status, text) = s.clip(a_clip(&"\u{4e00}".repeat(500)));
        assert_eq!(status, 200, "{text}");
    }

    #[test]
    fn front_matter_keeps_every_value_as_it_is() {
        for title in ["007", "true", "null", "a: b # c", "\"quoted\" \\ back", "---", "[x]", "{y}", "- item", "2024-01-01", "'", "a\n---\nevil: 1"] {
            let title = one_line(title);
            let url = "https://example.com/?a=1&b=: #x";
            let text = note_text(&title, url, &["work/draft".into(), "yes".into()], "2026-12-29T10:00", "Body\r\n---\r\nmore");
            let (props, tags, body) = crate::indexer::parse_frontmatter(&text);
            assert_eq!(body.trim(), "Body\n---\nmore", "{title}");
            assert_eq!(tags, ["work/draft", "yes"], "{title}");
            let yaml = text.split("---\n").nth(1).unwrap();
            let doc = &yaml_rust2::YamlLoader::load_from_str(yaml).unwrap()[0];
            assert_eq!(doc["title"].as_str(), Some(title.as_str()));
            assert_eq!(doc["source"].as_str(), Some(url));
            assert_eq!(props.len(), 4, "{title}");
        }
    }

    #[test]
    fn a_locked_app_saves_and_lists_nothing() {
        let s = Server::new("clip-locked");
        applock::set_passcode(&s.app_lock, None, "1234".into(), None).unwrap();
        applock::lock(&s.app_lock);
        let (status, text) = s.send("GET", "/folders", &[&s.auth()], "");
        assert_eq!(status, 423);
        assert!(text.contains("locked") && !text.contains("Web"));
        assert_eq!(s.clip(a_clip("t")).0, 423);
        assert!(!s.lib.join("Web/t.md").exists());
    }

    #[test]
    fn a_new_code_or_switching_off_revokes_the_old_one() {
        let s = Server::new("clip-revoke");
        assert_eq!(s.send("GET", "/folders", &[&s.auth()], "").0, 200);
        let next = new_code();
        assert_ne!(next, s.code);
        assert_eq!(next.len(), 64);
        write_pairing(&s.dir, &Pairing { enabled: true, code: next }).unwrap();
        assert_eq!(s.send("GET", "/folders", &[&s.auth()], "").0, 401);
        write_pairing(&s.dir, &Pairing::default()).unwrap();
        assert_eq!(s.send("GET", "/folders", &[&s.auth()], "").0, 403);
        assert_eq!(s.send("GET", "/ping", &[], "").0, 403);
        fs::write(s.dir.join(FILE), r#"{"enabled":true,"code":""}"#).unwrap();
        assert_eq!(s.send("GET", "/folders", &["Authorization: Bearer "], "").0, 403, "an empty code is off");
    }
}
