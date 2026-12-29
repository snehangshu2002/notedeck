//! Text recognition for scanned PDFs, offline. The viewer draws a page to a PNG and this reads it,
//! with an installed Tesseract or else what Windows brings along.
//!
//! The PDF is never changed. What was read is kept in `<library>/.notedeck/ocr/<key>.json`, where
//! the key is a hash of the PDF's bytes: it follows the file through renames, moves and the trash,
//! outlasts the index, and no longer applies once the PDF's content changes. Text whose PDF has been
//! gone for `KEEP_UNUSED` days is removed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use notedeck_types::ocr::{OcrPage, OcrStatus, OcrWord};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::ipc::{InvokeBody, Request};
use tauri::{AppHandle, Manager};

use crate::commands::blocking;
use crate::state::{safe_join, AppState};
use crate::{db, fsutil, indexer, library, proc};

type R<T> = Result<T, String>;

const STORE: &str = ".notedeck/ocr";
/// Which texts had no PDF at the last full index, and since when (seconds since 1970).
const UNUSED: &str = "unused.json";
/// Long enough for a PDF to come back from the trash, a backup or another branch.
const KEEP_UNUSED: i64 = 90;
const MAX_FILE_BYTES: u64 = 300 * 1024 * 1024;
const MAX_PAGE: u32 = 10_000;
const MAX_PNG_BYTES: usize = 30 * 1024 * 1024;
const MAX_SIDE: u32 = 10_000;
const MAX_PIXELS: u64 = 12_000_000;
const MAX_WORDS: usize = 10_000;
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(120);

const NO_ENGINE: &str = if cfg!(windows) {
    "No text recognition is available. Install Tesseract (for example with “winget install UB-Mannheim.TesseractOCR”), or add a language with text recognition in the Windows language settings."
} else if cfg!(target_os = "macos") {
    "No text recognition is available. Install Tesseract (for example with “brew install tesseract”) and try again."
} else {
    "No text recognition is available. Install Tesseract (for example “sudo apt install tesseract-ocr”) and try again."
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ engines

#[derive(Clone, Debug, PartialEq)]
enum Engine {
    Tesseract { exe: PathBuf, languages: Vec<String> },
    Windows { languages: Vec<String>, preferred: String },
}

impl Engine {
    fn name(&self) -> &'static str {
        match self {
            Engine::Tesseract { .. } => "Tesseract",
            Engine::Windows { .. } => "Windows",
        }
    }

    fn languages(&self) -> &[String] {
        match self {
            Engine::Tesseract { languages, .. } | Engine::Windows { languages, .. } => languages,
        }
    }

    fn default_language(&self) -> String {
        let all = self.languages();
        let preferred = match self {
            Engine::Tesseract { .. } => "eng",
            Engine::Windows { preferred, .. } => preferred,
        };
        let found = all.iter().find(|l| *l == preferred).or_else(|| all.first());
        found.cloned().unwrap_or_default()
    }

    /// `wanted` if the engine has it, its own default for "".
    fn language(&self, wanted: &str) -> R<String> {
        if wanted.is_empty() {
            return Ok(self.default_language());
        }
        let found = self.languages().iter().find(|l| *l == wanted);
        found.cloned().ok_or_else(|| "That language is not installed for text recognition".into())
    }
}

/// Tesseract when it is there and has a language, else Windows.
fn pick_engine(tesseract: Option<(PathBuf, Vec<String>)>, windows: Vec<String>, preferred: String) -> Option<Engine> {
    match tesseract {
        Some((exe, languages)) if !languages.is_empty() => Some(Engine::Tesseract { exe, languages }),
        _ => (!windows.is_empty()).then_some(Engine::Windows { languages: windows, preferred }),
    }
}

fn find_in(folders: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    let name = if cfg!(windows) { "tesseract.exe" } else { "tesseract" };
    // Only full folders: a program in whatever folder is current must not be run.
    folders.filter(|f| f.is_absolute()).map(|f| f.join(name)).find(|p| p.is_file())
}

fn find_tesseract() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut folders: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if cfg!(windows) {
        for (var, sub) in [("ProgramFiles", ""), ("ProgramFiles(x86)", ""), ("LOCALAPPDATA", "Programs"), ("LOCALAPPDATA", "")] {
            if let Some(base) = std::env::var_os(var) {
                folders.push(PathBuf::from(base).join(sub).join("Tesseract-OCR"));
            }
        }
    } else {
        folders.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/opt/local/bin"].map(PathBuf::from));
    }
    find_in(folders.into_iter())
}

/// The names in the output of `tesseract --list-langs` (the first line is a heading).
fn parse_languages(out: &str) -> Vec<String> {
    let name = |l: &&str| {
        !l.is_empty()
            && !l.starts_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/'))
            // Not languages: script detection and equations.
            && !matches!(*l, "osd" | "equ")
    };
    out.lines().map(str::trim).filter(name).map(String::from).collect()
}

/// Run a program to its end, with a time limit and only so much output.
fn run(mut cmd: std::process::Command, timeout: Duration) -> R<String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(unix)]
    crate::pdftext::confine(&mut cmd, 4 << 30, Some(64 << 20));
    let mut child = cmd.spawn().map_err(|e| format!("Tesseract did not start: {e}"))?;
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(s) = stdout {
            let _ = s.take(MAX_OUTPUT).read_to_end(&mut out);
        }
        out
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() <= timeout => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Text recognition took too long".into());
            }
        }
    };
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        return Err("Tesseract could not read the page".into());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn tesseract() -> Option<(PathBuf, Vec<String>)> {
    let exe = find_tesseract()?;
    let mut cmd = proc::command(&exe);
    cmd.arg("--list-langs");
    let languages = parse_languages(&run(cmd, Duration::from_secs(20)).ok()?);
    Some((exe, languages))
}

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

/// Look again: the user may have installed something meanwhile.
fn detect() -> Option<Engine> {
    let found = tesseract();
    let (windows, preferred) = if found.as_ref().is_some_and(|(_, l)| !l.is_empty()) { Default::default() } else { windows_ocr::languages() };
    let engine = pick_engine(found, windows, preferred);
    *lock(&ENGINE) = engine.clone();
    engine
}

/// The engine found before, unless Tesseract has been installed since.
fn engine() -> Option<Engine> {
    let known = lock(&ENGINE).clone();
    match known {
        Some(e @ Engine::Tesseract { .. }) => Some(e),
        Some(e) if find_tesseract().is_none() => Some(e),
        _ => detect(),
    }
}

/// Tesseract's TSV, for an image of `width` x `height` pixels. Words are rows of level 5.
fn parse_tsv(tsv: &str, width: u32, height: u32) -> Vec<Vec<OcrWord>> {
    let mut lines: Vec<Vec<OcrWord>> = Vec::new();
    let mut last: Option<[u32; 4]> = None;
    let mut words = 0;
    for row in tsv.lines().skip(1) {
        let f: Vec<&str> = row.splitn(12, '\t').collect();
        if f.len() != 12 || f[0] != "5" || words >= MAX_WORDS {
            continue;
        }
        let n = |i: usize| f[i].trim().parse::<f32>().unwrap_or(-1.0);
        let text = f[11].trim();
        let (x, y, w, h) = (n(6), n(7), n(8), n(9));
        if text.is_empty() || n(10) < 0.0 || x < 0.0 || y < 0.0 || w <= 0.0 || h <= 0.0 {
            continue;
        }
        let at = [1, 2, 3, 4].map(|i| f[i].parse().unwrap_or(0));
        if last != Some(at) {
            lines.push(Vec::new());
            last = Some(at);
        }
        lines.last_mut().unwrap().push(word(text, [x, y, w, h], width, height));
        words += 1;
    }
    lines
}

/// A word of pixel box `[x, y, w, h]` as fractions of the image.
fn word(text: &str, [x, y, w, h]: [f32; 4], width: u32, height: u32) -> OcrWord {
    let part = |v: f32, of: u32| (v / of.max(1) as f32).clamp(0.0, 1.0);
    let t = text.chars().filter(|c| !c.is_control()).take(200).collect();
    OcrWord { t, x: part(x, width), y: part(y, height), w: part(w, width), h: part(h, height) }
}

/// Width and height from the header of a PNG, when it is one and not too big.
fn png_size(png: &[u8]) -> R<(u32, u32)> {
    if png.len() > MAX_PNG_BYTES {
        return Err("The page picture is too large".into());
    }
    if png.len() < 33 || !png.starts_with(b"\x89PNG\r\n\x1a\n") || &png[12..16] != b"IHDR" {
        return Err("The page picture is not a PNG".into());
    }
    let at = |i: usize| u32::from_be_bytes([png[i], png[i + 1], png[i + 2], png[i + 3]]);
    let (w, h) = (at(16), at(20));
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err("The page picture is too large".into());
    }
    Ok((w, h))
}

/// The lines of words on one page picture.
fn recognize(engine: &Engine, png: &[u8], language: &str, cache: &Path) -> R<Vec<Vec<OcrWord>>> {
    let (width, height) = png_size(png)?;
    match engine {
        Engine::Tesseract { exe, .. } => {
            let dir = cache.join("ocr");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let image = dir.join(format!("{}.png", uuid::Uuid::new_v4()));
            std::fs::write(&image, png).map_err(|e| e.to_string())?;
            let mut cmd = proc::command(exe);
            cmd.arg(proc::plain_path(&image)).args(["stdout", "-l", language, "--dpi", "200", "tsv"]);
            let out = run(cmd, TIMEOUT);
            let _ = std::fs::remove_file(&image);
            Ok(parse_tsv(&out?, width, height))
        }
        Engine::Windows { .. } => windows_ocr::recognize(png, language, width, height),
    }
}

#[cfg(windows)]
mod windows_ocr {
    use super::{word, OcrWord, MAX_WORDS, R};
    use windows::core::HSTRING;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::BitmapDecoder;
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

    /// The installed recognition languages, and the one of the user's settings.
    pub fn languages() -> (Vec<String>, String) {
        let all = || -> windows::core::Result<Vec<String>> {
            let mut out = Vec::new();
            for l in OcrEngine::AvailableRecognizerLanguages()? {
                out.push(l.LanguageTag()?.to_string());
            }
            Ok(out)
        };
        let own = OcrEngine::TryCreateFromUserProfileLanguages().and_then(|e| e.RecognizerLanguage()).and_then(|l| l.LanguageTag());
        (all().unwrap_or_default(), own.map(|t| t.to_string()).unwrap_or_default())
    }

    pub fn recognize(png: &[u8], language: &str, width: u32, height: u32) -> R<Vec<Vec<OcrWord>>> {
        let max = OcrEngine::MaxImageDimension().map_err(said)?;
        if width.max(height) > max {
            return Err("The page is too large for text recognition".into());
        }
        read(png, language, width, height).map_err(said)
    }

    fn said(e: windows::core::Error) -> String {
        format!("Windows could not read the page: {}", e.message())
    }

    fn read(png: &[u8], language: &str, width: u32, height: u32) -> windows::core::Result<Vec<Vec<OcrWord>>> {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(png)?;
        writer.StoreAsync()?.get()?;
        writer.DetachStream()?;
        stream.Seek(0)?;
        let bitmap = BitmapDecoder::CreateAsync(&stream)?.get()?.GetSoftwareBitmapAsync()?.get()?;
        let engine = OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(language))?)?;
        let result = engine.RecognizeAsync(&bitmap)?.get()?;
        let mut lines = Vec::new();
        let mut words = 0;
        for line in result.Lines()? {
            let mut out = Vec::new();
            for w in line.Words()? {
                if words >= MAX_WORDS {
                    break;
                }
                let r = w.BoundingRect()?;
                out.push(word(&w.Text()?.to_string(), [r.X, r.Y, r.Width, r.Height], width, height));
                words += 1;
            }
            if !out.is_empty() {
                lines.push(out);
            }
        }
        Ok(lines)
    }
}

#[cfg(not(windows))]
mod windows_ocr {
    use super::{OcrWord, NO_ENGINE, R};

    pub fn languages() -> (Vec<String>, String) {
        Default::default()
    }

    pub fn recognize(_: &[u8], _: &str, _: u32, _: u32) -> R<Vec<Vec<OcrWord>>> {
        Err(NO_ENGINE.into())
    }
}

// ------------------------------------------------------------------ the store

#[derive(Serialize, Deserialize, Default)]
struct Stored {
    /// Where the PDF was when its last page was read: only to tell the files apart.
    path: String,
    pages: BTreeMap<u32, OcrPage>,
}

/// Hash of a PDF's bytes. Remembered while the file's time and size stay the same.
fn key(path: &Path) -> Option<String> {
    type Seen = HashMap<PathBuf, (SystemTime, u64, String)>;
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let meta = std::fs::metadata(path).ok()?;
    let (time, len) = (meta.modified().ok()?, meta.len());
    if !meta.is_file() || len > MAX_FILE_BYTES {
        return None;
    }
    if let Some((t, l, k)) = lock(&SEEN).get_or_insert_default().get(path) {
        if (*t, *l) == (time, len) {
            return Some(k.clone());
        }
    }
    let mut file = std::fs::File::open(path).ok()?.take(MAX_FILE_BYTES);
    let (mut hash, mut buf) = (Sha256::new(), vec![0; 64 * 1024]);
    loop {
        match file.read(&mut buf).ok()? {
            0 => break,
            n => hash.update(&buf[..n]),
        }
    }
    let hex: String = hash.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect();
    let k = format!("{hex}-{len:x}");
    lock(&SEEN).get_or_insert_default().insert(path.to_path_buf(), (time, len, k.clone()));
    Some(k)
}

fn load(dir: &Path, key: &str) -> Option<Stored> {
    serde_json::from_slice(&std::fs::read(dir.join(format!("{key}.json"))).ok()?).ok()
}

/// Add one page of the PDF `rel`, whose bytes had the hash `version` when the page was drawn.
fn save_page(root: &Path, rel: &str, version: &str, page: OcrPage) -> R<()> {
    static WRITING: Mutex<()> = Mutex::new(());
    if key(&safe_join(root, rel)?).as_deref() != Some(version) {
        return Err("The PDF changed while its text was being recognized".into());
    }
    // `safe_join` refuses a `.notedeck` that is a link out of the library.
    let dir = safe_join(root, STORE)?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _turn = lock(&WRITING);
    let mut stored = load(&dir, version).unwrap_or_default();
    stored.path = rel.to_string();
    stored.pages.insert(page.page, page);
    let json = serde_json::to_vec(&stored).map_err(|e| e.to_string())?;
    fsutil::atomic_write(&dir.join(format!("{version}.json")), &json).map_err(|e| e.to_string())
}

fn page_text(page: &OcrPage) -> String {
    let cjk = |c: char| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}');
    let line = |words: &Vec<OcrWord>| {
        let mut out = String::new();
        for w in words {
            // Windows gives Chinese and Japanese one character at a time.
            if !out.is_empty() && !(out.ends_with(cjk) && w.t.starts_with(cjk)) {
                out.push(' ');
            }
            out.push_str(&w.t);
        }
        out
    };
    page.lines.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// Fill the pages that have no text of their own.
fn merge(mut pages: Vec<String>, stored: &BTreeMap<u32, OcrPage>) -> Vec<String> {
    for (&n, page) in stored.iter().filter(|(n, _)| (1..=MAX_PAGE).contains(*n)) {
        let text = page_text(page);
        let i = n as usize - 1;
        if text.is_empty() {
            continue;
        }
        if pages.len() <= i {
            pages.resize(i + 1, String::new());
        }
        if !pages[i].chars().any(char::is_alphanumeric) {
            pages[i] = text;
        }
    }
    pages
}

/// `pages` (the PDF's own text) with what was recognized, for search. The store is looked for in
/// the folders above the file, so that the indexer only needs the file.
pub fn with_recognized(pdf: &Path, pages: Vec<String>) -> Vec<String> {
    let mut stores = pdf.ancestors().skip(1).map(|d| d.join(STORE)).filter(|d| d.is_dir()).peekable();
    if stores.peek().is_none() {
        return pages;
    }
    let Some(key) = key(pdf) else { return pages };
    match stores.find_map(|d| load(&d, &key)) {
        Some(stored) => merge(pages, &stored.pages),
        None => pages,
    }
}

/// Put the text of an already indexed PDF into the search index again.
fn refresh_index(state: &AppState, root: u32, rel: &str) -> R<()> {
    let (abs, database) = (state.resolve(root, rel)?, state.db(root)?);
    if db::file_stamp(&lock(&database), rel).is_none() {
        return Ok(()); // the indexer has not been there yet, and will find the text
    }
    let Some((mtime, size)) = library::stamp(&abs) else { return Ok(()) };
    let body = indexer::extract_text(&abs);
    let name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let conn = lock(&database);
    db::upsert_file(&conn, rel, mtime, size, &name, &body).map_err(|e| e.to_string())?;
    Ok(())
}

/// A file or folder has moved from library `from` to `rel` in library `to`: take the recognized
/// text of its PDFs along. The old copy stays, for a file of the same content left behind.
pub fn carry(state: &AppState, from: u32, to: u32, rel: &str) {
    let (Ok(old), Ok(new), Ok(start)) = (state.root_path(from), state.root_path(to), state.resolve(to, rel)) else { return };
    let Ok(old) = safe_join(&old, STORE) else { return };
    if !old.is_dir() {
        return;
    }
    for entry in walkdir::WalkDir::new(&start).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() || library::kind_of(entry.path()) != "pdf" {
            continue;
        }
        let Some(key) = key(entry.path()) else { continue };
        let source = old.join(format!("{key}.json"));
        let Ok(dir) = safe_join(&new, STORE) else { return };
        let target = dir.join(format!("{key}.json"));
        if !source.is_file() || target.exists() || std::fs::create_dir_all(&dir).is_err() || std::fs::copy(&source, &target).is_err() {
            continue;
        }
        let inside = entry.path().strip_prefix(&start).ok().and_then(|p| p.to_str()).map(|p| p.replace('\\', "/"));
        let file = match inside.as_deref() {
            Some("") | None => rel.to_string(),
            Some(p) => format!("{rel}/{p}"),
        };
        let _ = refresh_index(state, to, &file);
    }
}

/// The size of the PDF that a file of the store belongs to, from its name.
fn stored_size(name: &str) -> Option<u64> {
    let (hash, size) = name.strip_suffix(".json")?.split_once('-')?;
    (hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u64::from_str_radix(size, 16).ok()).flatten()
}

/// The sizes of all PDFs below `root`, also in folders that are left out of the library.
/// `None` if some place could not be read: a PDF may be there.
fn pdf_sizes(root: &Path) -> Option<HashSet<u64>> {
    let mut sizes = HashSet::new();
    for entry in walkdir::WalkDir::new(root).into_iter().filter_entry(|e| e.file_name() != ".git") {
        let entry = entry.ok()?;
        if entry.file_type().is_file() && library::kind_of(entry.path()) == "pdf" {
            sizes.insert(entry.metadata().ok()?.len());
        }
    }
    Some(sizes)
}

/// Remove the texts of PDFs that were changed or deleted long ago. A text counts as used while the
/// library has any PDF of the same size: that needs no reading of the PDFs, and at worst keeps
/// a text too many. The first time a text is unused is only noted down.
pub fn remove_unused(root: &Path, now: i64) {
    let Ok(dir) = safe_join(root, STORE) else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    let names = entries.filter_map(|e| e.ok()?.file_name().into_string().ok());
    let stored: Vec<(String, u64)> = names.filter_map(|n| stored_size(&n).map(|size| (n, size))).collect();
    if stored.is_empty() {
        return;
    }
    let Some(sizes) = pdf_sizes(root) else { return };
    let list = dir.join(UNUSED);
    let before: BTreeMap<String, i64> = std::fs::read(&list).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut unused = BTreeMap::new();
    for (name, _) in stored.into_iter().filter(|(_, size)| !sizes.contains(size)) {
        // A clock that was wrong before starts the time again.
        let since = before.get(&name).copied().filter(|t| *t <= now).unwrap_or(now);
        if now - since < KEEP_UNUSED * 86_400 || std::fs::remove_file(dir.join(&name)).is_err() {
            unused.insert(name, since);
        }
    }
    if unused == before {
        return;
    }
    if unused.is_empty() {
        let _ = std::fs::remove_file(&list);
    } else if let Ok(json) = serde_json::to_vec(&unused) {
        let _ = fsutil::atomic_write(&list, &json);
    }
}

// ------------------------------------------------------------------ commands

/// A PDF of a local library. SSH libraries and single files have no place to keep the text.
fn pdf_in(state: &AppState, root: u32, rel: &str) -> R<(PathBuf, PathBuf)> {
    let folder = state.root_path(root)?;
    let abs = state.resolve(root, rel)?;
    if library::kind_of(&abs) != "pdf" || !abs.is_file() {
        return Err("Not a PDF file".into());
    }
    Ok((folder, abs))
}

/// Without `start`, only what was recognized before: opening a PDF costs nothing more until then.
fn status(state: &AppState, root: u32, rel: &str, start: bool) -> R<OcrStatus> {
    let (folder, abs) = pdf_in(state, root, rel)?;
    let store = safe_join(&folder, STORE).ok().filter(|d| start || d.is_dir());
    let Some(store) = store else { return Ok(OcrStatus::default()) };
    let Some(version) = key(&abs) else {
        return Ok(OcrStatus { problem: Some("This PDF is too large for text recognition".into()), ..Default::default() });
    };
    let pages = load(&store, &version).unwrap_or_default().pages.into_values().collect();
    let engine = if start { engine() } else { None };
    Ok(OcrStatus {
        engine: engine.as_ref().map(|e| e.name().to_string()),
        languages: engine.as_ref().map(|e| e.languages().to_vec()).unwrap_or_default(),
        language: engine.as_ref().map(Engine::default_language).unwrap_or_default(),
        problem: (start && engine.is_none()).then(|| NO_ENGINE.to_string()),
        pages,
        version,
    })
}

/// What is known about one PDF. With `start`: also the engine, its languages and the version that
/// recognizing needs.
#[tauri::command]
pub async fn ocr_status(app: AppHandle, root: u32, path: String, start: bool) -> R<OcrStatus> {
    blocking(move || status(&app.state::<AppState>(), root, &path, start)).await
}

fn header(request: &Request, name: &str) -> R<String> {
    let value = request.headers().get(name).and_then(|v| v.to_str().ok()).ok_or_else(|| format!("missing {name}"))?;
    Ok(percent_encoding::percent_decode_str(value).decode_utf8().map_err(|e| e.to_string())?.into_owned())
}

fn page(state: &AppState, root: u32, rel: &str, number: u32, language: &str, version: &str, png: &[u8]) -> R<OcrPage> {
    if !(1..=MAX_PAGE).contains(&number) {
        return Err("There is no such page".into());
    }
    let (folder, abs) = pdf_in(state, root, rel)?;
    png_size(png)?;
    if key(&abs).as_deref() != Some(version) {
        return Err("The PDF changed while its text was being recognized".into());
    }
    let engine = engine().ok_or(NO_ENGINE)?;
    let language = engine.language(language)?;
    let page = OcrPage { page: number, lines: recognize(&engine, png, &language, &state.cache_dir)? };
    save_page(&folder, rel, version, page.clone())?;
    Ok(page)
}

/// Recognize one page: the body is its PNG, the headers say which page of which PDF.
#[tauri::command]
pub async fn ocr_page(app: AppHandle, request: Request<'_>) -> R<OcrPage> {
    let InvokeBody::Raw(data) = request.body() else {
        return Err("expected raw bytes".into());
    };
    if data.len() > MAX_PNG_BYTES {
        return Err("The page picture is too large".into());
    }
    let root: u32 = header(&request, "root")?.parse().map_err(|_| "bad root")?;
    let number: u32 = header(&request, "page")?.parse().map_err(|_| "bad page")?;
    let (path, language, version) = (header(&request, "path")?, header(&request, "lang")?, header(&request, "version")?);
    let data = data.to_vec();
    blocking(move || page(&app.state::<AppState>(), root, &path, number, &language, &version, &data)).await
}

/// Recognizing stopped or finished: make the new text findable by search.
#[tauri::command]
pub async fn ocr_finish(app: AppHandle, root: u32, path: String) -> R<()> {
    blocking(move || {
        let state = app.state::<AppState>();
        pdf_in(&state, root, &path)?;
        refresh_index(&state, root, &path)
    })
    .await
}

#[cfg(test)]
mod tests;
