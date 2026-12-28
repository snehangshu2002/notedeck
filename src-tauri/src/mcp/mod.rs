//! NoteDeck as an MCP server: AI clients on this computer read and change the libraries.
//!
//! A client starts `notedeck --mcp` (`server.rs`) and talks to it over stdin and stdout. While
//! the app runs, that process hands every call to it (`link.rs`), because only the app knows
//! about unsaved text and SSH connections; without the app it does the work itself. Either way
//! a call ends up in `call`, which is the one place where access is checked:
//!
//! * Nothing is open until the user switches MCP on and opens a library (`Config::mcp_access`).
//! * Every path goes through `Ctx::at`. Where libraries lie inside each other, the lowest access
//!   counts. Hidden and tool folders are closed.
//! * What a call does on the side keeps to the same rules: updating links, counting matches.
//! * A file is only changed from the version the client has read, never while a window holds
//!   unsaved text for it. What is replaced goes to the history, what is deleted to the trash.

pub mod activity;
mod calendar;
mod content;
mod defs;
mod files;
mod info;
pub mod link;
mod pdf;
mod run;
pub mod server;
mod slides;
mod tags;
mod transfer;
mod word;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use notedeck_types::{Config, McpAccess, McpSetup, Root, CONFLICT_PREFIX};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::state::lock;
use crate::history::Keeper;
use crate::kernel::KernelManager;
use crate::latex::LatexJobs;
use crate::library;
use crate::sheets::SheetCache;
use crate::state::{canonicalize_allow_missing, safe_join, to_rel, AppState, Loc};
use crate::{commands, indexer, unsaved};

type R<T> = Result<T, String>;

pub(crate) const OFF: &str = "AI access is switched off in NoteDeck. The user can switch it on in Settings > AI access.";

fn e<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

// ------------------------------------------------------------------ answers

/// The answer to a call, as it also crosses the link to the app.
#[derive(Serialize, Deserialize, Debug, Default, PartialEq)]
pub struct Reply {
    pub parts: Vec<Part>,
    #[serde(default)]
    pub error: bool,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub enum Part {
    Text(String),
    /// Base64 data and its media type.
    Image(String, String),
}

impl Reply {
    pub fn error(message: impl Into<String>) -> Self {
        Reply { parts: vec![Part::Text(message.into())], error: true }
    }

    fn json(v: &Value) -> Self {
        Reply { parts: vec![Part::Text(serde_json::to_string_pretty(v).unwrap_or_default())], error: false }
    }

    /// Facts about a file, then its text exactly as it is: inside JSON a client would see it escaped.
    fn text(facts: &Value, text: String) -> Self {
        let mut r = Self::json(facts);
        r.parts.push(Part::Text(text));
        r
    }
}

// ------------------------------------------------------------------ context and access

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    None,
    Read,
    Write,
}

/// A local library's folder, canonical.
#[derive(Clone)]
struct Place {
    dir: PathBuf,
    level: Level,
}

/// What one call works with.
pub struct Ctx<'a> {
    pub state: &'a AppState,
    pub config: Config,
    places: Arc<Vec<Place>>,
    /// Files with text in a window that isn't saved, for a call without the app (tests): see `unsaved`.
    unsaved: HashSet<PathBuf>,
    pub sheets: Arc<SheetCache>,
    pub jobs: Arc<LatexJobs>,
    pub kernels: KernelManager,
    app: Option<AppHandle>,
    /// The name the client gave itself, for the activity list.
    client: String,
    /// Without the app: held while this process works, so that two of them don't at once.
    turn: Option<server::Turn>,
}

/// A checked path in a library.
pub struct At {
    pub root: u32,
    /// '/'-separated, without '/' at the ends.
    pub rel: String,
    pub loc: Loc,
    /// Where it is on disk (`None` for SSH libraries).
    pub abs: Option<PathBuf>,
}

impl At {
    pub fn name(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or(&self.rel)
    }

    pub fn kind(&self) -> &'static str {
        library::kind_of(Path::new(&self.rel))
    }

    pub fn ext(&self) -> String {
        Path::new(&self.rel).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
    }

    pub fn exists(&self) -> R<bool> {
        match (&self.loc, &self.abs) {
            (Loc::Remote(r), _) => r.exists(&self.rel),
            (_, Some(p)) => Ok(p.symlink_metadata().is_ok()),
            _ => Ok(false),
        }
    }

    pub fn is_dir(&self) -> R<bool> {
        if self.rel.is_empty() {
            return Ok(true);
        }
        match (&self.loc, &self.abs) {
            (Loc::Remote(r), _) => Ok(r.stamp(&self.rel).is_some_and(|(_, _, dir)| dir)),
            (_, Some(p)) => Ok(p.is_dir()),
            _ => Ok(false),
        }
    }
}

fn level_in(config: &Config, root: u32) -> Level {
    match config.mcp_access.iter().find(|a| a.root == root) {
        None => Level::None,
        Some(a) if a.write => Level::Write,
        Some(_) => Level::Read,
    }
}

/// Split a client's path into names, refusing whatever could mean another file than it says.
fn names(path: &str) -> R<Vec<String>> {
    let path = path.replace('\\', "/");
    let mut out = Vec::new();
    for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." || part.contains('\0') {
            return Err(format!("Not a path inside the library: {path}"));
        }
        // Windows reads `a.md:x` as a stream of a.md, and drops dots and spaces at the end.
        #[cfg(windows)]
        if library::check_name(part).is_err() || part.trim_end_matches(['.', ' ']) != part || device_name(part) {
            return Err(format!("\u{201c}{part}\u{201d} can't be a file name on this computer"));
        }
        if !Path::new(part).components().eq([Component::Normal(part.as_ref())]) {
            return Err(format!("Not a path inside the library: {path}"));
        }
        out.push(part.to_string());
    }
    Ok(out)
}

/// `NUL`, `com1.txt`: these open a device wherever they are.
#[cfg(windows)]
fn device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        || (stem.chars().count() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && !stem.ends_with(|c: char| c.is_ascii_alphabetic()))
}

/// A path the app doesn't show either: `.git`, `.notedeck`, `node_modules`, lock files.
fn closed(rel: &Path, last_is_dir: bool) -> bool {
    let parts: Vec<_> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    parts.iter().enumerate().any(|(i, p)| {
        library::is_hidden(p) || ((i + 1 < parts.len() || last_is_dir) && library::is_ignored_dir(&p.to_lowercase()))
    })
}

fn level_at(places: &[Place], abs: &Path) -> Level {
    places.iter().filter(|p| abs.starts_with(&p.dir)).map(|p| p.level).min().unwrap_or(Level::None)
}

impl<'a> Ctx<'a> {
    pub fn new(state: &'a AppState, unsaved: HashSet<PathBuf>, app: Option<AppHandle>) -> Self {
        let config = lock(&state.config).clone();
        let places: Vec<Place> = config
            .roots
            .iter()
            .filter(|r| !crate::remote::is_remote(&r.path))
            // A library that isn't there at the moment is still closed, if it was.
            .map(|r| {
                let dir = Path::new(&r.path);
                Place { dir: canonicalize_allow_missing(dir).unwrap_or_else(|_| dir.to_path_buf()), level: level_in(&config, r.id) }
            })
            .collect();
        let places = Arc::new(places);
        let (sheets, jobs, kernels) = match &app {
            Some(a) => (
                a.state::<Arc<SheetCache>>().inner().clone(),
                a.state::<Arc<LatexJobs>>().inner().clone(),
                a.state::<KernelManager>().inner().clone(),
            ),
            None => Default::default(),
        };
        Ctx { state, config, places, unsaved, sheets, jobs, kernels, app, client: String::new(), turn: None }
    }

    pub fn with_turn(mut self, turn: server::Turn) -> Self {
        self.turn = Some(turn);
        self
    }

    pub fn with_client(mut self, client: &str) -> Self {
        self.client = client.to_string();
        self
    }

    /// Let other processes work while a program runs that can take minutes. What is read before
    /// has to be checked again after, as every save does.
    pub fn unlocked<T>(&self, f: impl FnOnce() -> T) -> T {
        match &self.turn {
            Some(turn) => turn.pause(f),
            None => f(),
        }
    }

    pub fn level(&self, root: u32) -> Level {
        level_in(&self.config, root)
    }

    /// The libraries a client can see.
    pub fn open_roots(&self) -> Vec<Root> {
        self.config.roots.iter().filter(|r| self.level(r.id) >= Level::Read).cloned().collect()
    }

    /// The library a call means: its number or name. It can be left out when only one is open.
    pub fn library(&self, wanted: &Option<Value>) -> R<Root> {
        let open = self.open_roots();
        let list = || {
            let names: Vec<String> = open.iter().map(|r| format!("{} ({})", r.id, r.name)).collect();
            if names.is_empty() { "No library is open to AI clients. The user can open one in NoteDeck, Settings > AI access.".to_string() } else { format!("Open libraries: {}", names.join(", ")) }
        };
        match wanted {
            None | Some(Value::Null) => match &open[..] {
                [only] => Ok(only.clone()),
                _ => Err(format!("Say which library. {}", list())),
            },
            Some(v) => {
                let text = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
                let by_id = open.iter().find(|r| r.id.to_string() == text);
                let mut by_name = open.iter().filter(|r| r.name.eq_ignore_ascii_case(&text));
                match (by_id, by_name.next(), by_name.next()) {
                    (Some(r), ..) | (None, Some(r), None) => Ok(r.clone()),
                    (None, Some(_), Some(_)) => Err(format!("Several libraries have that name: use the number. {}", list())),
                    _ => Err(format!("There is no open library \u{201c}{text}\u{201d}. {}", list())),
                }
            }
        }
    }

    /// Access to an absolute path: the lowest of all libraries it lies in.
    fn level_at(&self, abs: &Path) -> Level {
        level_at(&self.places, abs)
    }

    /// Whether files of a library are open for `need`, for many paths as the index and the file
    /// tree have them: real ones, so that no link has to be resolved.
    pub fn filter(&self, root: u32, need: Level) -> impl Fn(&str) -> bool + Send + Sync + 'static {
        let own = self.level(root);
        let dir = self.state.root_path(root).ok().and_then(|d| d.canonicalize().ok());
        let places = self.places.clone();
        move |rel| {
            !closed(Path::new(rel), false)
                && match &dir {
                    // `join` with '/' is fine: only whole names are compared.
                    Some(dir) => level_at(&places, &rel.split('/').fold(dir.clone(), |d, n| d.join(n))) >= need,
                    None => own >= need,
                }
        }
    }

    /// Check a path of a library for `need`. The file doesn't have to exist.
    pub fn at_root(&self, root: u32, path: &str, need: Level) -> R<At> {
        let refuse = |level: Level| match level {
            Level::None => Err("This path is not open to AI clients.".to_string()),
            _ => Err("This library is open to AI clients for reading only. The user can change that in NoteDeck, Settings > AI access.".to_string()),
        };
        let rel = names(path)?.join("/");
        let level = self.level(root);
        if level < need {
            return refuse(level);
        }
        let hidden = || Err("Hidden files and tool folders are not open to AI clients.".to_string());
        let loc = match self.state.loc(root)? {
            Loc::Remote(_) if self.app.is_none() => return Err("This library is opened over SSH: it can only be used while NoteDeck is running.".into()),
            loc => loc,
        };
        let dir = match &loc {
            Loc::Remote(_) => {
                return if closed(Path::new(&rel), false) { hidden() } else { Ok(At { root, rel, loc, abs: None }) };
            }
            Loc::Local(dir) => dir.canonicalize().map_err(|_| format!("The library folder is missing: {}", dir.display()))?,
            // Not in the list of libraries, so no access level leads here.
            Loc::One(..) => return hidden(),
        };
        let real = safe_join(&dir, &rel)?;
        // The entry itself too: a link is renamed and deleted as a link, and a short name
        // (`GIT~1`) is only recognised once it is resolved.
        let entry = if rel.is_empty() { dir.clone() } else { self.state.resolve_entry(root, &rel)? };
        for p in [&real, &entry] {
            if closed(p.strip_prefix(&dir).map_err(|_| "Path escapes library root")?, p.is_dir()) {
                return hidden();
            }
            let level = self.level_at(p);
            if level < need {
                return refuse(level);
            }
        }
        // As the file is really called: the index, the history and links know it by that name.
        // Windows finds `A.MD` for a.md, and a linked folder has its files elsewhere.
        let named = if entry.is_symlink() { &entry } else { &real };
        let rel = to_rel(&dir, named).ok_or("Path escapes library root")?;
        Ok(At { root, rel, loc, abs: Some(real) })
    }

    pub fn at(&self, library: &Option<Value>, path: &str, need: Level) -> R<At> {
        self.at_root(self.library(library)?.id, path, need)
    }

    /// Like `at`, for something that is there.
    pub fn existing(&self, library: &Option<Value>, path: &str, need: Level) -> R<At> {
        let at = self.at(library, path, need)?;
        if !at.rel.is_empty() && !at.exists()? {
            return Err(format!("There is no \u{201c}{}\u{201d} in this library.", at.rel));
        }
        Ok(at)
    }

    /// May a client know about this path? For lists and search results.
    pub fn visible(&self, root: u32, rel: &str) -> bool {
        self.at_root(root, rel, Level::Read).is_ok()
    }

    /// Files with text in a window that isn't saved, as of now: a call can take minutes. Written
    /// with links resolved, as `At::abs` is.
    pub fn unsaved(&self) -> HashSet<PathBuf> {
        let open = self.app.as_ref().map_or_else(|| self.unsaved.clone(), unsaved::everywhere);
        open.into_iter().map(|p| p.canonicalize().unwrap_or(p)).collect()
    }

    /// Refuse to change something that a window has unsaved text for, itself or below it.
    pub fn check_unsaved(&self, at: &At) -> R<()> {
        let unsaved = self.unsaved();
        let busy = match &at.abs {
            Some(abs) => unsaved.iter().any(|p| p.starts_with(abs)),
            None => {
                let me = Path::new("ssh").join(at.root.to_string()).join(&at.rel);
                unsaved.iter().any(|p| p.starts_with(&me))
            }
        };
        if busy {
            return Err(format!("\u{201c}{}\u{201d} has unsaved changes in a NoteDeck window. Ask the user to save it first.", at.rel));
        }
        Ok(())
    }

    /// Refuse to move or delete a folder that another library lies in.
    pub fn check_no_library_below(&self, at: &At) -> R<()> {
        match &at.abs {
            Some(abs) if self.places.iter().any(|p| p.dir.starts_with(abs)) => {
                Err("Another library lies in this folder, so it is not moved or deleted here.".into())
            }
            _ => Ok(()),
        }
    }

    pub fn keeper(&self, root: u32) -> R<Keeper> {
        // Links to a file that moves are only updated in notes the client may change.
        Ok(commands::keeper(self.state, root)?.only_changing(self.filter(root, Level::Write)).keeping_every("ai"))
    }

    /// After a change to `at`: the app's watcher indexes it, this process has to do that itself.
    pub fn changed(&self, at: &At) {
        if self.app.is_some() {
            return;
        }
        if let (Some(abs), Loc::Local(root), Ok(db)) = (&at.abs, &at.loc, self.state.db(at.root)) {
            if abs.is_file() {
                indexer::index_file(root, &db, abs);
            }
        }
    }

    pub fn has_app(&self) -> bool {
        self.app.is_some()
    }

    /// Several files changed: look through the library again before the index is used.
    pub fn forget_refresh(&self, at: &At) {
        if let (None, Ok(dir)) = (&self.app, self.state.root_path(at.root)) {
            refreshed().remove(&dir);
        }
    }

    /// Tags and notes are not in files the watcher sees: have the windows load them again.
    pub fn details_changed(&self, root: u32) {
        if let Some(app) = &self.app {
            let _ = app.emit("library-changed", root);
        }
    }

    /// Without the app nobody watches the libraries: look for changes before using the index.
    pub fn refresh_index(&self, root: u32) {
        const FRESH: Duration = Duration::from_secs(60);
        if self.app.is_some() {
            return;
        }
        let (Ok(dir), Ok(db)) = (self.state.root_path(root), self.state.db(root)) else { return };
        if refreshed().get(&dir).is_some_and(|t| t.elapsed() < FRESH) {
            return;
        }
        commands::index_and_follow(self.state, root, &dir, &db, self.state.adjacent_sidecars());
        refreshed().insert(dir, Instant::now());
    }
}

/// When this process last looked through a library.
fn refreshed() -> MutexGuard<'static, HashMap<PathBuf, Instant>> {
    static AT: LazyLock<Mutex<HashMap<PathBuf, Instant>>> = LazyLock::new(Mutex::default);
    lock(&AT)
}

// ------------------------------------------------------------------ calls

fn args<T: DeserializeOwned>(v: Value) -> R<T> {
    let v = if v.is_null() { json!({}) } else { v };
    serde_path_to_error::deserialize(v).map_err(|e| match e.path().to_string().as_str() {
        "." => format!("Wrong arguments: {}", e.inner()),
        path => format!("Wrong arguments: {path}: {}", e.inner()),
    })
}

/// Say what to do about a file that changed, instead of the marker the editors look for.
fn plain_error(message: String) -> String {
    match message.strip_prefix(CONFLICT_PREFIX) {
        Some(now) => format!("The version you gave is not the file's version now ({now}): it has changed since you read it. Nothing was written. Read it again and redo the change."),
        None => message,
    }
}

/// Run one tool. Every way into the libraries comes through here.
pub fn call(ctx: &Ctx, tool: &str, v: Value) -> Reply {
    if !ctx.config.mcp_enabled {
        return Reply::error(OFF);
    }
    let Some(def) = defs::find(tool) else { return Reply::error(format!("There is no tool \u{201c}{tool}\u{201d}")) };
    let note = (def.does != defs::Does::Read).then(|| activity::Note::of(ctx, def.name, &v));
    let reply = match refused(ctx, def) {
        Some(why) => Reply::error(why),
        None => server::guarded(|| (def.run)(ctx, v).unwrap_or_else(|e| Reply::error(plain_error(e)))),
    };
    if let Some(note) = note {
        note.done(ctx, &reply);
    }
    reply
}

/// A tool behind a switch of its own that is off.
fn refused(ctx: &Ctx, def: &defs::Def) -> Option<&'static str> {
    if def.runs_code && !ctx.config.mcp_run_code {
        return Some("Running code is switched off for AI clients. The user can switch it on in NoteDeck, Settings > AI access.");
    }
    (def.calendar && !ctx.config.mcp_calendar).then_some("The calendar is closed to AI clients. The user can open it in NoteDeck, Settings > AI access.")
}

/// Add what the history has to tell to an answer.
fn with_notice(mut v: Value, keeper: &Keeper) -> Reply {
    if let (Some(notice), Some(o)) = (keeper.take_notice(), v.as_object_mut()) {
        o.insert("notice".into(), notice.into());
    }
    Reply::json(&v)
}

// ------------------------------------------------------------------ in the app

/// A call that came over the link, answered by the running app.
pub fn call_in_app(app: &AppHandle, tool: &str, v: Value, client: &str) -> Reply {
    let state = app.state::<AppState>();
    call(&Ctx::new(&state, HashSet::new(), Some(app.clone())).with_client(client), tool, v)
}

/// How a client starts this program: an AppImage runs from a folder that changes every time.
fn program() -> String {
    let exe = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok()).unwrap_or_else(|| "notedeck".into());
    let exe = exe.to_string_lossy().into_owned();
    exe.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(exe)
}

fn setup_for(program: &str) -> McpSetup {
    let config = json!({ "mcpServers": { "notedeck": { "command": program, "args": ["--mcp"] } } });
    McpSetup {
        json: serde_json::to_string_pretty(&config).unwrap_or_default(),
        claude_code: format!("claude mcp add --scope user notedeck -- \"{program}\" --mcp"),
    }
}

#[tauri::command]
pub fn mcp_setup() -> McpSetup {
    setup_for(&program())
}

#[derive(Deserialize)]
pub struct AccessChange {
    root: u32,
    level: String,
}

fn change_settings(c: &mut Config, enabled: Option<bool>, run_code: Option<bool>, calendar: Option<bool>, access: Option<AccessChange>) -> R<()> {
    if let Some(a) = access {
        if !c.roots.iter().any(|r| r.id == a.root) {
            return Err("Unknown library".into());
        }
        let write = match a.level.as_str() {
            "none" => None,
            "read" => Some(false),
            "write" => Some(true),
            _ => return Err("Unknown access level".into()),
        };
        c.mcp_access.retain(|x| x.root != a.root);
        c.mcp_access.extend(write.map(|write| McpAccess { root: a.root, write }));
    }
    c.mcp_enabled = enabled.unwrap_or(c.mcp_enabled);
    c.mcp_run_code = run_code.unwrap_or(c.mcp_run_code);
    c.mcp_calendar = calendar.unwrap_or(c.mcp_calendar);
    Ok(())
}

#[tauri::command]
pub fn set_mcp(
    app: tauri::AppHandle,
    state: State<AppState>,
    enabled: Option<bool>,
    run_code: Option<bool>,
    calendar: Option<bool>,
    access: Option<AccessChange>,
) -> R<()> {
    change_settings(&mut lock(&state.config), enabled, run_code, calendar, access)?;
    let saved = state.save_config();
    crate::desktop::settings_changed(&app);
    saved
}
