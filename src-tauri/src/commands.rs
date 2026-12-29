//! Tauri commands called from the UI. All paths are (root id, '/'-relative path).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tauri::ipc::Response;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

use crate::state::lock;
use crate::history::Keeper;
use rusqlite::Connection;
use crate::library::{self, check_name, move_path, unique_path};
use crate::state::{to_rel, AppState, Loc, ONLY_THIS_FILE};
use notedeck_types::{
    note_recent, Opened, RecentFolder, RecentPlace, RecentPlaces,
    Backlink, BookInfo, CompileResult, Config, CustomTheme, DiffLine, DocxPreview, EmbedContent, EngineInfo, Entry,
    ExportResult, FolderViewResult, GraphData, HistoryPreview, HistoryVersion, CONFLICT_PREFIX, HISTORY_PREVIEW_LINES, LatexOutline, LatexProject, LatexTableRefreshResult, LinkTarget, MatchLocation, Meta, NbEnvStatus,
    NbKernelChoice, NbKernelStartResult, Node, NotebookFile, Overview, PdfAnnotation, PdfLoc, PptxPreview, RenameResult,
    Rendered, ResolvedLink, Root, SearchResult, SheetCell, SheetEdit, SourceLoc, TabRef, TextFile, WordStats,
};
use crate::applock::{self, AppLockState, AppLockStatus};
use crate::{audio, convert, db, docx, embeds, finder, flashcards, fsutil, history, indexer, keep, kernel, latex, links, mdlinks, markdown, mem, meta_sync, notebook, pptx, protocol, pyenv, query, sheets, synctex, texroot, theme, views, watcher};

type R<T> = Result<T, String>;

fn e<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

fn parent_rel(rel: &str) -> String {
    rel.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default()
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> R<T> + Send + 'static) -> R<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|err| format!("Background task failed: {err}"))?
}

/// `blocking` for work that parses whole documents: gives the freed memory back to the OS after it.
async fn blocking_heavy<T: Send + 'static>(f: impl FnOnce() -> R<T> + Send + 'static) -> R<T> {
    blocking(move || {
        let res = f();
        mem::trim_heap();
        res
    })
    .await
}

/// Helper for `create_note`: only HTML-escape title for HTML documents.
pub(crate) fn build_note_file(name: &str, kind: &str) -> (String, String) {
    let title = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let safe_title = if kind == "html" {
        db::escape_html(title)
    } else {
        title.to_string()
    };
    let (ext, content) = library::note_template(kind, &safe_title);
    let file_name = if name.to_lowercase().ends_with(&format!(".{ext}")) {
        name.to_string()
    } else {
        format!("{name}.{ext}")
    };
    (file_name, content)
}

/// Start the watcher and queue a background full index for a library.
pub fn activate_root(app: &AppHandle, root: &Root) {
    if let Some(engine) = app.try_state::<crate::google::engine::Engine>() {
        engine.activated(root.id);
    }
    let state = app.state::<AppState>();
    let Ok(db) = state.db(root.id) else { return };
    if let Some(lib) = state.remote(root.id) {
        crate::remote::start_poller(app.clone(), lib, db);
        return;
    }
    if let Some(h) = watcher::watch(app.clone(), root.id, PathBuf::from(&root.path), db.clone()) {
        lock(&state.watchers).insert(root.id, h);
    }
    let path = PathBuf::from(&root.path);
    let app2 = app.clone();
    let id = root.id;
    indexer::run_in_background(move || {
        let adjacent = app2.state::<AppState>().adjacent_sidecars();
        index_and_follow(&app2.state::<AppState>(), id, &path, &db, adjacent);
        indexed(&app2, id);
        let _ = app2.emit("index-done", id);
    });
}

/// Google sync looks for a missing line only in libraries that were indexed completely.
fn indexed(app: &AppHandle, root: u32) {
    if let Some(engine) = app.try_state::<crate::google::engine::Engine>() {
        engine.indexed(root);
    }
}

/// A full index of a local library, then the history of what changed since the last one.
pub(crate) fn index_and_follow(state: &AppState, root: u32, path: &Path, db: &crate::state::Db, adjacent: bool) {
    let (gone, fresh) = indexer::index_root(path, db, adjacent);
    crate::google::follow_outside(state, root, &gone, &fresh);
    if let Ok(keeper) = keeper(state, root) {
        keeper.outside_changes(&gone, &fresh, |p| keep::local_stamp(path, p), i64::MAX);
    }
    crate::ocr::remove_unused(path, crate::db::now());
}

// ------------------------------------------------------------------ config

#[tauri::command]
pub fn get_config(state: State<AppState>) -> Config {
    lock(&state.config).clone()
}

/// Longest history, in days (ten years), and largest, in MB (1 TB). 0 is "no limit".
const MAX_HISTORY_DAYS: u32 = 3650;
const MAX_HISTORY_MB: u32 = 1024 * 1024;

/// True when a limit changed.
fn set_history_limits(c: &mut Config, days: Option<u32>, max_mb: Option<u32>) -> bool {
    let before = (c.history_days, c.history_max_mb);
    if let Some(d) = days {
        c.history_days = d.min(MAX_HISTORY_DAYS);
    }
    if let Some(mb) = max_mb {
        c.history_max_mb = mb.min(MAX_HISTORY_MB);
    }
    before != (c.history_days, c.history_max_mb)
}

#[tauri::command]
pub fn set_settings(
    app: AppHandle,
    state: State<AppState>,
    theme: Option<String>,
    font_size: Option<u32>,
    sidebar_width: Option<u32>,
    autosave: Option<bool>,
    default_editor_mode: Option<String>,
    open_tabs: Option<Vec<TabRef>>,
    latex_engine: Option<String>,
    adjacent_sidecars: Option<bool>,
    history_days: Option<u32>,
    history_max_mb: Option<u32>,
    images_beside_note: Option<bool>,
    shortcuts: Option<notedeck_types::shortcuts::Overrides>,
) -> R<()> {
    let shortcuts = shortcuts.map(|s| notedeck_types::shortcuts::check(&s)).transpose()?;
    let pruning;
    {
        let mut c = lock(&state.config);
        if let Some(t) = theme {
            let known = match t.strip_prefix("custom:") {
                Some(id) => c.custom_themes.iter().any(|ct| ct.id == id),
                None => matches!(t.as_str(), "system" | "light" | "dark"),
            };
            if known {
                c.theme = t;
            }
        }
        if let Some(f) = font_size {
            c.font_size = f.clamp(10, 28);
        }
        if let Some(w) = sidebar_width {
            c.sidebar_width = w.clamp(180, 600);
        }
        if let Some(a) = autosave {
            c.autosave = a;
        }
        if let Some(mode) = default_editor_mode {
            c.default_editor_mode = if mode == "edit" { "edit".into() } else { "view".into() };
        }
        if let Some(mut tabs) = open_tabs {
            tabs.retain(|t| t.root < notedeck_types::LOOSE_ROOT);
            c.open_tabs = tabs;
        }
        if let Some(engine) = latex_engine {
            if latex::ENGINES.contains(&engine.as_str()) {
                c.latex_engine = engine;
            }
        }
        if let Some(adj) = adjacent_sidecars {
            c.adjacent_sidecars = adj;
        }
        pruning = set_history_limits(&mut c, history_days, history_max_mb);
        if let Some(beside) = images_beside_note {
            c.images_beside_note = beside;
        }
        if let Some(changes) = &shortcuts {
            c.shortcuts = changes.clone();
        }
    }
    state.save_config()?;
    // Every open window uses them at once.
    if let Some(changes) = shortcuts {
        let _ = app.emit("shortcuts-changed", changes);
    }
    // The UI has asked before it lowered a limit, so it applies at once.
    if pruning {
        state.history.prune_in_background(db::now(), state.history_limits(), None);
    }
    Ok(())
}

/// Let the user pick a theme JSON file, validate it and store it in the config.
/// Returns `None` when the dialog is cancelled. Importing a theme with the same name
/// as an existing one replaces it (and keeps its id, so a selection stays valid).
#[tauri::command]
pub async fn import_theme(app: AppHandle, state: State<'_, AppState>) -> R<Option<CustomTheme>> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("Import a theme")
            .add_filter("Theme", &["json"])
            .blocking_pick_file()
            .and_then(|p| p.into_path().ok())
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(path) = picked else { return Ok(None) };
    let meta = fs::metadata(&path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > theme::MAX_THEME_BYTES {
        return Err("Choose a theme .json file under 64 KB".into());
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("Can't read the file: {e}"))?;
    let saved = {
        let mut c = lock(&state.config);
        let ids: Vec<String> = c.custom_themes.iter().map(|t| t.id.clone()).collect();
        let mut t = theme::parse_theme(&text, &ids)?;
        match c.custom_themes.iter().position(|old| old.name.eq_ignore_ascii_case(&t.name)) {
            Some(i) => {
                t.id = c.custom_themes[i].id.clone();
                c.custom_themes[i] = t.clone();
            }
            None => {
                if c.custom_themes.len() >= theme::MAX_THEMES {
                    return Err(format!("You can keep at most {} custom themes", theme::MAX_THEMES));
                }
                c.custom_themes.push(t.clone());
            }
        }
        t
    };
    state.save_config()?;
    Ok(Some(saved))
}

/// Forget a custom theme. If it was selected, fall back to following the system.
#[tauri::command]
pub fn remove_theme(state: State<AppState>, id: String) -> R<()> {
    {
        let mut c = lock(&state.config);
        c.custom_themes.retain(|t| t.id != id);
        if c.theme == format!("custom:{id}") {
            c.theme = "system".into();
        }
    }
    state.save_config()
}

/// `title`: for a folder chosen for something else than opening it.
#[tauri::command]
pub async fn pick_folder(app: AppHandle, title: Option<String>) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title(title.unwrap_or_else(|| "Open Folder".into()))
            .blocking_pick_folder()
            .and_then(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .ok()
    .flatten()
}

#[tauri::command]
pub async fn pick_file(app: AppHandle) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("Open File")
            .blocking_pick_file()
            .and_then(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .ok()
    .flatten()
}

/// The files to put into a page: `kind` is "image", "video", "audio" or "file".
#[tauri::command]
pub async fn pick_attachments(app: AppHandle, kind: String) -> Vec<String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (title, name, extensions): (&str, &str, &[&str]) = match kind.as_str() {
            "image" => ("Add a picture", "Pictures", &["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "avif"]),
            "video" => ("Add a video", "Videos", &["mp4", "webm", "m4v", "mov", "ogv"]),
            "audio" => ("Add sound", "Sound", &["mp3", "wav", "ogg", "oga", "m4a", "flac", "aac", "opus"]),
            _ => ("Attach a file", "", &[]),
        };
        let mut dialog = app.dialog().file().set_title(title);
        if !extensions.is_empty() {
            dialog = dialog.add_filter(name, extensions);
        }
        dialog
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
pub async fn pick_files(app: AppHandle) -> Vec<String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("Copy files here")
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    })
    .await
    .unwrap_or_default()
}

fn find_containing_root(roots: &[Root], file_abs: &std::path::Path) -> Option<(Root, String)> {
    let mut best: Option<(usize, Root, String)> = None;
    for root in roots {
        let root_path = std::path::Path::new(&root.path);
        if let Some(rel) = to_rel(root_path, file_abs) {
            if !rel.is_empty() {
                let len = root.path.len();
                if best.as_ref().map(|(b, _, _)| len > *b).unwrap_or(true) {
                    best = Some((len, root.clone(), rel));
                }
            }
        }
    }
    best.map(|(_, root, rel)| (root, rel))
}

pub(crate) fn add_root_path(app: &AppHandle, state: &AppState, path: &std::path::Path) -> R<Root> {
    let path = fs::canonicalize(path).map_err(|_| "Folder not found".to_string())?;
    if !path.is_dir() {
        return Err("Not a folder".into());
    }
    let path = path.to_string_lossy().into_owned();
    let (root, new) = enter_root(&mut lock(&state.config), path, db::now());
    state.save_config()?;
    if new {
        activate_root(app, &root);
        indexer::index_now();
    }
    Ok(root)
}

/// The library of the canonical folder `path`, made if there is none (then true), and noted as
/// recently opened.
fn enter_root(c: &mut Config, path: String, now: i64) -> (Root, bool) {
    let known = c.roots.iter().find(|r| r.path == path).cloned();
    let new = known.is_none();
    let root = known.unwrap_or_else(|| {
        let name = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let root = Root { id: c.next_id, path, name };
        c.next_id += 1;
        c.roots.push(root.clone());
        root
    });
    note_recent(&mut c.recent_folders, &root.path, &root.name, now);
    (root, new)
}

/// Open a folder. A very large one that isn't open yet only with `sure`: without it, `ask` is set
/// in the answer and nothing was opened.
// Async: watching a large folder takes a while, and the window must not freeze meanwhile.
#[tauri::command]
pub async fn add_root(app: AppHandle, path: String, sure: bool) -> R<Opened> {
    blocking(move || {
        let state = app.state::<AppState>();
        let abs = fs::canonicalize(&path).map_err(|_| "Folder not found".to_string())?;
        if let Some(ask) = crate::open::must_ask(&state.roots(), &abs, sure, dirs::home_dir().as_deref()) {
            return Ok(Opened { ask, is_dir: true, ..Default::default() });
        }
        let known = state.roots().iter().any(|r| std::path::Path::new(&r.path) == abs);
        let root = add_root_path(&app, &state, &abs)?;
        Ok(Opened { root, is_dir: true, added: !known, ..Default::default() })
    })
    .await
}

/// Add a folder on another machine, given as `ssh://[user@]host[:port]/path` or
/// `[user@]host:path`. Connects first, so a wrong host or path is reported right away.
#[tauri::command]
pub async fn add_remote_root(app: AppHandle, spec: String, password: Option<String>) -> R<Root> {
    let spec = crate::remote::RemoteSpec::parse(&spec)
        .ok_or("Write the location as user@host:/path/to/folder or ssh://user@host:port/path")?;
    let lib = app.state::<AppState>().probe(spec.clone());
    let pw = password.clone();
    blocking(move || {
        // A throwaway library object just to check the connection and the folder.
        lib.set_password(pw);
        lib.base().map(|_| ())
    })
    .await?;
    let state = app.state::<AppState>();
    let url = spec.url();
    let root = {
        let mut c = lock(&state.config);
        let root = if let Some(r) = c.roots.iter().find(|r| r.path == url) {
            r.clone()
        } else {
            let root = Root { id: c.next_id, path: url, name: spec.default_name() };
            c.next_id += 1;
            c.roots.push(root.clone());
            root
        };
        note_recent(&mut c.recent_folders, &root.path, &root.name, db::now());
        root
    };
    state.save_config()?;
    // The password is kept in memory for this session only.
    if let Some(lib) = state.remote(root.id) {
        lib.set_password(password);
    }
    activate_root(&app, &root);
    indexer::index_now();
    Ok(root)
}

/// Give the SSH password of a library (kept in memory until NoteDeck quits) and connect.
#[tauri::command]
pub async fn remote_set_password(app: AppHandle, root: u32, password: String) -> R<()> {
    blocking(move || {
        let state = app.state::<AppState>();
        let lib = state.remote(root).ok_or("Not an SSH folder")?;
        lib.set_password(Some(password));
        if let Err(e) = lib.base().and_then(|_| lib.sftp().map(|_| ())) {
            lib.set_password(None);
            return Err(e);
        }
        let _ = app.emit("library-changed", root);
        Ok(())
    })
    .await
}

/// Open one file: in the folder that shows it, or else on its own.
#[tauri::command]
pub async fn open_file_path(app: AppHandle, path: String) -> R<Opened> {
    blocking(move || {
        if fs::metadata(&path).is_ok_and(|m| !m.is_file()) {
            return Err("Not a file".into());
        }
        // Only folders are ever asked about.
        crate::open::open_sync(&app, &path, false)
    })
    .await
}

/// Forget a file that was opened on its own.
#[tauri::command]
pub fn close_loose(cache: State<Arc<sheets::SheetCache>>, state: State<AppState>, root: u32) {
    cache.clear();
    state.close_loose(root);
}

/// The files that are open on their own, with their names: for a window that only has the id.
#[tauri::command]
pub fn loose_roots(state: State<AppState>) -> Vec<(Root, String)> {
    state.loose_files()
}

/// Folders and single files opened lately. Says which local ones are not there now; servers are
/// not asked.
#[tauri::command]
pub async fn recent_places(app: AppHandle) -> R<RecentPlaces> {
    blocking(move || {
        let (folders, files) = {
            let state = app.state::<AppState>();
            let c = lock(&state.config);
            (c.recent_folders.clone(), c.recent_files.clone())
        };
        Ok(RecentPlaces { folders: places(folders, true), files: places(files, false) })
    })
    .await
}

fn places(list: Vec<RecentFolder>, folders: bool) -> Vec<RecentPlace> {
    list.into_iter()
        .map(|r| {
            let path = std::path::Path::new(&r.path);
            let there = crate::remote::is_remote(&r.path) || if folders { path.is_dir() } else { path.is_file() };
            RecentPlace { missing: !there, path: r.path, name: r.name, opened: r.opened }
        })
        .collect()
}

#[tauri::command]
pub fn forget_recent(state: State<AppState>, path: String) -> R<()> {
    {
        let mut c = lock(&state.config);
        c.recent_folders.retain(|r| r.path != path);
        c.recent_files.retain(|r| r.path != path);
    }
    state.save_config()
}

/// `forget`: also delete what NoteDeck keeps on this computer about an SSH library's files
/// (tags, companion notes, highlights), by moving it to the system trash.
#[tauri::command]
pub fn remove_root(
    state: State<AppState>,
    cache: State<Arc<sheets::SheetCache>>,
    sync: State<crate::git::GitSync>,
    id: u32,
    forget: bool,
) -> R<()> {
    cache.clear(); // its books may belong to this library
    if state.is_loose(id) {
        state.close_loose(id);
        return Ok(());
    }
    let _ = state.meta_root(id); // makes the library known, so `drop_root` can say where its data is
    let kept = state.drop_root(id);
    {
        let mut c = lock(&state.config);
        if let Some(r) = c.roots.iter().find(|r| r.id == id).cloned() {
            note_recent(&mut c.recent_folders, &r.path, &r.name, db::now());
        }
        c.roots.retain(|r| r.id != id);
        c.mcp_access.retain(|a| a.root != id);
        c.git_auto_sync.retain(|r| *r != id);
        c.git_auto_commit.retain(|r| *r != id);
    }
    state.save_config()?;
    sync.wake();
    match kept.filter(|_| forget) {
        Some(dir) if dir.exists() => fsutil::trash(&dir)
            .map_err(|err| format!("The folder was removed, but its notes could not be deleted from {}: {err}", dir.display())),
        _ => Ok(()),
    }
}

#[tauri::command]
pub fn rename_root(state: State<AppState>, id: u32, name: String) -> R<()> {
    if state.is_loose(id) {
        return Err(ONLY_THIS_FILE.into());
    }
    if let Some(r) = lock(&state.config).roots.iter_mut().find(|r| r.id == id) {
        r.name = name.trim().to_string();
    }
    state.save_config()
}

// ------------------------------------------------------------------ browsing & files

#[tauri::command]
pub async fn list_tree(state: State<'_, AppState>, root: u32) -> R<Vec<Node>> {
    indexer::user_is_waiting();
    match state.loc(root)? {
        Loc::Local(path) => blocking(move || Ok(library::tree(&path, &path, 0))).await,
        Loc::Remote(lib) => blocking(move || lib.tree()).await,
        Loc::One(..) => Err(ONLY_THIS_FILE.into()),
    }
}

#[tauri::command]
pub async fn read_text(state: State<'_, AppState>, root: u32, path: String) -> R<TextFile> {
    indexer::user_is_waiting();
    let loc = state.loc(root)?;
    blocking(move || {
        let bytes = loc.read(&path)?;
        let version = fsutil::version(&bytes);
        Ok(match String::from_utf8(bytes) {
            Ok(text) => TextFile { text, version, editable: true },
            Err(e) => TextFile { text: String::from_utf8_lossy(e.as_bytes()).into_owned(), version, editable: false },
        })
    })
    .await
}

/// The version history of a library, for a command that writes its files.
pub(crate) fn keeper(state: &AppState, root: u32) -> R<Keeper> {
    Ok(Keeper::new(&state.history, &state.root_string(root)?, state.history_limits(), db::now()))
}

/// Show what the history has to tell, if anything. Does not wait for the answer.
pub(crate) fn tell_history(app: &AppHandle, keeper: &Keeper) {
    if let Some(message) = keeper.take_notice() {
        app.dialog().message(message).title("Version history").kind(MessageDialogKind::Warning).show(|_| {});
    }
}

#[tauri::command]
pub async fn write_text(
    app: AppHandle,
    state: State<'_, AppState>,
    root: u32,
    path: String,
    content: String,
    expected: String,
) -> R<String> {
    let loc = state.loc(root)?;
    let keeper = keeper(&state, root)?;
    blocking(move || {
        let saved = keeper.save_text(&loc, &path, &content, Some(&expected));
        tell_history(&app, &keeper);
        saved
    })
    .await
}

/// Before "Keep mine" saves over `version` of a file: keep that version in the history. An error
/// means the save must not happen (`CONFLICT_PREFIX`: the file has changed again).
#[tauri::command]
pub async fn history_keep_disk(state: State<'_, AppState>, root: u32, path: String, version: String) -> R<()> {
    let loc = state.loc(root)?;
    let keeper = keeper(&state, root)?;
    blocking(move || keeper.keep_disk(&loc, &path, &version)).await
}

/// The path is one of the library's (or would be, for a file that is gone).
pub(crate) fn check_rel(state: &AppState, root: u32, path: &str) -> R<()> {
    if state.is_remote(root) {
        crate::remote::rel_parts(path)?;
    } else {
        state.resolve(root, path)?;
    }
    Ok(())
}

fn is_note(part: Option<&str>) -> bool {
    part == Some("note")
}

/// Earlier versions of a file, or with `part` "note" of its companion note, newest first.
#[tauri::command]
pub async fn history_list(state: State<'_, AppState>, root: u32, path: String, part: Option<String>) -> R<Vec<HistoryVersion>> {
    check_rel(&state, root, &path)?;
    let root_path = state.root_string(root)?;
    let history = state.history.clone();
    blocking(move || {
        let library = history::library_key(&root_path)?;
        if is_note(part.as_deref()) {
            history.list_note(&library, &path)
        } else {
            history.list(&library, &path)
        }
    })
    .await
}

/// Bytes of history content the store holds.
#[tauri::command]
pub async fn history_usage(state: State<'_, AppState>) -> R<u64> {
    let history = state.history.clone();
    blocking(move || history.usage()).await
}

/// Longest line and longest text sent to the preview, in bytes.
const PREVIEW_LINE_BYTES: usize = 5000;
const PREVIEW_BYTES: usize = 400_000;

/// What to show for a version's content, if it has a text form.
fn readable(path: &str, bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok().filter(|t| !t.contains('\0'))?;
    if library::kind_of(Path::new(path)) == "notebook" {
        let cells = notebook::extract_text_str(text);
        if !cells.is_empty() {
            return Some(cells);
        }
    }
    Some(text.to_string())
}

/// At most `max` bytes of `s`; true when something was left out.
fn cut_at(s: &mut String, max: usize) -> bool {
    if s.len() <= max {
        return false;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    true
}

fn preview(path: &str, version: Vec<u8>, current: Option<Vec<u8>>) -> HistoryPreview {
    let same = current.as_deref() == Some(&version[..]);
    let mut out = HistoryPreview { current: current.as_deref().map(fsutil::version).unwrap_or_default(), same, ..Default::default() };
    let Some(text) = readable(path, &version) else { return out };
    if !same {
        let now = current.as_deref().map(|c| readable(path, c).unwrap_or_else(|| String::from_utf8_lossy(c).into_owned())).unwrap_or_default();
        out.diff = fsutil::diff_lines(&text, &now);
        out.diff.truncate(HISTORY_PREVIEW_LINES + 1);
        for line in &mut out.diff {
            if cut_at(&mut line.text, PREVIEW_LINE_BYTES) {
                line.text.push('\u{2026}');
            }
        }
    }
    let mut shown: String = text.split_inclusive('\n').take(HISTORY_PREVIEW_LINES).collect();
    out.cut = shown.len() < text.len();
    out.cut |= cut_at(&mut shown, PREVIEW_BYTES);
    out.text = Some(shown);
    out
}

/// A version next to what is there now.
#[tauri::command]
pub async fn history_preview(state: State<'_, AppState>, root: u32, path: String, version: i64, part: Option<String>) -> R<HistoryPreview> {
    check_rel(&state, root, &path)?;
    let keeper = keeper(&state, root)?;
    if is_note(part.as_deref()) {
        let db = state.db(root)?;
        return blocking(move || {
            let old = keeper.version_bytes(&path, true, version)?;
            let now = db::get_file_note(&lock(&db), &path).map_err(e)?;
            Ok(preview("note.md", old, (!now.is_empty()).then(|| now.into_bytes())))
        })
        .await;
    }
    let loc = state.loc(root)?;
    blocking(move || {
        let old = keeper.version_bytes(&path, false, version)?;
        Ok(preview(&path, old, loc.read_opt(&path)?))
    })
    .await
}

/// Put a version of a file, or of its companion note, back. `expected` is the `current` of the
/// preview; `CONFLICT_PREFIX` if that changed since.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn history_restore(
    app: AppHandle,
    state: State<'_, AppState>,
    cache: State<'_, Arc<sheets::SheetCache>>,
    root: u32,
    path: String,
    version: i64,
    expected: String,
    part: Option<String>,
) -> R<()> {
    check_rel(&state, root, &path)?;
    let keeper = keeper(&state, root)?;
    if is_note(part.as_deref()) {
        let meta_root = state.meta_root(root)?;
        let adjacent = state.adjacent_for(root);
        let db = state.db(root)?;
        return blocking(move || restore_note_sync(&db, &keeper, &meta_root, &path, version, &expected, adjacent)).await;
    }
    let loc = state.loc(root)?;
    let cache = cache.inner().clone();
    blocking(move || {
        let restored = keeper.restore(&loc, &path, version, &expected);
        tell_history(&app, &keeper);
        restored?;
        if !matches!(loc, Loc::Remote(_)) {
            cache.invalidate(&loc.local_file(&path)?);
        }
        Ok(())
    })
    .await
}

fn restore_note_sync(db: &Mutex<Connection>, keeper: &Keeper, meta_root: &Path, path: &str, version: i64, expected: &str, adjacent: bool) -> R<()> {
    let body = fsutil::utf8(keeper.version_bytes(path, true, version)?)?;
    // Held throughout, so the note can't change between the check and the write.
    let mut conn = lock(db);
    let old = db::get_file_note(&conn, path).map_err(e)?;
    let now = if old.is_empty() { String::new() } else { fsutil::version(old.as_bytes()) };
    if now != expected {
        return Err(format!("{CONFLICT_PREFIX}{now}"));
    }
    if !old.is_empty() {
        keeper.force_note(path, old.as_bytes(), "restore").map_err(|e| {
            format!("The note as it is now could not be kept in the history, so nothing was restored. {}", e.reason())
        })?;
    }
    db::save_file_note(&mut conn, path, &body).map_err(e)?;
    let _ = meta_sync::sync_file_sidecar(meta_root, &conn, path, adjacent);
    Ok(())
}

/// Save a version as a new file beside the original, named with `stamp` (the version's local
/// date and time, from the UI). Nothing is ever overwritten. Returns the new path.
#[tauri::command]
pub async fn history_save_copy(state: State<'_, AppState>, root: u32, path: String, version: i64, stamp: String) -> R<String> {
    check_rel(&state, root, &path)?;
    let keeper = keeper(&state, root)?;
    let loc = state.loc(root)?;
    blocking(move || history_copy_sync(&loc, &keeper, &path, version, &stamp)).await
}

fn history_copy_sync(loc: &Loc, keeper: &Keeper, path: &str, version: i64, stamp: &str) -> R<String> {
    if stamp.is_empty() || !stamp.chars().all(|c| c.is_ascii_digit() || " -.".contains(c)) {
        return Err("Invalid date".into());
    }
    let bytes = keeper.version_bytes(path, false, version)?;
    let to = free_name(loc, path, stamp)?;
    // "" is no file's version: a file that took the name meanwhile stays.
    loc.save(&to, &bytes, Some(""))?;
    Ok(to)
}

/// A free name next to `path`, with `(suffix)` before the extension.
pub(crate) fn free_name(loc: &Loc, path: &str, suffix: &str) -> R<String> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let (stem, ext) = name.rsplit_once('.').filter(|(s, _)| !s.is_empty()).map(|(s, e)| (s, format!(".{e}"))).unwrap_or((name, String::new()));
    let name = format!("{stem} ({suffix}){ext}");
    match loc {
        Loc::One(..) => Err(ONLY_THIS_FILE.into()),
        Loc::Remote(lib) => lib.unique_rel(dir, &name),
        Loc::Local(root) => {
            let free = unique_path(&crate::state::safe_join(root, dir)?, &name);
            let free = free.file_name().ok_or("Invalid path")?.to_string_lossy().into_owned();
            Ok(join_rel(dir, &free))
        }
    }
}

/// Version of the file as stored now; `None` when it is gone.
#[tauri::command]
pub async fn file_version(state: State<'_, AppState>, root: u32, path: String) -> R<Option<String>> {
    let loc = state.loc(root)?;
    blocking(move || Ok(loc.read_opt(&path)?.map(|b| fsutil::version(&b)))).await
}

/// How the text in the editor differs from the stored file.
#[tauri::command]
pub async fn diff_with_disk(state: State<'_, AppState>, root: u32, path: String, mine: String) -> R<Vec<DiffLine>> {
    let loc = state.loc(root)?;
    blocking(move || {
        let stored = loc.read_opt(&path)?.unwrap_or_default();
        Ok(fsutil::diff_lines(&String::from_utf8_lossy(&stored), &mine))
    })
    .await
}

/// A free name next to `path` for the user's version after a conflict.
#[tauri::command]
pub async fn copy_name(state: State<'_, AppState>, root: u32, path: String) -> R<String> {
    let loc = state.loc(root)?;
    blocking(move || free_name(&loc, &path, "my copy")).await
}

/// A message about something that went wrong while starting (told once).
#[tauri::command]
pub fn startup_notice(state: State<AppState>) -> Option<String> {
    lock(&state.notice).take()
}

#[tauri::command]
pub async fn read_bytes(state: State<'_, AppState>, root: u32, path: String) -> R<Response> {
    indexer::user_is_waiting();
    let loc = state.loc(root)?;
    let bytes = blocking(move || loc.read(&path)).await?;
    Ok(Response::new(bytes))
}

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

#[tauri::command]
pub async fn create_folder(app: AppHandle, root: u32, parent: String, name: String) -> R<String> {
    blocking(move || create_folder_sync(&app.state::<AppState>(), root, parent, name)).await
}

fn create_folder_sync(state: &AppState, root: u32, parent: String, name: String) -> R<String> {
    let name = check_name(&name)?;
    if let Some(lib) = state.remote(root) {
        let rel = join_rel(parent.trim_matches('/'), &name);
        if lib.exists(&rel)? {
            return Err(format!("“{name}” already exists"));
        }
        lib.mkdir(&rel)?;
        return Ok(rel);
    }
    let dir = state.resolve(root, &parent)?;
    let target = dir.join(&name);
    if target.exists() {
        return Err(format!("“{name}” already exists"));
    }
    fs::create_dir_all(&target).map_err(e)?;
    Ok(to_rel(&state.root_path(root)?, &target).unwrap_or_default())
}

#[tauri::command]
pub async fn create_note(app: AppHandle, root: u32, parent: String, name: String, kind: String) -> R<String> {
    blocking(move || create_note_sync(&app.state::<AppState>(), root, parent, name, kind)).await
}

fn create_note_sync(state: &AppState, root: u32, parent: String, name: String, kind: String) -> R<String> {
    let name = check_name(&name)?;
    let (file_name, content) = build_note_file(&name, &kind);
    if let Some(lib) = state.remote(root) {
        let rel = join_rel(parent.trim_matches('/'), &file_name);
        lib.create(&rel, content.as_bytes())?;
        return Ok(rel);
    }
    let dir = state.resolve(root, &parent)?;
    let target = dir.join(&file_name);
    // create_new: never replace a file that appeared since the name was chosen.
    let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists { format!("“{file_name}” already exists") } else { err.to_string() }
    })?;
    std::io::Write::write_all(&mut f, content.as_bytes()).map_err(e)?;
    Ok(to_rel(&state.root_path(root)?, &target).unwrap_or_default())
}

/// "/page": a new page inside the page `note`, in a folder named after it beside it.
#[tauri::command]
pub async fn create_subpage(app: AppHandle, root: u32, note: String) -> R<SubPage> {
    blocking(move || create_subpage_sync(&app.state::<AppState>(), root, &note)).await
}

#[derive(serde::Serialize)]
pub struct SubPage {
    pub path: String,
    /// The `[[link]]` to it for the parent page.
    pub link: String,
}

fn create_subpage_sync(state: &AppState, root: u32, note: &str) -> R<SubPage> {
    let (dir, name) = note.rsplit_once('/').unwrap_or(("", note));
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    // Without the characters a folder or a `[[link]]` can't hold.
    let folder = notedeck_types::page::file_stem(stem).unwrap_or_else(|| "Page".into());
    let parent = join_rel(dir, &folder);
    let names = (1..1000).map(|n| if n == 1 { "Untitled".to_string() } else { format!("Untitled {n}") });
    let done = |stem: String| SubPage { path: format!("{parent}/{stem}.md"), link: format!("[[{folder}/{stem}]]") };
    if let Some(lib) = state.remote(root) {
        lib.mkdir(&parent)?;
        for name in names {
            let (file, content) = build_note_file(&name, "page");
            let rel = join_rel(&parent, &file);
            if !lib.exists(&rel)? {
                lib.create(&rel, content.as_bytes())?;
                return Ok(done(name));
            }
        }
    } else {
        let beside = state.resolve(root, dir)?;
        match fs::create_dir(beside.join(&folder)) {
            Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => return Err(format!("Cannot make the folder “{folder}”: {err}")),
            _ => {}
        }
        // Checked once it is there: it may be a link that leads out of the library.
        let inside = state.resolve(root, &parent)?;
        if !inside.is_dir() {
            return Err(format!("“{folder}” is a file, so the page can't have a folder of that name"));
        }
        for name in names {
            let (file, content) = build_note_file(&name, "page");
            match fs::OpenOptions::new().write(true).create_new(true).open(inside.join(&file)) {
                Ok(mut f) => {
                    std::io::Write::write_all(&mut f, content.as_bytes()).map_err(e)?;
                    return Ok(done(name));
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err.to_string()),
            }
        }
    }
    Err("No free name for the page".into())
}

/// Index a note that was just saved, so that what renaming needs to know of its links is there.
#[tauri::command]
pub async fn index_note(state: State<'_, AppState>, root: u32, path: String) -> R<()> {
    if state.remote(root).is_some() {
        return Ok(());
    }
    let (library, abs, db) = (state.root_path(root)?, state.resolve(root, &path)?, state.db(root)?);
    blocking(move || {
        indexer::index_file(&library, &db, &abs);
        Ok(())
    })
    .await
}

/// What is known by path outside the library's database, after `old` became `new`: earlier
/// versions, unsaved drafts and main files chosen for LaTeX.
fn follow_move(state: &AppState, keeper: &Keeper, root: u32, old: &str, new: &str) {
    keeper.moved(old, new);
    if let Ok(dir) = state.root_string(root) {
        if let Err(err) = state.drafts.moved(&dir, old, &dir, new) {
            eprintln!("drafts: {err}");
        }
    }
    if move_latex_mains(&mut lock(&state.config).latex_mains, root, old, new) {
        let _ = state.save_config();
    }
}

/// True when a choice named `old` or something in it.
fn move_latex_mains(mains: &mut [notedeck_types::LatexMain], root: u32, old: &str, new: &str) -> bool {
    let mut changed = false;
    for m in mains.iter_mut().filter(|m| m.root == root) {
        for path in [&mut m.scope, &mut m.main] {
            let rest = path.strip_prefix(old).filter(|rest| rest.is_empty() || rest.starts_with('/'));
            if let Some(moved) = rest.map(|rest| format!("{new}{rest}")) {
                *path = moved;
                changed = true;
            }
        }
    }
    changed
}

/// All that has to follow a file or folder that was renamed or moved inside a local library.
/// Returns how many links were rewritten.
fn moved_within(state: &AppState, keeper: &Keeper, root: u32, old: &str, new: &str, is_dir: bool) -> R<usize> {
    let root_path = state.root_path(root)?;
    // Before the links are rewritten: that keeps versions under the new paths.
    follow_move(state, keeper, root, old, new);
    if let Ok(dir) = state.root_string(root) {
        crate::google::follow_moved(state, (&dir, old), (&dir, new));
    }
    let adjacent = state.adjacent_sidecars();
    let db = state.db(root)?;
    let mut conn = lock(&db);
    db::rename_path(&mut conn, old, new).map_err(e)?;
    let updated = links::rewrite_links_on_rename(&mut conn, &root_path, old, new, is_dir, Some(keeper)).unwrap_or(0);
    let _ = meta_sync::sync_after_rename(&root_path, &conn, old, new, adjacent);
    mdlinks::rewrite_companion_links(&mut conn, &root_path, &mdlinks::Move { old, new, is_dir }, keeper, adjacent);
    Ok(updated)
}

/// The same for an SSH library, where links are not rewritten.
fn remote_renamed(state: &AppState, keeper: &Keeper, root: u32, old: &str, new: &str) -> R<RenameResult> {
    follow_move(state, keeper, root, old, new);
    let meta_root = state.meta_root(root)?;
    let db = state.db(root)?;
    let mut conn = lock(&db);
    db::rename_path(&mut conn, old, new).map_err(e)?;
    let _ = meta_sync::sync_after_rename(&meta_root, &conn, old, new, false);
    Ok(RenameResult { path: new.to_string(), updated_links: 0 })
}

#[tauri::command]
pub async fn rename_entry(app: AppHandle, root: u32, path: String, new_name: String) -> R<RenameResult> {
    let keeper = keeper(&app.state::<AppState>(), root)?;
    blocking(move || {
        let renamed = rename_entry_sync(&app.state::<AppState>(), &keeper, root, path, new_name);
        tell_history(&app, &keeper);
        renamed
    })
    .await
}

pub(crate) fn rename_entry_sync(state: &AppState, keeper: &Keeper, root: u32, path: String, new_name: String) -> R<RenameResult> {
    let name = check_name(&new_name)?;
    if let Some(lib) = state.remote(root) {
        if path.trim_matches('/').is_empty() {
            return Err("Cannot rename the open folder itself".into());
        }
        let new_rel = join_rel(&parent_rel(&path), &name);
        if new_rel == path {
            return Ok(RenameResult { path, updated_links: 0 });
        }
        lib.rename(&path, &new_rel)?;
        return remote_renamed(state, keeper, root, &path, &new_rel);
    }
    let src = state.resolve_entry(root, &path)?;
    let dst = src.parent().ok_or("Cannot rename the open folder itself")?.join(&name);
    if dst == src {
        return Ok(RenameResult { path, updated_links: 0 });
    }
    if dst.symlink_metadata().is_ok() && !library::is_same_entry(&src, &dst) {
        return Err(format!("“{name}” already exists"));
    }
    let is_dir = src.is_dir();
    let root_path = state.root_path(root)?;
    fs::rename(&src, &dst).map_err(e)?;
    let new_rel = to_rel(&root_path, &dst).unwrap_or_default();
    let updated_links = moved_within(state, keeper, root, &path, &new_rel, is_dir)?;
    Ok(RenameResult {
        path: new_rel,
        updated_links,
    })
}

#[tauri::command]
pub async fn move_entry(app: AppHandle, root: u32, path: String, dest_dir: String) -> R<RenameResult> {
    let keeper = keeper(&app.state::<AppState>(), root)?;
    blocking(move || {
        let moved = move_entry_sync(&app.state::<AppState>(), &keeper, root, path, dest_dir);
        tell_history(&app, &keeper);
        moved
    })
    .await
}

pub(crate) fn move_entry_sync(state: &AppState, keeper: &Keeper, root: u32, path: String, dest_dir: String) -> R<RenameResult> {
    if path.is_empty() {
        return Err("Cannot move the open folder itself".into());
    }
    if dest_dir == path || dest_dir.starts_with(&format!("{path}/")) {
        return Err("Cannot move a folder into itself".into());
    }
    if parent_rel(&path) == dest_dir {
        return Ok(RenameResult { path, updated_links: 0 });
    }
    if let Some(lib) = state.remote(root) {
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let dst = lib.unique_rel(dest_dir.trim_matches('/'), &name)?;
        lib.rename(&path, &dst)?;
        return remote_renamed(state, keeper, root, &path, &dst);
    }
    let src = state.resolve_entry(root, &path)?;
    let dir = state.resolve(root, &dest_dir)?;
    let name = src.file_name().ok_or("bad path")?.to_string_lossy().into_owned();
    let is_dir = src.is_dir();
    let dst = unique_path(&dir, &name);
    let root_path = state.root_path(root)?;
    move_path(&src, &dst).map_err(e)?;
    let new_rel = to_rel(&root_path, &dst).unwrap_or_default();
    let updated_links = moved_within(state, keeper, root, &path, &new_rel, is_dir)?;
    Ok(RenameResult {
        path: new_rel,
        updated_links,
    })
}

#[tauri::command]
pub async fn trash_entry(app: AppHandle, root: u32, path: String) -> R<()> {
    let keeper = keeper(&app.state::<AppState>(), root)?;
    blocking(move || {
        let system_trash = |p: &Path| fsutil::trash(p).map_err(|err| format!("Could not move to trash: {err}"));
        let trashed = trash_entry_sync(&app.state::<AppState>(), &keeper, root, path, system_trash);
        tell_history(&app, &keeper);
        trashed
    })
    .await
}

/// `system_trash` disposes of a local file or folder.
pub(crate) fn trash_entry_sync(state: &AppState, keeper: &Keeper, root: u32, path: String, system_trash: impl Fn(&Path) -> R<()>) -> R<()> {
    if path.is_empty() {
        return Err("Cannot delete the open folder itself".into());
    }
    let root_path = state.meta_root(root)?;
    let adjacent = state.adjacent_for(root);
    let db = state.db(root)?;
    // The file can come back from the trash, so what the user wrote about it is only set aside.
    let items = match state.loc(root)? {
        Loc::One(..) => return Err(ONLY_THIS_FILE.into()),
        Loc::Remote(lib) => {
            let items = keep::before_trash(&lock(&db), &path, |p| lib.stamp(p))?;
            let history = keeper.before_trash(&path, |p| lib.stamp(p));
            lib.trash(&path)?;
            keeper.after_trash(history);
            items
        }
        Loc::Local(local) => {
            let abs = state.resolve_entry(root, &path)?;
            let items = keep::before_trash(&lock(&db), &path, |p| keep::local_stamp(&local, p))?;
            let history = keeper.before_trash(&path, |p| keep::local_stamp(&local, p));
            system_trash(&abs)?;
            keeper.after_trash(history);
            items
        }
    };
    let mut conn = lock(&db);
    let _ = db::remove_index(&conn, &path);
    keep::after_trash(&mut conn, &root_path, &path, &items, adjacent)
}

#[tauri::command]
pub async fn import_files(app: AppHandle, root: u32, dest_dir: String, files: Vec<String>, mode: String) -> R<Vec<String>> {
    let keeper = keeper(&app.state::<AppState>(), root)?;
    blocking(move || {
        let state = app.state::<AppState>();
        let imported = match state.remote(root) {
            Some(lib) => import_remote(&state, &keeper, &lib, root, &dest_dir, files, &mode),
            None => import_local(&state, &keeper, root, &dest_dir, files, &mode),
        };
        tell_history(&app, &keeper);
        imported
    })
    .await
}

/// Upload local files to an SSH library.
fn import_remote(
    state: &AppState,
    keeper: &Keeper,
    lib: &crate::remote::RemoteLib,
    root: u32,
    dest_dir: &str,
    files: Vec<String>,
    mode: &str,
) -> R<Vec<String>> {
    let mut out = Vec::new();
    for f in files {
        let src = PathBuf::from(&f);
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let dst = lib.unique_rel(dest_dir.trim_matches('/'), &name)?;
        let plan = plan_upload(&src).map_err(|err| format!("Nothing was uploaded. {err}"))?;
        upload(lib, &plan, &dst).map_err(|err| {
            format!("{f}: {err}. The original is untouched; part of it may already be on the server as “{dst}”.")
        })?;
        if mode == "move" {
            let data = leaving_library(state, root, &src);
            let history = history_source(state, root, &src);
            if plan_upload(&src).as_ref() != Ok(&plan) {
                return Err(format!("“{name}” changed while it was uploaded, so the original was kept. The server has a copy as “{dst}”."));
            }
            fsutil::trash(&src).map_err(|err| {
                format!("“{name}” was uploaded, but the original could not be moved to the trash and is still there: {err}")
            })?;
            if let Some((from, rel)) = history {
                keeper.moved_from(&from, &rel, &dst);
            }
            enter_library(state, data, root, &dst)?;
        }
        out.push(dst);
    }
    Ok(out)
}

/// Import into a local library: copy, or move from another folder or within the library.
pub(crate) fn import_local(state: &AppState, keeper: &Keeper, root: u32, dest_dir: &str, files: Vec<String>, mode: &str) -> R<Vec<String>> {
    let root_path = state.root_path(root)?;
    let dir = state.resolve(root, dest_dir)?;
    let canon_root = fs::canonicalize(&root_path).unwrap_or_else(|_| root_path.clone());
    let mut out = Vec::new();
    for f in files {
        let src = PathBuf::from(&f);
        let Some(name) = src.file_name() else { continue };
        let name_str = name.to_string_lossy();
        // A link is moved as a link, so only its folder is resolved.
        let canon_src = src.parent().and_then(|p| fs::canonicalize(p).ok()).map(|p| p.join(name));
        let inside_root = canon_src
            .as_ref()
            .map(|c| c.starts_with(&canon_root))
            .unwrap_or(false);

        if inside_root && mode == "move" {
            let canon = canon_src.unwrap();
            let Some(old_rel) = to_rel(&canon_root, &canon) else {
                continue;
            };
            if old_rel.is_empty() || parent_rel(&old_rel) == dest_dir {
                continue;
            }
            if dest_dir == old_rel || dest_dir.starts_with(&format!("{old_rel}/")) {
                return Err("Cannot move a folder into itself".into());
            }
            // It can also be in a library that lies inside this one, with tags and notes of its own.
            let nested = find_containing_root(&local_roots(state), &canon).is_some_and(|(r, _)| r.id != root);
            let data = if nested { leaving_library(state, root, &canon) } else { None };
            let history = if nested { history_source(state, root, &canon) } else { None };
            let is_dir = canon.is_dir();
            let dst = unique_path(&dir, &name_str);
            move_path(&canon, &dst).map_err(|err| format!("{f}: {err}"))?;
            if let Some(new_rel) = to_rel(&canon_root, &dst) {
                moved_within(state, keeper, root, &old_rel, &new_rel, is_dir)?;
                if let Some((from, old)) = history {
                    keeper.moved_from(&from, &old, &new_rel);
                    crate::google::follow_moved(state, (&from, &old), (&state.root_string(root)?, &new_rel));
                }
                enter_library(state, data, root, &new_rel)?;
                out.push(new_rel);
            }
            continue;
        }

        library::check_not_into_itself(&src, &dir)?;
        let dst = unique_path(&dir, &name_str);
        let data = if mode == "move" { leaving_library(state, root, &src) } else { None };
        let history = if mode == "move" { history_source(state, root, &src) } else { None };
        let res = if mode == "move" {
            move_path(&src, &dst)
        } else {
            library::copy_recursive(&src, &dst)
        };
        res.map_err(|err| format!("{f}: {err}"))?;
        if let Some(rel) = to_rel(&canon_root, &dst).or_else(|| to_rel(&root_path, &dst)) {
            if let Some((from, old)) = history {
                keeper.moved_from(&from, &old, &rel);
                if let Ok(to) = state.root_string(root) {
                    crate::google::follow_moved(state, (&from, &old), (&to, &rel));
                }
            }
            enter_library(state, data, root, &rel)?;
            out.push(rel);
        }
    }
    Ok(out)
}

fn local_roots(state: &AppState) -> Vec<Root> {
    state.roots().into_iter().filter(|r| !crate::remote::is_remote(&r.path)).collect()
}

/// The local library other than `dest` that `src` is in, and its path there, for the history.
/// Call it before the move. A link is moved as a link, so only its folder is resolved.
pub(crate) fn history_source(state: &AppState, dest: u32, src: &Path) -> Option<(String, String)> {
    let abs = fs::canonicalize(src.parent()?).ok()?.join(src.file_name()?);
    let local: Vec<Root> = local_roots(state).into_iter().filter(|r| r.id != dest).collect();
    find_containing_root(&local, &abs).map(|(root, rel)| (root.path, rel))
}

/// What the user attached to a file or folder that is about to move to another library.
pub(crate) struct Leaving {
    root: u32,
    rel: String,
    items: Vec<(String, keep::FileData)>,
}

pub(crate) fn leaving_library(state: &AppState, dest: u32, src: &Path) -> Option<Leaving> {
    let abs = fs::canonicalize(src).ok()?;
    let local: Vec<Root> = local_roots(state).into_iter().filter(|r| r.id != dest).collect();
    let (root, rel) = find_containing_root(&local, &abs)?;
    let db = state.db(root.id).ok()?;
    let items = keep::collect(&lock(&db), &rel).ok()?;
    Some(Leaving { root: root.id, rel, items })
}

/// Attach it to the file's new place, then drop it from the old library.
pub(crate) fn enter_library(state: &AppState, data: Option<Leaving>, dest: u32, new_rel: &str) -> R<()> {
    if let Some(from) = &data {
        crate::ocr::carry(state, from.root, dest, new_rel);
    }
    let Some(from) = data.filter(|d| !d.items.is_empty()) else { return Ok(()) };
    let settings = |id: u32| -> R<_> { Ok((state.db(id)?, state.meta_root(id)?, state.adjacent_for(id))) };
    // One database at a time: two moves in opposite directions must not wait for each other.
    {
        let (db, meta_root, adjacent) = settings(dest)?;
        let mut conn = lock(&db);
        for (path, data) in &from.items {
            let path = format!("{new_rel}{}", &path[from.rel.len()..]);
            keep::put(&mut conn, &path, data)?;
            meta_sync::sync_file_sidecar(&meta_root, &conn, &path, adjacent)?;
        }
        meta_sync::sync_meta_json(&meta_root, &conn)?;
    }
    let (db, meta_root, adjacent) = settings(from.root)?;
    let conn = lock(&db);
    keep::remove(&conn, &meta_root, &from.rel, adjacent)
}

/// One file or folder of an upload. Comparing two plans shows whether the source changed.
#[derive(Debug, PartialEq)]
struct UploadItem {
    src: PathBuf,
    /// Below the uploaded entry: "" for itself, else "/sub/file".
    rel: String,
    is_dir: bool,
    size: u64,
    modified: Option<std::time::SystemTime>,
}

/// Everything in a local file or folder, hidden entries (`.git`, `.env`) included. Refuses
/// what can't be uploaded as it is, and names it, instead of leaving it out.
fn plan_upload(src: &Path) -> R<Vec<UploadItem>> {
    let mut items = Vec::new();
    let mut bad = Vec::new();
    for entry in walkdir::WalkDir::new(src).follow_links(false).sort_by_file_name() {
        let entry = entry.map_err(e)?;
        let path = entry.path();
        // A link to a file is uploaded as that file. One to a folder could lead anywhere.
        let meta = fs::metadata(path).ok().filter(|m| m.is_file() || (m.is_dir() && !entry.path_is_symlink()));
        let rel: Option<String> = path.strip_prefix(src).ok().and_then(|r| {
            r.components().map(|c| c.as_os_str().to_str().map(|s| format!("/{s}"))).collect()
        });
        match (meta, rel) {
            (Some(m), Some(rel)) if crate::remote::rel_parts(&rel).is_ok() => items.push(UploadItem {
                src: path.to_path_buf(),
                rel,
                is_dir: m.is_dir(),
                size: if m.is_dir() { 0 } else { m.len() },
                modified: m.modified().ok(),
            }),
            _ => bad.push(path.display().to_string()),
        }
    }
    if bad.is_empty() {
        return Ok(items);
    }
    let more = if bad.len() > 5 { format!(" and {} more", bad.len() - 5) } else { String::new() };
    bad.truncate(5);
    Err(format!("These can't be sent to the server (links to folders, special files or unusual names): {}{more}", bad.join(", ")))
}

/// Copy a planned file or folder to the server, then check that all of it arrived.
fn upload(lib: &crate::remote::RemoteLib, plan: &[UploadItem], dst: &str) -> R<()> {
    for item in plan {
        let to = format!("{dst}{}", item.rel);
        if item.is_dir {
            lib.mkdir(&to)?;
            continue;
        }
        #[cfg(unix)]
        let perms = {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(&item.src).ok().map(|m| m.permissions().mode() & 0o777)
        };
        #[cfg(not(unix))]
        let perms = None;
        lib.create_with(&to, &fs::read(&item.src).map_err(e)?, perms)?;
    }
    for item in plan {
        let to = format!("{dst}{}", item.rel);
        let there = lib.stat(&to)?.is_some_and(|a| a.is_dir() == item.is_dir && (item.is_dir || a.size == Some(item.size)));
        if !there {
            return Err(format!("“{to}” did not arrive complete on the server"));
        }
    }
    Ok(())
}

/// Open with the system's default app. For SSH libraries this opens a fetched copy
/// (changes made in the other app are not sent back).
#[tauri::command]
pub async fn open_external(app: AppHandle, state: State<'_, AppState>, root: u32, path: String) -> R<()> {
    let loc = state.loc(root)?;
    let abs = blocking(move || loc.local_file(&path)).await?;
    app.opener()
        .open_path(abs.to_string_lossy(), None::<&str>)
        .map_err(e)
}

#[tauri::command]
pub fn reveal(app: AppHandle, state: State<AppState>, root: u32, path: String) -> R<()> {
    let abs = state.resolve(root, &path)?;
    app.opener().reveal_item_in_dir(abs).map_err(e)
}

/// Markdown shown in the app's own page (companion notes): no HTML from the text gets through.
#[tauri::command]
pub fn render_markdown(text: String) -> String {
    markdown::render_inert(&text)
}

/// Rendered HTML plus outline (h1–h4, ids matching the HTML) and word stats, in one parse.
#[tauri::command]
pub async fn render_markdown_full(text: String) -> R<Rendered> {
    indexer::user_is_waiting();
    blocking(move || Ok(markdown::render_full(&text))).await
}

#[tauri::command]
pub async fn word_stats(text: String, markdown: bool) -> R<WordStats> {
    blocking(move || Ok(markdown::word_stats(&text, markdown))).await
}

/// Stage HTML for a preview frame, served at `notefile://localhost/__preview/<token>`.
#[tauri::command]
pub fn set_preview(store: State<protocol::PreviewStore>, token: String, html: String) -> R<()> {
    store.set(token, html)
}

#[tauri::command]
pub fn drop_preview(store: State<protocol::PreviewStore>, media: State<protocol::DocMediaStore>, token: String) {
    store.remove(&token);
    media.remove(&token);
}

/// Render a Word document to HTML in Rust. Its images are served under the returned token
/// (see `protocol::DocMediaStore`) until `drop_preview(token)`.
#[tauri::command]
pub async fn render_docx(
    state: State<'_, AppState>,
    media: State<'_, protocol::DocMediaStore>,
    root: u32,
    path: String,
) -> R<DocxPreview> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let loc = state.loc(root)?;
    let token = format!("docx-{}", SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let token2 = token.clone();
    let (abs, rendered) = blocking_heavy(move || {
        let abs = loc.local_file(&path)?;
        let r = docx::render(&abs, &token2, protocol::NOTEFILE_BASE)?;
        Ok((abs, r))
    })
    .await?;
    media.set(token, abs, rendered.media);
    Ok(rendered.preview)
}

/// Render a PowerPoint presentation to one HTML fragment per slide in Rust. Its images are served
/// under the returned token (see `protocol::DocMediaStore`) until `drop_preview(token)`.
#[tauri::command]
pub async fn render_pptx(
    state: State<'_, AppState>,
    media: State<'_, protocol::DocMediaStore>,
    root: u32,
    path: String,
) -> R<PptxPreview> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let loc = state.loc(root)?;
    let token = format!("pptx-{}", SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let token2 = token.clone();
    let (abs, rendered) = blocking_heavy(move || {
        let abs = loc.local_file(&path)?;
        let r = pptx::render(&abs, &token2, protocol::NOTEFILE_BASE)?;
        Ok((abs, r))
    })
    .await?;
    media.set(token, abs, rendered.media);
    Ok(rendered.preview)
}

#[tauri::command]
pub fn markdown_css() -> &'static str {
    markdown::page_css()
}

#[tauri::command]
pub async fn highlight_code(path: String, text: String, theme: String) -> R<String> {
    blocking(move || Ok(markdown::highlight_code(&path, &text, &theme))).await
}

/// Sheet names and sizes; the cells are fetched with `read_sheet_window`.
#[tauri::command]
pub async fn sheet_info(
    state: State<'_, AppState>,
    cache: State<'_, Arc<sheets::SheetCache>>,
    root: u32,
    path: String,
) -> R<BookInfo> {
    let loc = state.loc(root)?;
    let cache = cache.inner().clone();
    blocking_heavy(move || {
        let abs = loc.local_file(&path)?;
        // Before parsing: a change in between then shows up as a conflict instead of getting lost.
        let version = fsutil::version(&fs::read(&abs).map_err(e)?);
        Ok(BookInfo { version, ..cache.get(&abs)?.info() })
    })
    .await
}

/// Non-empty cells of one rectangle of a sheet (row-major).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn read_sheet_window(
    state: State<'_, AppState>,
    cache: State<'_, Arc<sheets::SheetCache>>,
    root: u32,
    path: String,
    sheet_index: usize,
    row_start: usize,
    row_count: usize,
    col_start: usize,
    col_count: usize,
) -> R<Vec<SheetCell>> {
    let loc = state.loc(root)?;
    let cache = cache.inner().clone();
    blocking(move || {
        let book = cache.get(&loc.local_file(&path)?)?;
        let rows = row_start..row_start.saturating_add(row_count.min(sheets::MAX_WINDOW_ROWS));
        let cols = col_start..col_start.saturating_add(col_count.min(sheets::MAX_WINDOW_COLS));
        Ok(book.sheet(sheet_index)?.window(rows, cols))
    })
    .await
}

/// `[row, col]` of every cell of a sheet whose shown text contains `query` (case-insensitive).
#[tauri::command]
pub async fn search_sheet(
    state: State<'_, AppState>,
    cache: State<'_, Arc<sheets::SheetCache>>,
    root: u32,
    path: String,
    sheet_index: usize,
    query: String,
) -> R<Vec<[usize; 2]>> {
    let loc = state.loc(root)?;
    let cache = cache.inner().clone();
    blocking(move || Ok(cache.get(&loc.local_file(&path)?)?.sheet(sheet_index)?.search(&query, sheets::MAX_SEARCH_HITS))).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn write_sheet(
    app: AppHandle,
    state: State<'_, AppState>,
    cache: State<'_, Arc<sheets::SheetCache>>,
    root: u32,
    path: String,
    edits: Vec<SheetEdit>,
    expected: String,
    copy_to: Option<String>,
) -> R<String> {
    let loc = state.loc(root)?;
    let cache = cache.inner().clone();
    let keeper = keeper(&state, root)?;
    blocking_heavy(move || {
        let in_place = copy_to.is_none();
        let saved = write_sheet_sync(&loc, &keeper, &path, &edits, &expected, copy_to);
        tell_history(&app, &keeper);
        let version = saved?;
        if in_place && !matches!(loc, Loc::Remote(_)) {
            cache.invalidate(&loc.local_file(&path)?);
        }
        Ok(version)
    })
    .await
}

pub(crate) fn write_sheet_sync(loc: &Loc, keeper: &Keeper, path: &str, edits: &[SheetEdit], expected: &str, copy_to: Option<String>) -> R<String> {
    let stored = loc.read(path)?;
    let edited = sheets::apply_edits(Path::new(path), &stored, edits)?;
    // The user's cells in a new file next to it (after a conflict).
    if let Some(copy) = copy_to {
        return loc.save(&copy, &edited, Some(""));
    }
    fsutil::check_version(&stored, &edited, Some(expected))?;
    let stored_version = fsutil::version(&stored);
    let version = loc.save(path, &edited, Some(&stored_version))?;
    keeper.replaced(path, &stored, &edited, Some(&stored_version));
    Ok(version)
}

#[tauri::command]
pub async fn convert_to_pdf(state: State<'_, AppState>, root: u32, path: String) -> R<Response> {
    let loc = state.loc(root)?;
    let cache_dir = state.cache_dir.clone();
    let bytes = blocking_heavy(move || {
        let abs = loc.local_file(&path)?;
        let pdf = convert::to_pdf(&abs, &cache_dir)?;
        fs::read(pdf).map_err(e)
    })
    .await?;
    Ok(Response::new(bytes))
}

#[tauri::command]
pub fn has_libreoffice() -> bool {
    convert::find_soffice().is_some()
}

// ------------------------------------------------------------------ LaTeX

/// Compile `content` (the editor buffer of `path`) to PDF. `full` also runs the
/// bibliography tool and reruns; otherwise one quick pass for live preview.
#[tauri::command]
pub async fn latex_compile(
    state: State<'_, AppState>,
    jobs: State<'_, std::sync::Arc<latex::LatexJobs>>,
    root: u32,
    path: String,
    content: String,
    full: bool,
) -> R<CompileResult> {
    let loc = state.loc(root)?;
    loc.check(&path)?;
    let cache_dir = state.cache_dir.clone();
    let engine = lock(&state.config).latex_engine.clone();
    let choices = latex_choices(&state, root);
    let jobs = jobs.inner().clone();
    blocking(move || {
        if let Loc::Remote(lib) = &loc {
            stage_latex_project(lib, &jobs, &path, Some(&content), &choices, full)?;
        }
        let library_root = latex_root(&jobs, &loc)?;
        latex::compile(
            &jobs,
            latex::CompileRequest {
                library_root: &library_root,
                rel: &path,
                content: &content,
                full,
                engine_setting: &engine,
                cache_dir: &cache_dir,
                choices: &choices,
            },
        )
    })
    .await
}

/// The canonical folder LaTeX works in: the library, or the folder of a single file.
fn latex_root(jobs: &latex::LatexJobs, loc: &Loc) -> R<PathBuf> {
    let dir = loc.work_root().canonicalize().map_err(e)?;
    jobs.roots.set_shallow(&dir, matches!(loc, Loc::One(..)));
    Ok(dir)
}

/// Main files chosen by hand in library `root`.
pub(crate) fn latex_choices(state: &AppState, root: u32) -> Vec<texroot::Choice> {
    let c = lock(&state.config);
    c.latex_mains.iter().filter(|m| m.root == root).map(|m| texroot::Choice { scope: m.scope.clone(), main: m.main.clone() }).collect()
}

/// Which document a `.tex` file belongs to and what is already built of it. `content` is the
/// editor's text when it isn't saved.
#[tauri::command]
pub async fn latex_project(state: State<'_, AppState>, jobs: State<'_, std::sync::Arc<latex::LatexJobs>>, root: u32, path: String, content: Option<String>) -> R<LatexProject> {
    let loc = state.loc(root)?;
    loc.check(&path)?;
    let cache = state.cache_dir.clone();
    let engine = lock(&state.config).latex_engine.clone();
    let choices = latex_choices(&state, root);
    let jobs = jobs.inner().clone();
    blocking(move || {
        if let Loc::Remote(lib) = &loc {
            stage_latex_project(lib, &jobs, &path, content.as_deref(), &choices, true)?;
        }
        let library_root = latex_root(&jobs, &loc)?;
        latex::project(&jobs, &library_root, &path, content.as_deref(), &choices, &engine, &cache)
    })
    .await
}

/// Choose the main file of the project of `path`: None for automatic, `path` for "this file only".
#[tauri::command]
pub async fn latex_set_main(state: State<'_, AppState>, jobs: State<'_, std::sync::Arc<latex::LatexJobs>>, root: u32, path: String, main: Option<String>) -> R<()> {
    // The choice is kept with the folder, and a single file has none.
    if state.is_loose(root) {
        return Err(ONLY_THIS_FILE.into());
    }
    let loc = state.loc(root)?;
    let choices = latex_choices(&state, root);
    let jobs = jobs.inner().clone();
    let new = blocking(move || {
        let library_root = loc.work_root().canonicalize().map_err(e)?;
        Ok(jobs.roots.index(&library_root, &path, texroot::Refresh::Changed).choose(&path, main.as_deref(), &choices))
    })
    .await?;
    {
        let mut c = lock(&state.config);
        c.latex_mains.retain(|m| m.root != root);
        c.latex_mains.extend(new.into_iter().map(|n| notedeck_types::LatexMain { root, scope: n.scope, main: n.main }));
    }
    state.save_config()
}

/// Sections and files of the document `path` belongs to.
#[tauri::command]
pub async fn latex_outline(state: State<'_, AppState>, jobs: State<'_, std::sync::Arc<latex::LatexJobs>>, root: u32, path: String, content: Option<String>) -> R<LatexOutline> {
    let loc = state.loc(root)?;
    loc.check(&path)?;
    let choices = latex_choices(&state, root);
    let jobs = jobs.inner().clone();
    blocking(move || {
        let library_root = latex_root(&jobs, &loc)?;
        let (index, main) = latex::document_of(&jobs, &library_root, &path, &choices)?;
        Ok(index.outline(&library_root, &main, content.as_deref().map(|c| (path.as_str(), c))))
    })
    .await
}

/// Where the `\label` ("ref"), citation ("cite") or included file ("file") `name` is.
#[tauri::command]
pub async fn latex_target(state: State<'_, AppState>, jobs: State<'_, std::sync::Arc<latex::LatexJobs>>, root: u32, path: String, content: Option<String>, kind: String, name: String) -> R<Option<SourceLoc>> {
    let loc = state.loc(root)?;
    loc.check(&path)?;
    let choices = latex_choices(&state, root);
    let jobs = jobs.inner().clone();
    blocking(move || {
        let library_root = latex_root(&jobs, &loc)?;
        let (index, main) = latex::document_of(&jobs, &library_root, &path, &choices)?;
        Ok(index.find_target(&library_root, &main, &path, &kind, &name, content.as_deref().map(|c| (path.as_str(), c))))
    })
    .await
}

/// Add `path` to the main file `main` with an `\input`, `\include` or `\subfile` line.
/// Returns the new line's place.
#[tauri::command]
pub async fn latex_add_include(app: AppHandle, state: State<'_, AppState>, jobs: State<'_, std::sync::Arc<latex::LatexJobs>>, root: u32, main: String, path: String) -> R<SourceLoc> {
    let loc = state.loc(root)?;
    // Both, before the folder is read.
    loc.check(&main)?;
    loc.check(&path)?;
    let jobs = jobs.inner().clone();
    let keeper = keeper(&state, root)?;
    blocking(move || {
        let library_root = latex_root(&jobs, &loc)?;
        let index = jobs.roots.index(&library_root, &main, texroot::Refresh::Changed);
        if index.reached(&main).contains(&path) {
            return Err(format!("{main} already includes this file"));
        }
        let added = add_include_sync(&loc, &keeper, &main, &index.include_line(&main, &path));
        tell_history(&app, &keeper);
        Ok(SourceLoc { line: added?, path: main })
    })
    .await
}

/// Put `include` into the file `main`; returns its line.
fn add_include_sync(loc: &Loc, keeper: &Keeper, main: &str, include: &str) -> R<u32> {
    let bytes = loc.read(main)?;
    let version = fsutil::version(&bytes);
    let text = std::str::from_utf8(&bytes).map_err(|_| format!("{main} is not UTF-8 text"))?;
    let (new, line) = texroot::insert_include(text, include);
    loc.save(main, new.as_bytes(), Some(&version))?;
    keeper.replaced(main, &bytes, new.as_bytes(), Some(&version));
    Ok(line)
}

/// Fetch what a LaTeX document in an SSH library needs: every LaTeX source, to find the main
/// file, and the folders of the file and of its main file, so `\input`, images and `.bib` files
/// are found. While typing (`full` false) a recent fetch is good enough. `content` is the text
/// in the editor; None reads the file.
pub(crate) fn stage_latex_project(lib: &crate::remote::RemoteLib, jobs: &latex::LatexJobs, rel: &str, content: Option<&str>, choices: &[texroot::Choice], full: bool) -> R<()> {
    const MAX_FILE: u64 = 64 * 1024 * 1024;
    const MAX_TOTAL: u64 = 512 * 1024 * 1024;
    const REUSE: std::time::Duration = std::time::Duration::from_secs(30);
    let key = (lib.files_dir(), rel.to_string());
    let recent = |j: &latex::LatexJobs| lock(&j.staged).get(&key).is_some_and(|t| t.elapsed() < REUSE);
    if full || !recent(jobs) {
        lib.stage_dir(&parent_rel(rel), MAX_FILE, MAX_TOTAL)?;
        let tree = lib.tree()?;
        let mut flat = Vec::new();
        crate::remote::flatten(&tree, &mut flat);
        for n in flat.iter().filter(|n| !n.is_dir && n.size <= MAX_FILE) {
            let ext = n.name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
            if matches!(ext.as_str(), "tex" | "bib" | "sty" | "cls" | "bst")
                && crate::library::stamp(&lib.staged_path(&n.path)?) != Some((n.modified, n.size as i64))
            {
                lib.stage(&n.path)?;
            }
        }
        fs::create_dir_all(lib.files_dir()).map_err(e)?;
        let files = lib.files_dir().canonicalize().map_err(e)?;
        let index = jobs.roots.index(&files, rel, texroot::Refresh::Changed);
        let me = content.map(texroot::TexFile::parse).or_else(|| index.get(rel).cloned()).unwrap_or_default();
        // An unusable `% !TEX root` is reported by the compile.
        if let Some(main) = index.resolve(rel, &me, choices).ok().and_then(|r| r.main) {
            let dir = parent_rel(&main);
            if dir != parent_rel(rel) {
                lib.stage_dir(&dir, MAX_FILE, MAX_TOTAL)?;
            }
        }
        lock(&jobs.staged).insert(key, std::time::Instant::now());
    }
    // The editor buffer is compiled, but the file itself must exist for the compile.
    let local = lib.staged_path(rel)?;
    if !local.exists() {
        if let Some(p) = local.parent() {
            fs::create_dir_all(p).map_err(e)?;
        }
        fs::write(&local, content.unwrap_or_default()).map_err(e)?;
    }
    Ok(())
}

/// The auxiliary files "Clean" would delete, for the user to confirm.
#[tauri::command]
pub async fn latex_aux_files(state: State<'_, AppState>, root: u32, path: String, main: Option<String>) -> R<Vec<String>> {
    let loc = state.loc(root)?;
    loc.check(&path)?;
    blocking(move || existing_files(&loc, latex::aux_candidates(&path, main.as_deref()))).await
}

/// "Clean": drop NoteDeck's build folder of `job`, and those of `files` (what the user
/// confirmed) that are auxiliary files of the `.tex` file or its root file.
/// Returns how many files were removed.
#[tauri::command]
pub async fn latex_purge(
    state: State<'_, AppState>,
    jobs: State<'_, std::sync::Arc<latex::LatexJobs>>,
    root: u32,
    path: String,
    main: Option<String>,
    job: Option<String>,
    files: Vec<String>,
) -> R<u32> {
    if let Some(j) = &job {
        jobs.cancel(j);
    }
    let loc = state.loc(root)?;
    loc.check(&path)?;
    let cache = state.cache_dir.clone();
    blocking(move || {
        let mut removed = 0u32;
        if let Some(j) = job.filter(|j| latex::valid_job(j)) {
            let dir = latex::build_dir(&cache, &j);
            if dir.is_dir() {
                removed += walkdir::WalkDir::new(&dir).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()).count() as u32;
                fs::remove_dir_all(&dir).map_err(e)?;
            }
        }
        let confirmed = latex::confirmed_aux(latex::aux_candidates(&path, main.as_deref()), &files);
        for aux in existing_files(&loc, confirmed)? {
            let gone = match &loc {
                Loc::Local(root) => local_file_no_link(root, &aux).is_some_and(|p| fs::remove_file(p).is_ok()),
                Loc::Remote(lib) => lib.remove_file(&aux).is_ok(),
                Loc::One(..) => false,
            };
            removed += gone as u32;
        }
        Ok(removed)
    })
    .await
}

/// Those of `rels` that are files in the library now.
fn existing_files(loc: &Loc, rels: Vec<String>) -> R<Vec<String>> {
    let mut found = Vec::new();
    for rel in rels {
        let exists = match loc {
            Loc::Local(root) => local_file_no_link(root, &rel).is_some(),
            Loc::Remote(lib) => lib.stat(&rel)?.is_some_and(|a| !a.is_dir()),
            // "Clean" never deletes beside a single file.
            Loc::One(..) => false,
        };
        if exists {
            found.push(rel);
        }
    }
    Ok(found)
}

/// The regular file `rel` of the library at `root`. A link does not count: resolving it
/// would delete its target, which is not the file the user was shown.
fn local_file_no_link(root: &Path, rel: &str) -> Option<PathBuf> {
    // The whole path is checked first: on Windows the last segment could itself leave the folder.
    crate::state::safe_join(root, rel).ok()?;
    let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
    let file = crate::state::safe_join(root, dir).ok()?.join(name);
    file.symlink_metadata().is_ok_and(|m| m.is_file()).then_some(file)
}

#[tauri::command]
pub async fn latex_pdf(state: State<'_, AppState>, job: String) -> R<Response> {
    let pdf = latex::output_pdf(&state.cache_dir, &job)?;
    let bytes = blocking(move || fs::read(pdf).map_err(e)).await?;
    Ok(Response::new(bytes))
}

#[tauri::command]
pub fn latex_engines() -> Vec<EngineInfo> {
    latex::available_engines()
}

/// True when the next compile will be Tectonic's first (it downloads packages).
#[tauri::command]
pub fn latex_first_run(state: State<AppState>) -> bool {
    let engine = lock(&state.config).latex_engine.clone();
    latex::tectonic_first_run(&engine, &state.cache_dir)
}

/// Copy the compiled PDF of `job` next to its main `.tex` file (`main` is library-relative).
#[tauri::command]
pub async fn latex_export(state: State<'_, AppState>, root: u32, main: String, job: String, overwrite: bool) -> R<ExportResult> {
    let pdf = latex::output_pdf(&state.cache_dir, &job)?;
    let pdf_rel = match main.rsplit_once('.') {
        Some((stem, _)) => format!("{stem}.pdf"),
        None => format!("{main}.pdf"),
    };
    if let Some(lib) = state.remote(root) {
        let rel = pdf_rel.clone();
        let (exists, written) = blocking(move || {
            let exists = lib.exists(&rel)?;
            if exists && !overwrite {
                return Ok((exists, false));
            }
            lib.save(&rel, &fs::read(pdf).map_err(e)?, None)?;
            Ok((exists, true))
        })
        .await?;
        return Ok(ExportResult { path: pdf_rel, exists, written });
    }
    let target = state.resolve(root, &pdf_rel)?;
    let exists = target.exists();
    if exists && !overwrite {
        return Ok(ExportResult { path: pdf_rel, exists, written: false });
    }
    blocking(move || fs::copy(pdf, target).map(|_| ()).map_err(e)).await?;
    Ok(ExportResult { path: pdf_rel, exists, written: true })
}

/// SyncTeX forward search: line of `path` → place in the PDF of `job`.
#[tauri::command]
pub async fn latex_forward(state: State<'_, AppState>, root: u32, job: String, path: String, line: u32) -> R<Option<PdfLoc>> {
    let cache = state.cache_dir.clone();
    let file = match state.loc(root)? {
        Loc::Remote(lib) => lib.staged_path(&path)?,
        Loc::Local(_) | Loc::One(..) => state.resolve(root, &path)?,
    };
    blocking(move || {
        let (main_rel, build_tex, src_dir) = latex::job_meta(&cache, &job).ok_or("Compile the document first")?;
        let sync = synctex::load(&latex::output_synctex(&cache, &job)?)?;
        // The main file is compiled from a build copy, and an included file being edited from
        // its unsaved copy in the build folder: SyncTeX knows them by those names.
        let overlay = build_tex.parent().zip(file.strip_prefix(&src_dir).ok()).map(|(b, sub)| b.join(sub));
        let alias = if main_rel == path { Some(build_tex.clone()) } else { overlay };
        Ok(sync.forward(&file, alias.as_deref(), &src_dir, line))
    })
    .await
}

/// SyncTeX inverse search: point on a PDF page (bp from the top-left) → source file and line.
#[tauri::command]
pub async fn latex_inverse(state: State<'_, AppState>, root: u32, job: String, page: u32, x: f64, y: f64) -> R<Option<SourceLoc>> {
    let cache = state.cache_dir.clone();
    let loc = state.loc(root)?;
    let library_root = loc.work_root();
    blocking(move || {
        let (main_rel, build_tex, src_dir) = latex::job_meta(&cache, &job).ok_or("Compile the document first")?;
        let main_abs = crate::state::safe_join(&library_root, &main_rel)?;
        let sync = synctex::load(&latex::output_synctex(&cache, &job)?)?;
        let Some((abs, line)) = sync.inverse(page, x, y, &src_dir, &build_tex, &main_abs) else { return Ok(None) };
        let abs = build_tex.parent().and_then(|b| latex::from_build(&abs, b, &src_dir)).unwrap_or(abs);
        let found = to_rel(&library_root, &abs).filter(|r| !r.is_empty() && abs.is_file());
        // A single file is the only one that can be shown.
        Ok(found.filter(|path| loc.check(path).is_ok()).map(|path| SourceLoc { path, line }))
    })
    .await
}

// ------------------------------------------------------------------ search, tags, favorites, notes

const NAME_LIMIT: usize = 8;
const CONTENT_LIMIT: usize = 80;
/// Per library, and in all, when filters narrow the search: every match should be listed.
const FILTERED_LIMIT: usize = 500;

/// Merge name matches (ranked first) with full-text hits (by bm25). A file found both by
/// name and by contents appears once, as a name match carrying the contents snippet;
/// companion-note hits are always kept.
#[cfg(test)]
fn merge_search(names: Vec<(u32, library::NameMatch)>, hits: Vec<db::Hit>) -> Vec<SearchResult> {
    merge_capped(names, hits, CONTENT_LIMIT).0
}

/// `merge_search` keeping `cap` content hits, and how many were left out.
fn merge_capped(names: Vec<(u32, library::NameMatch)>, mut hits: Vec<db::Hit>, cap: usize) -> (Vec<SearchResult>, usize) {
    let mut names = names;
    names.sort_by(|a, b| a.1.rank.cmp(&b.1.rank));
    names.truncate(NAME_LIMIT);
    hits.sort_by(|a, b| a.score.partial_cmp(&b.score).unwrap_or(std::cmp::Ordering::Equal));

    let mut out: Vec<SearchResult> = names
        .into_iter()
        .map(|(root, m)| {
            let snippet = hits
                .iter()
                .find(|h| h.source == "file" && h.root == root && h.path == m.path)
                .map(|h| h.snippet.clone());
            SearchResult {
                root,
                path: m.path,
                name: m.name,
                kind: m.kind.to_string(),
                is_dir: m.is_dir,
                snippet,
                source: "name".to_string(),
                match_kind: "file".to_string(),
                page: None,
                sheet: None,
                line: None,
            }
        })
        .collect();
    let mut content: Vec<db::Hit> = hits
        .into_iter()
        .filter(|h| h.source == "note" || h.match_kind == "annotation" || !out.iter().any(|n| n.root == h.root && n.path == h.path))
        .collect();
    let dropped = content.len().saturating_sub(cap);
    content.truncate(cap);
    let content: Vec<SearchResult> = content
        .into_iter()
        .map(|h| SearchResult {
            kind: library::kind_of(std::path::Path::new(&h.path)).to_string(),
            root: h.root,
            path: h.path,
            name: h.name,
            is_dir: false,
            snippet: Some(h.snippet),
            source: h.source.to_string(),
            match_kind: h.match_kind.to_string(),
            page: h.page,
            sheet: h.sheet,
            line: h.line,
        })
        .collect();
    out.extend(content);
    (out, dropped)
}

/// Page or line of a search result's first match, looked up when it is picked.
#[tauri::command]
pub async fn locate_match(state: State<'_, AppState>, root: u32, path: String, query: String) -> R<MatchLocation> {
    let loc = state.loc(root)?;
    blocking(move || {
        let abs = loc.local_file(&path)?;
        let terms: Vec<String> = query::parse(&query).positive_terms().iter().map(|t| t.text.to_lowercase()).collect();
        let (page, line) = indexer::locate_terms(&abs, &terms);
        Ok(MatchLocation { page, line })
    })
    .await
}

/// A library to search: what can't be opened is left out.
type SearchTarget = (u32, Option<Loc>, Option<crate::state::Db>);

pub(crate) fn search_targets(state: &AppState, wanted: impl Fn(u32) -> bool) -> Vec<SearchTarget> {
    state.roots().into_iter().filter(|r| wanted(r.id)).map(|r| (r.id, state.loc(r.id).ok(), state.db(r.id).ok())).collect()
}

/// Search every library: file and folder names, indexed contents, companion notes, and PDF
/// annotations. See `query` for what a query can hold.
#[tauri::command]
pub async fn search(state: State<'_, AppState>, query: String, match_case: Option<bool>, whole_word: Option<bool>) -> R<Vec<SearchResult>> {
    let targets = search_targets(&state, |_| true);
    let opts = finder::Options { match_case: match_case.unwrap_or(false), whole_word: whole_word.unwrap_or(false) };
    blocking(move || {
        let comments = comment_hits(&targets, &query, opts);
        let mut out = search_sync(targets, &query, opts, &|_, _| true)?;
        // Before the row that says how much was cut off.
        let end = out.iter().position(|r| r.source == "more").unwrap_or(out.len());
        out.splice(end..end, comments);
        Ok(out)
    })
    .await
}

/// Comments that hold the words searched for. Only the app's own search asks: AI clients use
/// `search_sync`, which never reads them.
fn comment_hits(targets: &[SearchTarget], query: &str, opts: finder::Options) -> Vec<SearchResult> {
    let parsed = query::parse(query);
    let Some(words) = parsed.plain_words().map(|w| w.iter().map(|w| w.to_string()).collect::<Vec<_>>()) else {
        return Vec::new();
    };
    let fits = |text: &str, word: &str| {
        if opts.match_case || opts.whole_word {
            opts.holds(text, &query::Term { text: word.to_string(), phrase: false })
        } else {
            text.to_lowercase().contains(&word.to_lowercase())
        }
    };
    let mut out = Vec::new();
    for (root, _, db) in targets {
        let Some(db) = db else { continue };
        for (path, snippet) in crate::comments::search(&lock(db), &words, &fits, 20usize.saturating_sub(out.len())).unwrap_or_default() {
            out.push(SearchResult {
                root: *root,
                name: db::file_name_of(&path).to_string(),
                kind: library::kind_of(Path::new(&path)).to_string(),
                path,
                is_dir: false,
                snippet: Some(snippet),
                source: "note".to_string(),
                match_kind: "comment".to_string(),
                page: None,
                sheet: None,
                line: None,
            });
        }
    }
    out
}

/// `visible` (library, path): files that must not be told of are left out before anything is counted.
pub(crate) fn search_sync(targets: Vec<SearchTarget>, query: &str, opts: finder::Options, visible: &dyn Fn(u32, &str) -> bool) -> R<Vec<SearchResult>> {
    let parsed = query::parse(query);
    if parsed.is_empty() {
        return Ok(vec![]);
    }
    let limit = if parsed.has_filters() { FILTERED_LIMIT } else { 60 };
    let mut names = Vec::new();
    let mut hits = Vec::new();
    let mut missed = 0;
    let words = parsed.plain_words().unwrap_or_default();
    let name_terms: Vec<String> = words.iter().map(|t| t.to_lowercase()).collect();
    let name_fits = |name: &str| {
        !(opts.match_case || opts.whole_word)
            || words.iter().all(|w| opts.holds(name, &query::Term { text: w.to_string(), phrase: false }))
    };
    for (root_id, loc, db) in targets {
        if !name_terms.is_empty() {
            let found = match &loc {
                Some(Loc::Local(root_path)) => library::name_matches(root_path, &name_terms, usize::MAX),
                Some(Loc::Remote(lib)) => lib
                    .tree()
                    .map(|t| crate::remote::name_matches(&t, &name_terms, usize::MAX))
                    .unwrap_or_default(),
                Some(Loc::One(..)) | None => vec![],
            };
            names.extend(found.into_iter().filter(|m| visible(root_id, &m.path)).take(NAME_LIMIT).filter(|m| name_fits(&m.name)).map(|m| (root_id, m)));
        }
        if let Some(db) = db {
            let conn = lock(&db);
            // One damaged index must not stop the search of the other libraries.
            let (found, total) = finder::search_in(&conn, root_id, &parsed, opts, limit, &|p| visible(root_id, p)).unwrap_or_else(|err| {
                eprintln!("search: library #{root_id}: {err}");
                Default::default()
            });
            missed += total.saturating_sub(found.len());
            hits.extend(found);
        }
    }
    let cap = if parsed.has_filters() { FILTERED_LIMIT } else { CONTENT_LIMIT };
    let (mut out, dropped) = merge_capped(names, hits, cap);
    if missed + dropped > 0 {
        out.push(more_row(missed + dropped));
    }
    Ok(out)
}

/// The last row of a list that was cut off (`source` "more").
fn more_row(n: usize) -> SearchResult {
    SearchResult {
        root: 0,
        path: String::new(),
        name: format!("{n} more match{} not shown", if n == 1 { "" } else { "es" }),
        kind: String::new(),
        is_dir: false,
        snippet: None,
        source: "more".to_string(),
        match_kind: String::new(),
        page: None,
        sheet: None,
        line: None,
    }
}

// These wait for the library's database, which the indexer uses too, so none of them may run on
// the main thread.

#[tauri::command]
pub async fn get_meta(app: AppHandle, root: u32, path: String) -> R<Meta> {
    indexer::user_is_waiting();
    blocking(move || get_meta_sync(&app.state::<AppState>(), root, path)).await
}

fn get_meta_sync(state: &AppState, root: u32, path: String) -> R<Meta> {
    let db = state.db(root)?;
    let conn = lock(&db);
    Ok(Meta {
        tags: db::get_tags(&conn, &path).map_err(e)?,
        favorite: db::is_favorite(&conn, &path),
        has_note: db::has_file_note(&conn, &path),
    })
}

#[tauri::command]
pub async fn get_file_note(state: State<'_, AppState>, root: u32, path: String) -> R<String> {
    let db = state.db(root)?;
    blocking(move || {
        let conn = lock(&db);
        db::get_file_note(&conn, &path).map_err(e)
    })
    .await
}

#[tauri::command]
pub async fn save_file_note(
    app: AppHandle,
    state: State<'_, AppState>,
    root: u32,
    path: String,
    body: String,
) -> R<bool> {
    let root_path = state.meta_root(root)?;
    let adjacent = state.adjacent_for(root);
    let db = state.db(root)?;
    let keeper = keeper(&state, root)?;
    blocking(move || {
        let stored = save_note_sync(&db, &keeper, &root_path, &path, &body, adjacent);
        tell_history(&app, &keeper);
        stored
    })
    .await
}

pub(crate) fn save_note_sync(db: &Mutex<Connection>, keeper: &Keeper, meta_root: &Path, path: &str, body: &str, adjacent: bool) -> R<bool> {
    let (old, stored) = {
        let mut conn = lock(db);
        // The note is only in the database, so its old text comes from there.
        let old = db::get_file_note(&conn, path).unwrap_or_default();
        let stored = db::save_file_note(&mut conn, path, body).map_err(e)?;
        let _ = meta_sync::sync_file_sidecar(meta_root, &conn, path, adjacent);
        (old, stored)
    };
    keeper.note_replaced(path, &old, if stored { body } else { "" });
    Ok(stored)
}

#[tauri::command]
pub async fn set_tags(app: AppHandle, root: u32, path: String, tags: Vec<String>) -> R<Vec<String>> {
    blocking(move || set_tags_sync(&app.state::<AppState>(), root, &path, &tags)).await
}

pub(crate) fn set_tags_sync(state: &AppState, root: u32, path: &str, tags: &[String]) -> R<Vec<String>> {
    let root_path = state.meta_root(root)?;
    let db = state.db(root)?;
    let conn = lock(&db);
    db::set_tags(&conn, path, tags).map_err(e)?;
    let _ = meta_sync::sync_meta_json(&root_path, &conn);
    db::get_tags(&conn, path).map_err(e)
}

#[tauri::command]
pub async fn toggle_favorite(app: AppHandle, root: u32, path: String) -> R<bool> {
    blocking(move || toggle_favorite_sync(&app.state::<AppState>(), root, path)).await
}

pub(crate) fn toggle_favorite_sync(state: &AppState, root: u32, path: String) -> R<bool> {
    let root_path = state.meta_root(root)?;
    let db = state.db(root)?;
    let conn = lock(&db);
    let fav = db::toggle_favorite(&conn, &path).map_err(e)?;
    let _ = meta_sync::sync_meta_json(&root_path, &conn);
    Ok(fav)
}

#[tauri::command]
pub async fn touch_recent(app: AppHandle, root: u32, path: String) -> R<()> {
    blocking(move || {
        let db = app.state::<AppState>().db(root)?;
        let conn = lock(&db);
        db::touch_recent(&conn, &path).map_err(e)
    })
    .await
}

fn entry(state: &AppState, root: u32, path: String) -> Option<Entry> {
    if let Some(lib) = state.remote(root) {
        // Don't go to the network for every favorite: trust the index for SSH libraries.
        crate::remote::rel_parts(&path).ok()?;
        return Some(Entry {
            root,
            name: path.rsplit('/').next().unwrap_or(&path).to_string(),
            kind: library::kind_of(std::path::Path::new(&path)).to_string(),
            path,
            opened: 0,
        })
        .filter(|_| lib.id == root);
    }
    let abs = state.resolve(root, &path).ok()?;
    if !abs.exists() {
        return None;
    }
    let kind = if abs.is_dir() { "folder" } else { library::kind_of(&abs) }.to_string();
    Some(Entry {
        root,
        name: path.rsplit('/').next().unwrap_or(&path).to_string(),
        path,
        kind,
        opened: 0,
    })
}

/// Everything the sidebar's Favorites / Recent / Tags sections need.
#[tauri::command]
pub async fn overview(app: AppHandle) -> R<Overview> {
    blocking(move || Ok(overview_sync(&app.state::<AppState>()))).await
}

fn overview_sync(state: &AppState) -> Overview {
    let mut favorites = Vec::new();
    let mut recent: Vec<(i64, Entry)> = Vec::new();
    let mut tags: std::collections::BTreeMap<String, i64> = Default::default();
    for root in state.roots() {
        let Ok(db) = state.db(root.id) else { continue };
        let (favs, recs, tcs) = {
            let conn = lock(&db);
            (
                db::favorites(&conn).unwrap_or_default(),
                db::recent(&conn).unwrap_or_default(),
                db::tag_counts(&conn).unwrap_or_default(),
            )
        };
        favorites.extend(favs.into_iter().filter_map(|p| entry(state, root.id, p)));
        recent.extend(
            recs.into_iter()
                .filter_map(|(p, t)| entry(state, root.id, p).map(|e| (t, Entry { opened: t, ..e }))),
        );
        for (t, c) in tcs {
            *tags.entry(t).or_default() += c;
        }
    }
    recent.sort_by(|a, b| b.0.cmp(&a.0));
    Overview {
        favorites,
        recent: recent.into_iter().take(12).map(|(_, e)| e).collect(),
        tags: tags.into_iter().collect(),
    }
}

#[tauri::command]
pub async fn files_with_tag(app: AppHandle, tag: String) -> R<Vec<Entry>> {
    blocking(move || Ok(files_with_tag_sync(&app.state::<AppState>(), &tag))).await
}

fn files_with_tag_sync(state: &AppState, tag: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for root in state.roots() {
        let Ok(db) = state.db(root.id) else { continue };
        let paths = {
            let conn = lock(&db);
            db::paths_with_tag(&conn, tag).unwrap_or_default()
        };
        out.extend(paths.into_iter().filter_map(|p| entry(state, root.id, p)));
    }
    out
}

const LINK_TARGET_LIMIT: usize = 50;

#[tauri::command]
pub async fn list_link_targets(app: AppHandle, root: u32, query: String) -> R<Vec<LinkTarget>> {
    blocking(move || {
        let db = app.state::<AppState>().db(root)?;
        let conn = lock(&db);
        db::list_link_targets(&conn, &query, LINK_TARGET_LIMIT).map_err(e)
    })
    .await
}

#[tauri::command]
pub async fn page_icons(
    app: AppHandle,
    root: u32,
) -> R<std::collections::HashMap<String, String>> {
    blocking(move || {
        let db = app.state::<AppState>().db(root)?;
        let conn = lock(&db);
        db::page_icons(&conn).map_err(e)
    })
    .await
}

#[tauri::command]
pub async fn get_backlinks(app: AppHandle, root: u32, path: String) -> R<Vec<Backlink>> {
    blocking(move || {
        let state = app.state::<AppState>();
        let root_path = state.loc(root)?.work_root();
        let db = state.db(root)?;
        let conn = lock(&db);
        links::get_backlinks(&conn, &root_path, &path)
    })
    .await
}

#[tauri::command]
pub async fn resolve_link(
    app: AppHandle,
    root: u32,
    from_path: String,
    raw_target: String,
) -> R<Option<ResolvedLink>> {
    blocking(move || {
        let db = app.state::<AppState>().db(root)?;
        let conn = lock(&db);
        Ok(links::resolve_link(&conn, &from_path, &raw_target))
    })
    .await
}

#[tauri::command]
pub async fn get_graph_data(app: AppHandle, root: u32) -> R<GraphData> {
    blocking(move || {
        let db = app.state::<AppState>().db(root)?;
        let conn = lock(&db);
        links::get_graph_data(&conn)
    })
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn query_folder_view(
    app: AppHandle,
    root: u32,
    folder_path: String,
    include_subfolders: Option<bool>,
    filter_ext: Option<String>,
    filter_tag: Option<String>,
    sort_by: Option<String>,
    sort_dir: Option<String>,
) -> R<FolderViewResult> {
    blocking(move || {
        let db = app.state::<AppState>().db(root)?;
        let conn = lock(&db);
        views::query_folder_view(
            &conn,
            &folder_path,
            include_subfolders.unwrap_or(false),
            filter_ext.as_deref(),
            filter_tag.as_deref(),
            sort_by.as_deref(),
            sort_dir.as_deref(),
        )
    })
    .await
}

/// The files that `[[links]]` in properties lead to, for the table's relations and rollups.
#[tauri::command]
pub async fn resolve_relations(
    app: AppHandle,
    root: u32,
    links: Vec<notedeck_types::RelationLink>,
) -> R<Vec<Option<notedeck_types::RelationNote>>> {
    blocking(move || {
        let db = app.state::<AppState>().db(root)?;
        let conn = lock(&db);
        views::resolve_relations(&conn, &links)
    })
    .await
}

#[tauri::command]
pub async fn update_note_property(
    app: AppHandle,
    root: u32,
    path: String,
    key: String,
    value: String,
) -> R<()> {
    let keeper = keeper(&app.state::<AppState>(), root)?;
    blocking(move || {
        let updated = update_note_property_sync(&app.state::<AppState>(), &keeper, root, path, key, value);
        tell_history(&app, &keeper);
        updated
    })
    .await
}

pub(crate) fn update_note_property_sync(state: &AppState, keeper: &Keeper, root: u32, path: String, key: String, value: String) -> R<()> {
    if let Some(lib) = state.remote(root) {
        // Edit the fetched copy, then send Markdown files (frontmatter) back.
        let local = lib.stage(&path)?;
        let old = fs::read(&local).map_err(e)?;
        let before = fsutil::version(&old);
        let db = state.db(root)?;
        let conn = lock(&db);
        // No keeper here: this is the fetched copy, and the file is replaced by the save below.
        views::update_note_property(&conn, &lib.files_dir(), &path, &key, &value, false, None)?;
        if library::kind_of(&local) == "markdown" {
            let new = fs::read(&local).map_err(e)?;
            lib.save(&path, &new, Some(&before))?;
            keeper.replaced(&path, &old, &new, Some(&before));
        }
        return Ok(());
    }
    let root_path = state.root_path(root)?;
    let adjacent = state.adjacent_sidecars();
    let db = state.db(root)?;
    let conn = lock(&db);
    views::update_note_property(&conn, &root_path, &path, &key, &value, adjacent, Some(keeper))
}

#[tauri::command]
pub async fn resolve_embed(
    app: AppHandle,
    root: u32,
    target: String,
    fragment: Option<String>,
) -> R<EmbedContent> {
    blocking(move || {
        let state = app.state::<AppState>();
        let loc = state.loc(root)?;
        let db = state.db(root)?;
        if let Loc::Remote(lib) = &loc {
            // Fetch the embedded file first; embeds read it from the local copy.
            let resolved = {
                let conn = lock(&db);
                links::resolve_link(&conn, "", &target).map(|r| r.path)
            };
            if let Some(p) = resolved {
                let _ = lib.stage(&p);
            }
        }
        let conn = lock(&db);
        // Beside a single file only itself and pictures can be embedded.
        if let Loc::One(..) = loc {
            let name = target.split('#').next().unwrap_or_default().trim();
            if state.resolve_shown(root, name).is_err() {
                return Ok(EmbedContent { kind: "missing".into(), target, fragment, error: Some(ONLY_THIS_FILE.into()), ..Default::default() });
            }
        }
        embeds::resolve_embed(&conn, &loc.work_root(), &target, fragment.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn list_pdf_annotations(
    app: AppHandle,
    root: u32,
    path: String,
) -> R<Vec<PdfAnnotation>> {
    blocking(move || {
        let db = app.state::<AppState>().db(root)?;
        let conn = lock(&db);
        db::get_pdf_annotations(&conn, &path).map_err(e)
    })
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn add_pdf_annotation(
    app: AppHandle,
    root: u32,
    path: String,
    page: i64,
    rect_json: String,
    quote: String,
    comment: String,
    color: String,
) -> R<PdfAnnotation> {
    blocking(move || add_pdf_annotation_sync(&app.state::<AppState>(), root, path, page, rect_json, quote, comment, color)).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn add_pdf_annotation_sync(
    state: &AppState,
    root: u32,
    path: String,
    page: i64,
    rect_json: String,
    quote: String,
    comment: String,
    color: String,
) -> R<PdfAnnotation> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    check_rel(state, root, &path)?;
    if page < 1 {
        return Err("Page must be >= 1".into());
    }
    let root_path = state.meta_root(root)?;
    let adjacent = state.adjacent_for(root);
    let now = db::now();
    let db = state.db(root)?;
    let conn = lock(&db);
    // Another process (`--mcp` without the app) counts from 1 too: never replace a highlight.
    let mut id = format!("ann-{now}-{}", SEQ.fetch_add(1, Ordering::Relaxed));
    while db::get_pdf_annotation_by_id(&conn, &id).map_err(e)?.is_some() {
        id = format!("ann-{now}-{}", SEQ.fetch_add(1, Ordering::Relaxed));
    }
    let ann = PdfAnnotation {
        id,
        path: path.clone(),
        page,
        rect_json,
        quote,
        comment,
        color: embeds::sanitize_annot_color(&color),
        updated: now,
    };
    db::upsert_pdf_annotation(&conn, &ann).map_err(e)?;
    let _ = meta_sync::sync_file_sidecar(&root_path, &conn, &path, adjacent);
    Ok(ann)
}

#[tauri::command]
pub async fn update_pdf_annotation(
    app: AppHandle,
    root: u32,
    id: String,
    comment: String,
    color: String,
) -> R<PdfAnnotation> {
    blocking(move || update_pdf_annotation_sync(&app.state::<AppState>(), root, id, comment, color)).await
}

pub(crate) fn update_pdf_annotation_sync(
    state: &AppState,
    root: u32,
    id: String,
    comment: String,
    color: String,
) -> R<PdfAnnotation> {
    let root_path = state.meta_root(root)?;
    let adjacent = state.adjacent_for(root);
    let db = state.db(root)?;
    let conn = lock(&db);
    let mut ann = db::get_pdf_annotation_by_id(&conn, &id)
        .map_err(e)?
        .ok_or_else(|| "Annotation not found".to_string())?;
    ann.comment = comment;
    ann.color = embeds::sanitize_annot_color(&color);
    ann.updated = db::now();
    db::upsert_pdf_annotation(&conn, &ann).map_err(e)?;
    let _ = meta_sync::sync_file_sidecar(&root_path, &conn, &ann.path, adjacent);
    Ok(ann)
}

#[tauri::command]
pub async fn delete_pdf_annotation(app: AppHandle, root: u32, id: String) -> R<()> {
    blocking(move || delete_pdf_annotation_sync(&app.state::<AppState>(), root, id)).await
}

pub(crate) fn delete_pdf_annotation_sync(state: &AppState, root: u32, id: String) -> R<()> {
    let root_path = state.meta_root(root)?;
    let adjacent = state.adjacent_for(root);
    let db = state.db(root)?;
    let conn = lock(&db);
    let path = db::get_pdf_annotation_by_id(&conn, &id)
        .map_err(e)?
        .map(|a| a.path);
    db::delete_pdf_annotation(&conn, &id).map_err(e)?;
    if let Some(p) = path {
        let _ = meta_sync::sync_file_sidecar(&root_path, &conn, &p, adjacent);
    }
    Ok(())
}

#[tauri::command]
pub async fn sheet_range_to_latex(
    state: State<'_, AppState>,
    root: u32,
    path: String,
    sheet: String,
    range: String,
) -> R<String> {
    let loc = state.loc(root)?;
    blocking(move || sheets::sheet_range_to_latex(&loc.local_file(&path)?, &sheet, &range)).await
}

#[tauri::command]
pub async fn refresh_latex_tables(
    app: AppHandle,
    state: State<'_, AppState>,
    root: u32,
    path: String,
) -> R<LatexTableRefreshResult> {
    let keeper = keeper(&state, root)?;
    match state.loc(root)? {
        Loc::Local(root_path) => {
            let _ = state.resolve(root, &path)?;
            let refreshed = sheets::refresh_latex_tables(&root_path, &path, Some(&keeper));
            tell_history(&app, &keeper);
            refreshed
        }
        // It reads the spreadsheets the document names.
        Loc::One(..) => Err(ONLY_THIS_FILE.into()),
        Loc::Remote(lib) => blocking(move || {
            // Work on fetched copies of the whole library's spreadsheets, then send the .tex back.
            lib.stage_dir("", 64 * 1024 * 1024, 512 * 1024 * 1024)?;
            let old = fs::read(lib.stage(&path)?).map_err(e)?;
            let before = fsutil::version(&old);
            let res = sheets::refresh_latex_tables(&lib.files_dir(), &path, None)?;
            if res.updated_count > 0 {
                lib.save(&path, res.content.as_bytes(), Some(&before))?;
                keeper.replaced(&path, &old, res.content.as_bytes(), Some(&before));
                tell_history(&app, &keeper);
            }
            Ok(res)
        })
        .await,
    }
}

// ------------------------------------------------------------------ Jupyter notebooks

#[tauri::command]
pub async fn nb_read(state: State<'_, AppState>, root: u32, path: String) -> R<NotebookFile> {
    let loc = state.loc(root)?;
    blocking(move || {
        let bytes = loc.read(&path)?;
        let version = fsutil::version(&bytes);
        Ok(NotebookFile { notebook: notebook::load_str(&fsutil::utf8(bytes)?)?, version })
    })
    .await
}

#[tauri::command]
pub async fn nb_write(
    app: AppHandle,
    state: State<'_, AppState>,
    root: u32,
    path: String,
    notebook: serde_json::Value,
    expected: String,
) -> R<String> {
    let loc = state.loc(root)?;
    let keeper = keeper(&state, root)?;
    blocking(move || {
        let saved = nb_write_sync(&loc, &keeper, &path, &notebook, &expected);
        tell_history(&app, &keeper);
        saved
    })
    .await
}

pub(crate) fn nb_write_sync(loc: &Loc, keeper: &Keeper, path: &str, notebook: &serde_json::Value, expected: &str) -> R<String> {
    keeper.save(loc, path, notebook::to_text(notebook)?.as_bytes(), Some(expected))
}

#[tauri::command]
pub async fn nb_kernels(
    state: State<'_, AppState>,
    root: u32,
    path: String,
) -> R<Vec<NbKernelChoice>> {
    let loc = state.loc(root)?;
    let lib_root = loc.work_root();
    let abs = blocking(move || loc.local_file(&path)).await?;
    let cache_dir = state.cache_dir.clone();
    Ok(kernel::kernel_choices(&abs, &lib_root, &cache_dir).await)
}

/// Hands what a kernel sends on to the windows.
fn nb_events(app: AppHandle) -> impl Fn(notedeck_types::NbEvent) + Send + Sync + 'static {
    move |ev| {
        let _ = app.emit("nb-event", &ev);
    }
}

#[tauri::command]
pub async fn nb_start(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    kernels: State<'_, kernel::KernelManager>,
    root: u32,
    path: String,
    choice_id: String,
) -> R<NbKernelStartResult> {
    let loc = state.loc(root)?;
    let lib_root = loc.work_root();
    // SSH libraries: the kernel runs on this computer, in the folder of the fetched copy.
    let abs = blocking(move || loc.local_file(&path)).await?;
    let cache_dir = state.cache_dir.clone();
    let started = kernels.start(nb_events(app), &choice_id, &abs, &lib_root, &cache_dir).await?;
    kernels.set_window(&started.kernel_id, window.label());
    Ok(started)
}

/// Open a file or folder in a window of its own ("Move to New Window" on a tab). The page
/// learns what to show from `window.__ND_OPEN`. Async: creating a window from a
/// synchronous command deadlocks on Windows.
#[tauri::command]
pub async fn open_tab_window(app: AppHandle, state: State<'_, AppState>, root: u32, path: String) -> R<()> {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    // The relay sees all windows of one app as one client: two windows on a file would not
    // sync, and leaving in one would leave for both.
    if state.is_remote(root) {
        return Err("Files of SSH folders can't be opened in a separate window".into());
    }
    state.resolve(root, &path)?;
    let label = format!("tab-{}", SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let open = serde_json::json!({ "label": label, "root": root, "path": path });
    let title = match path.rsplit('/').next() {
        Some(name) if !name.is_empty() => format!("{name} \u{2014} NoteDeck"),
        _ => "NoteDeck".into(),
    };
    let window = tauri::WebviewWindowBuilder::new(&app, &label, tauri::WebviewUrl::default())
        .initialization_script(format!("window.__ND_OPEN = {open};"))
        .title(title)
        .inner_size(1100.0, 780.0)
        .min_inner_size(720.0, 480.0)
        .build()
        .map_err(e)?;
    #[cfg(target_os = "linux")]
    let _ = window.with_webview(|webview| crate::tune_webkit(&webview.inner()));
    #[cfg(not(target_os = "linux"))]
    let _ = window;
    Ok(())
}

#[tauri::command]
pub async fn nb_execute(
    kernels: State<'_, kernel::KernelManager>,
    kernel_id: String,
    code: String,
) -> R<String> {
    kernels.execute(&kernel_id, code).await
}

#[tauri::command]
pub async fn nb_interrupt(
    kernels: State<'_, kernel::KernelManager>,
    kernel_id: String,
) -> R<()> {
    kernels.interrupt(&kernel_id).await
}

#[tauri::command]
pub async fn nb_restart(
    app: AppHandle,
    state: State<'_, AppState>,
    kernels: State<'_, kernel::KernelManager>,
    kernel_id: String,
) -> R<()> {
    let cache_dir = state.cache_dir.clone();
    kernels.restart(nb_events(app), &kernel_id, &cache_dir).await
}

#[tauri::command]
pub async fn nb_shutdown(
    kernels: State<'_, kernel::KernelManager>,
    kernel_id: String,
) -> R<()> {
    kernels.shutdown(&kernel_id).await
}

#[tauri::command]
pub async fn nb_env_status(
    state: State<'_, AppState>,
    env_state: State<'_, pyenv::PyEnvState>,
) -> R<NbEnvStatus> {
    let cache_dir = state.cache_dir.clone();
    let running = env_state.is_running();
    blocking(move || Ok(pyenv::status_with_running(&cache_dir, running))).await
}

#[tauri::command]
pub async fn nb_env_setup(
    app: AppHandle,
    state: State<'_, AppState>,
    env_state: State<'_, pyenv::PyEnvState>,
) -> R<()> {
    let cache_dir = state.cache_dir.clone();
    let env_state = env_state.inner().clone();
    blocking(move || pyenv::setup(&env_state, app, cache_dir)).await
}

#[tauri::command]
pub fn nb_env_cancel(env_state: State<'_, pyenv::PyEnvState>) -> R<()> {
    pyenv::cancel(&env_state);
    Ok(())
}

#[tauri::command]
pub async fn nb_install(
    state: State<'_, AppState>,
    packages: Vec<String>,
    target: String,
) -> R<()> {
    let target_python = if target == "notedeck" {
        let status = pyenv::status(&state.cache_dir);
        status
            .env_python
            .filter(|_| status.env_ready)
            .map(PathBuf::from)
            .ok_or_else(|| "NoteDeck Python environment is not set up yet".to_string())?
    } else {
        let candidate = fs::canonicalize(&target)
            .map_err(|_| "Target environment path not found".to_string())?;
        let allowed = state.roots().into_iter().any(|r| {
            fs::canonicalize(&r.path)
                .map(|root| candidate.starts_with(&root))
                .unwrap_or(false)
        });
        if !allowed {
            return Err("Target environment must be inside a folder that is open in NoteDeck".into());
        }
        // Accept either a venv directory (containing pyvenv.cfg) or its python executable.
        if candidate.is_dir() && candidate.join("pyvenv.cfg").is_file() {
            if cfg!(windows) {
                candidate.join("Scripts").join("python.exe")
            } else {
                candidate.join("bin").join("python")
            }
        } else if candidate.is_file() {
            let parent_is_venv = candidate
                .parent()
                .and_then(|p| p.parent())
                .map(|dir| dir.join("pyvenv.cfg").is_file())
                .unwrap_or(false);
            if !parent_is_venv {
                return Err("Target executable is not inside a Python virtual environment".into());
            }
            candidate
        } else {
            return Err("Target path is not a Python virtual environment".into());
        }
    };
    blocking(move || pyenv::install(packages, target_python)).await
}

/// The window shows what it opens with: the first full index may begin soon.
#[tauri::command]
pub fn ui_ready() {
    indexer::ui_is_up();
}

#[tauri::command]
pub fn reindex(app: AppHandle, state: State<AppState>, root: u32) -> R<()> {
    indexer::index_now();
    if let Some(lib) = state.remote(root) {
        let db = state.db(root)?;
        std::thread::spawn(move || {
            if let Ok(tree) = lib.scan() {
                crate::remote::index_all(&lib, &db, &tree);
            }
            let _ = app.emit("index-done", root);
        });
        return Ok(());
    }
    let path = state.root_path(root)?;
    let adjacent = state.adjacent_sidecars();
    let db = state.db(root)?;
    indexer::run_in_background(move || {
        {
            let mut conn = lock(&db);
            if db::is_meta_empty(&conn) {
                let _ = meta_sync::restore_from_sidecars(&path, &mut conn, adjacent);
            }
        }
        index_and_follow(&app.state::<AppState>(), root, &path, &db, adjacent);
        indexed(&app, root);
        let _ = app.emit("index-done", root);
    });
    Ok(())
}

// ------------------------------------------------------------------ flashcards

#[tauri::command]
pub async fn flashcards_list(app: AppHandle, root: u32) -> R<flashcards::FlashcardsSnapshot> {
    blocking(move || flashcards::list_cards(&app.state::<AppState>(), root)).await
}

#[tauri::command]
pub async fn flashcards_review(app: AppHandle, root: u32, card_id: String, rating: u8) -> R<flashcards::FlashcardState> {
    blocking(move || flashcards::review_card(&app.state::<AppState>(), root, card_id, rating)).await
}

#[tauri::command]
pub async fn flashcards_reset(app: AppHandle, root: u32, deck: Option<String>) -> R<u32> {
    blocking(move || flashcards::reset_deck(&app.state::<AppState>(), root, deck)).await
}

// ------------------------------------------------------------------ audio recorder

#[tauri::command]
pub async fn save_audio_recording(
    app: AppHandle,
    root: u32,
    note_path: String,
    ext: String,
    data_base64: String,
) -> R<audio::SavedAudio> {
    blocking(move || audio::save_recording_base64(&app.state::<AppState>(), root, &note_path, &ext, &data_base64)).await
}

// ------------------------------------------------------------------ app lock

#[tauri::command]
pub fn applock_status(lock_state: State<'_, AppLockState>) -> AppLockStatus {
    applock::status(&lock_state)
}

#[tauri::command]
pub async fn applock_set_passcode(
    lock_state: State<'_, AppLockState>,
    current: Option<String>,
    new_code: String,
    auto_lock_minutes: Option<u32>,
) -> R<AppLockStatus> {
    let st = lock_state.inner().clone();
    blocking(move || applock::set_passcode(&st, current, new_code, auto_lock_minutes)).await
}

#[tauri::command]
pub async fn applock_unlock(
    lock_state: State<'_, AppLockState>,
    code: String,
) -> R<AppLockStatus> {
    let st = lock_state.inner().clone();
    blocking(move || applock::unlock(&st, code)).await
}

#[tauri::command]
pub fn applock_lock(lock_state: State<'_, AppLockState>) -> AppLockStatus {
    applock::lock(&lock_state)
}

#[tauri::command]
pub async fn applock_disable(
    lock_state: State<'_, AppLockState>,
    current: String,
) -> R<AppLockStatus> {
    let st = lock_state.inner().clone();
    blocking(move || applock::disable(&st, current)).await
}

#[tauri::command]
pub async fn applock_set_timeout(
    lock_state: State<'_, AppLockState>,
    minutes: u32,
) -> R<AppLockStatus> {
    let st = lock_state.inner().clone();
    blocking(move || applock::set_timeout(&st, minutes)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::testing::Kept;

    #[test]
    fn an_opened_folder_is_noted_and_recents_say_what_is_missing() {
        let mut c = Config::default();
        let (a, new) = enter_root(&mut c, "/x/a".into(), 1);
        assert!(new && a.id == 1 && a.name == "a");
        enter_root(&mut c, "/x/b".into(), 2);
        let (again, new) = enter_root(&mut c, "/x/a".into(), 3);
        assert!(!new && again == a);
        assert_eq!(c.roots.len(), 2);
        assert_eq!(c.recent_folders.iter().map(|r| (r.name.as_str(), r.opened)).collect::<Vec<_>>(), [("a", 3), ("b", 2)]);

        let here = std::env::temp_dir().to_string_lossy().into_owned();
        let recent = |path: &str| RecentFolder { path: path.into(), name: String::new(), opened: 0 };
        let got = places(vec![recent(&here), recent("/no/such/place"), recent("ssh://me@host/notes")], true);
        assert_eq!(got.iter().map(|p| p.missing).collect::<Vec<_>>(), [false, true, false]);
        assert!(places(vec![recent(&here)], false)[0].missing, "a folder is not a recent file");
    }

    #[test]
    fn an_upload_plan_has_hidden_files_and_names_what_it_cannot_send() {
        let dir = fsutil::tests::temp_dir("plan");
        let src = dir.join("proj");
        fs::create_dir_all(src.join(".git/hooks")).unwrap();
        fs::write(src.join(".git/config"), "[core]").unwrap();
        fs::write(src.join(".env"), "KEY=1").unwrap();
        fs::write(src.join("a.md"), "hello").unwrap();
        let plan = plan_upload(&src).unwrap();
        let rels: Vec<&str> = plan.iter().map(|i| i.rel.as_str()).collect();
        assert_eq!(rels, ["", "/.env", "/.git", "/.git/config", "/.git/hooks", "/a.md"]);
        assert_eq!(plan_upload(&src).unwrap(), plan);

        // Written to during the upload: the plans differ, so the original is not trashed.
        fs::write(src.join("a.md"), "hello again").unwrap();
        assert_ne!(plan_upload(&src).unwrap(), plan);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&dir, src.join("loop")).unwrap();
            assert!(plan_upload(&src).unwrap_err().contains("loop"));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    fn hit(root: u32, path: &str, source: &'static str, score: f64) -> db::Hit {
        db::Hit {
            root,
            path: path.into(),
            name: path.rsplit('/').next().unwrap().into(),
            snippet: format!("<mark>{path}</mark>"),
            score,
            source,
            match_kind: source,
            page: None,
            sheet: None,
            line: None,
        }
    }

    #[test]
    fn merge_search_ranks_names_first_and_dedupes_content() {
        let nm = |path: &str, is_dir: bool, rank: (u8, usize)| library::NameMatch {
            path: path.into(),
            name: path.rsplit('/').next().unwrap().into(),
            is_dir,
            kind: if is_dir { "folder" } else { library::kind_of(std::path::Path::new(path)) },
            rank,
        };
        let names = vec![(1, nm("a/quantum notes.md", false, (0, 16))), (2, nm("quantum", true, (0, 7)))];
        let hits = vec![
            hit(1, "b/other.pdf", "file", -2.0),
            hit(1, "a/quantum notes.md", "file", -5.0),
            hit(1, "a/quantum notes.md", "note", -1.0),
            hit(2, "c/x.docx", "file", -3.0),
        ];
        let r = merge_search(names, hits);
        let rows: Vec<(u32, &str, &str, &str)> = r.iter().map(|x| (x.root, x.path.as_str(), x.source.as_str(), x.kind.as_str())).collect();
        assert_eq!(
            rows,
            [
                (2, "quantum", "name", "folder"),
                (1, "a/quantum notes.md", "name", "markdown"),
                (2, "c/x.docx", "file", "docx"),
                (1, "b/other.pdf", "file", "pdf"),
                (1, "a/quantum notes.md", "note", "markdown"),
            ]
        );
        assert_eq!(r[1].snippet.as_deref(), Some("<mark>a/quantum notes.md</mark>"));
        assert!(r[0].snippet.is_none() && r[0].is_dir);
    }

    #[test]
    fn name_matches_walks_paths_and_skips_hidden() {
        let dir = std::env::temp_dir().join(format!("nd-names-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Physics/empty quantum")).unwrap();
        fs::create_dir_all(dir.join(".notedeck")).unwrap();
        fs::write(dir.join("Physics/Quantum.md"), "x").unwrap();
        fs::write(dir.join("Physics/waves.pdf"), "x").unwrap();
        fs::write(dir.join(".notedeck/quantum.db"), "x").unwrap();
        let terms = vec!["quantum".to_string()];
        let r = library::name_matches(&dir, &terms, 8);
        let got: Vec<(&str, bool)> = r.iter().map(|m| (m.path.as_str(), m.is_dir)).collect();
        assert_eq!(got, [("Physics/Quantum.md", false), ("Physics/empty quantum", true)]);
        // Folder-path matches rank after name matches.
        let r = library::name_matches(&dir, &["phys".into(), "wav".into()], 8);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].path.as_str(), r[0].rank.0, r[0].kind), ("Physics/waves.pdf", 1, "pdf"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sub_page_gets_a_folder_and_renaming_it_updates_the_link() {
        let lib = crate::fsutil::tests::temp_dir("subpage");
        let data = crate::fsutil::tests::temp_dir("subpage-data");
        let dirs = crate::state::AppDirs { config: data.clone(), data: data.clone(), cache: data };
        let mut config = Config::default();
        let id = enter_root(&mut config, fs::canonicalize(&lib).unwrap().to_string_lossy().into_owned(), 1).0.id;
        let state = AppState::with(config, &dirs);
        fs::write(lib.join("Trip plan.md"), "---\neditor: page\n---\n\n# Trip plan\n").unwrap();
        let first = create_subpage_sync(&state, id, "Trip plan.md").unwrap();
        assert_eq!((first.path.as_str(), first.link.as_str()), ("Trip plan/Untitled.md", "[[Trip plan/Untitled]]"));
        assert!(notedeck_types::page::is_page(&fs::read_to_string(lib.join(&first.path)).unwrap()));
        let second = create_subpage_sync(&state, id, "Trip plan.md").unwrap();
        assert_eq!(second.path, "Trip plan/Untitled 2.md");

        fs::write(lib.join("Trip plan.md"), format!("# Trip plan\n\n{}\n", first.link)).unwrap();
        let db = state.db(id).unwrap();
        indexer::index_root(&lib, &db, false);
        fs::rename(lib.join(&first.path), lib.join("Trip plan/Packing.md")).unwrap();
        let mut conn = db.lock().unwrap();
        db::rename_path(&mut conn, &first.path, "Trip plan/Packing.md").unwrap();
        links::rewrite_links_on_rename(&mut conn, &lib, &first.path, "Trip plan/Packing.md", false, None).unwrap();
        let text = fs::read_to_string(lib.join("Trip plan.md")).unwrap();
        assert!(text.contains("[[Trip plan/Packing]]") || text.contains("[[Packing]]"), "{text}");
    }

    #[test]
    fn create_note_latex_uses_tex_extension() {
        let (file_name, content) = build_note_file("My notes", "tex-notes");
        assert_eq!(file_name, "My notes.tex");
        assert!(content.contains("\\title{My notes}"));
        assert_eq!(build_note_file("x.tex", "tex").0, "x.tex");
    }

    #[test]
    fn create_note_does_not_escape_markdown_title() {
        let (file_name, content) = build_note_file("Q&A <Draft>", "md");
        assert_eq!(file_name, "Q&A <Draft>.md");
        assert_eq!(content, "# Q&A <Draft>\n\n");
    }

    #[test]
    fn create_note_escapes_html_title() {
        let (file_name, content) = build_note_file("Q&A <Draft>", "html");
        assert_eq!(file_name, "Q&A <Draft>.html");
        assert!(content.contains("<title>Q&amp;A &lt;Draft&gt;</title>"));
        assert!(content.contains("<h1>Q&amp;A &lt;Draft&gt;</h1>"));
    }

    #[test]
    fn find_containing_root_reuses_most_specific_existing_root() {
        let base = std::env::temp_dir().join(format!("nd-open-file-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let nested = base.join("sub");
        let outside = std::env::temp_dir().join(format!("nd-open-file-out-{}", std::process::id()));
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let file = nested.join("note.md");
        let other = outside.join("other.md");
        fs::write(&file, "hi").unwrap();
        fs::write(&other, "no").unwrap();

        let roots = vec![
            Root { id: 1, path: base.to_string_lossy().into_owned(), name: "base".into() },
            Root { id: 2, path: nested.to_string_lossy().into_owned(), name: "sub".into() },
        ];
        let (root, rel) = find_containing_root(&roots, &file).unwrap();
        assert_eq!(root.id, 2);
        assert_eq!(rel, "note.md");
        assert!(find_containing_root(&roots, &other).is_none());

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn create_note_txt_is_empty() {
        let (file_name, content) = build_note_file("Q&A", "txt");
        assert_eq!(file_name, "Q&A.txt");
        assert_eq!(content, "");
    }

    #[test]
    fn sheet_notebook_and_include_writers_keep_what_they_replace() {
        let dir = fsutil::tests::temp_dir("writers");
        let loc = Loc::Local(dir.clone());
        let kept = Kept::new(&dir);
        let keeper = &kept.keeper;
        let read = |f: &str| fs::read(dir.join(f)).unwrap();
        let version = |f: &str| fsutil::version(&read(f));
        let conflict = |err: String| assert!(err.starts_with(notedeck_types::CONFLICT_PREFIX), "{err}");

        fs::write(dir.join("t.csv"), "a,b\n").unwrap();
        let edits = [SheetEdit { sheet: String::new(), r: 0, c: 0, value: "z".into() }];
        conflict(write_sheet_sync(&loc, keeper, "t.csv", &edits, "stale", None).unwrap_err());
        write_sheet_sync(&loc, keeper, "t.csv", &edits, "stale", Some("copy.csv".into())).unwrap();
        assert!(kept.of("t.csv").is_empty() && kept.of("copy.csv").is_empty(), "refused, and a new file");
        write_sheet_sync(&loc, keeper, "t.csv", &edits, &version("t.csv"), None).unwrap();
        assert_eq!(kept.of("t.csv"), [b"a,b\n".to_vec()]);
        assert_eq!(read("t.csv"), b"z,b\n");

        let old = r#"{"cells":[],"metadata":{},"nbformat":4,"nbformat_minor":5}"#;
        fs::write(dir.join("n.ipynb"), old).unwrap();
        let next = serde_json::json!({"cells": [], "metadata": {"x": 1}, "nbformat": 4, "nbformat_minor": 5});
        conflict(nb_write_sync(&loc, keeper, "n.ipynb", &next, "stale").unwrap_err());
        assert!(kept.of("n.ipynb").is_empty());
        nb_write_sync(&loc, keeper, "n.ipynb", &next, &version("n.ipynb")).unwrap();
        assert_eq!(kept.of("n.ipynb"), [old.as_bytes().to_vec()]);
        assert_eq!(read("n.ipynb"), notebook::to_text(&next).unwrap().into_bytes());

        let tex = "\\begin{document}\n\\end{document}\n";
        fs::write(dir.join("main.tex"), tex).unwrap();
        add_include_sync(&loc, keeper, "main.tex", "\\input{a}").unwrap();
        assert_eq!(kept.of("main.tex"), [tex.as_bytes().to_vec()]);
        assert!(String::from_utf8(read("main.tex")).unwrap().contains("\\input{a}"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn companion_notes_keep_their_earlier_text_apart_from_the_file() {
        let dir = fsutil::tests::temp_dir("note-writer");
        fs::write(dir.join("a.pdf"), "x").unwrap();
        let db = Mutex::new(db::open(&dir).unwrap());
        let save = |kept: &Kept, body: &str| save_note_sync(&db, &kept.keeper, &dir, "a.pdf", body, false).unwrap();
        let first = Kept::new(&dir);
        assert!(save(&first, "one"));
        assert!(first.note_of("a.pdf").is_empty(), "there was no note");
        assert!(!save(&first, "  "), "emptied");
        assert_eq!(first.note_of("a.pdf"), [b"one".to_vec()]);
        assert!(first.of("a.pdf").is_empty());
        // A history that can't be used never stops the note from being saved.
        let broken = Kept::broken(&dir);
        save(&broken, "two");
        save(&broken, "three");
        assert!(broken.keeper.take_notice().is_some());
        assert_eq!(db::get_file_note(&lock(&db), "a.pdf").unwrap(), "three");
        let _ = fs::remove_dir_all(&dir); // Windows: the index is still open
    }

    /// Libraries `lib` (and `other`) in a temporary folder, with a history store.
    struct Bench {
        dir: PathBuf,
        state: AppState,
        lib: PathBuf,
        other: PathBuf,
        bin: PathBuf,
    }

    impl Bench {
        fn new(tag: &str) -> Bench {
            let dir = fsutil::tests::temp_dir(tag).canonicalize().unwrap();
            let (lib, other, bin) = (dir.join("lib"), dir.join("other"), dir.join("bin"));
            for d in [&lib, &other, &bin] {
                fs::create_dir_all(d).unwrap();
            }
            let state = AppState::for_test(&dir, &[&lib, &other]);
            Bench { dir, state, lib, other, bin }
        }

        fn keeper(&self, root: u32) -> Keeper {
            keeper(&self.state, root).unwrap()
        }

        fn key(&self, root: u32) -> String {
            history::library_key(&self.state.root_string(root).unwrap()).unwrap()
        }

        /// Write a file, keeping `earlier` as a version of it, and index the library.
        fn file(&self, root: u32, rel: &str, earlier: &str, now: &str) {
            let abs = self.state.root_path(root).unwrap().join(rel);
            fs::create_dir_all(abs.parent().unwrap()).unwrap();
            self.kept(root, rel, earlier);
            fs::write(abs, now).unwrap();
            self.index(root);
        }

        fn kept(&self, root: u32, rel: &str, content: &str) {
            self.keeper(root).force(rel, content.as_bytes(), "save").unwrap();
        }

        fn index(&self, root: u32) -> (Vec<keep::Stamped>, Vec<keep::Stamped>) {
            indexer::index_root(&self.state.root_path(root).unwrap(), &self.state.db(root).unwrap(), false)
        }

        /// A full index with what `index_and_follow` does after it.
        fn reindex(&self, root: u32) {
            let path = self.state.root_path(root).unwrap();
            let (gone, fresh) = self.index(root);
            self.keeper(root).outside_changes(&gone, &fresh, |p| keep::local_stamp(&path, p), i64::MAX);
        }

        /// The versions of a file, newest first.
        fn of(&self, root: u32, rel: &str) -> Vec<String> {
            let h = &self.state.history;
            let list = h.list(&self.key(root), rel).unwrap();
            list.iter().map(|v| String::from_utf8(h.read(v.id).unwrap()).unwrap()).collect()
        }

        fn note_of(&self, root: u32, rel: &str) -> usize {
            self.state.history.list_note(&self.key(root), rel).unwrap().len()
        }

        fn trash(&self, root: u32, rel: &str) {
            let bin = self.bin.clone();
            let put = |p: &Path| fs::rename(p, bin.join(p.file_name().unwrap())).map_err(e);
            trash_entry_sync(&self.state, &self.keeper(root), root, rel.into(), put).unwrap();
        }

        /// Take `name` back out of the stand-in trash.
        fn back(&self, name: &str, rel: &str) {
            fs::rename(self.bin.join(name), self.lib.join(rel)).unwrap();
        }

        fn import(&self, root: u32, src: PathBuf, mode: &str) -> Vec<String> {
            let files = vec![src.to_string_lossy().into_owned()];
            import_local(&self.state, &self.keeper(root), root, "", files, mode).unwrap()
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn history_follows_a_rename_and_a_move_and_the_links_versions_join_it() {
        let b = Bench::new("follow-app");
        b.file(1, "target.md", "target v1", "target");
        b.file(1, "ref.md", "ref v1", "see [[target]] and [[./sub/x]]");
        b.file(1, "sub/x.md", "x v1", "x");
        b.file(1, "sub/y.md", "y v1", "see [[sub/x]]");
        b.keeper(1).note_replaced("target.md", "an old note", "a new note");

        rename_entry_sync(&b.state, &b.keeper(1), 1, "target.md".into(), "goal.md".into()).unwrap();
        assert_eq!(b.of(1, "goal.md"), ["target v1"]);
        assert_eq!(b.note_of(1, "goal.md"), 1);
        assert!(b.of(1, "target.md").is_empty());
        // The rewritten file has its earlier links in its history.
        assert_eq!(b.of(1, "ref.md"), ["see [[target]] and [[./sub/x]]", "ref v1"]);

        // Moved into a folder.
        move_entry_sync(&b.state, &b.keeper(1), 1, "ref.md".into(), "sub".into()).unwrap();
        assert_eq!(b.of(1, "sub/ref.md"), ["see [[target]] and [[./sub/x]]", "ref v1"]);

        // A folder takes everything in it along. A moved note whose own links are rewritten
        // gets that version under its new path, on top of the earlier ones.
        rename_entry_sync(&b.state, &b.keeper(1), 1, "sub".into(), "area".into()).unwrap();
        assert_eq!(b.of(1, "area/x.md").last().unwrap(), "x v1");
        assert_eq!(b.of(1, "area/y.md"), ["see [[sub/x]]", "y v1"]);
        assert_eq!(b.of(1, "area/ref.md").len(), 3);
        fs::create_dir_all(b.lib.join("top")).unwrap();
        move_entry_sync(&b.state, &b.keeper(1), 1, "area".into(), "top".into()).unwrap();
        assert_eq!(b.of(1, "top/area/ref.md").len(), 3);
        assert!(b.of(1, "area/ref.md").is_empty());

        // Only the case.
        rename_entry_sync(&b.state, &b.keeper(1), 1, "goal.md".into(), "Goal.md".into()).unwrap();
        assert_eq!(b.of(1, "Goal.md"), ["target v1"]);
        assert!(b.of(1, "goal.md").is_empty());

        // Dragged in as an import within the library.
        b.import(1, b.lib.join("top/area/x.md"), "move");
        assert_eq!(b.of(1, "x.md").last().unwrap(), "x v1");
    }

    #[test]
    fn history_goes_to_another_library_with_a_move_but_not_with_a_copy() {
        let b = Bench::new("follow-across");
        // The same path on both sides, with no tags or notes.
        b.file(1, "a.md", "a v1", "a");
        b.file(1, "dir/t.md", "t v1", "t");
        db::set_tags(&lock(&b.state.db(1).unwrap()), "dir/t.md", &["x".into()]).unwrap();

        assert_eq!(b.import(2, b.lib.join("a.md"), "copy"), ["a.md"]);
        assert_eq!(b.of(1, "a.md"), ["a v1"]);
        assert!(b.of(2, "a.md").is_empty());
        fs::remove_file(b.other.join("a.md")).unwrap();

        assert_eq!(b.import(2, b.lib.join("a.md"), "move"), ["a.md"]);
        assert_eq!(b.of(2, "a.md"), ["a v1"]);
        assert!(b.of(1, "a.md").is_empty());

        assert_eq!(b.import(2, b.lib.join("dir"), "move"), ["dir"]);
        assert_eq!(b.of(2, "dir/t.md"), ["t v1"]);
        assert!(b.of(1, "dir/t.md").is_empty());
        assert_eq!(db::get_tags(&lock(&b.state.db(2).unwrap()), "dir/t.md").unwrap().len(), 1);
    }

    #[test]
    fn a_move_out_of_a_nested_library_takes_everything_along() {
        let dir = fsutil::tests::temp_dir("nested-move").canonicalize().unwrap();
        let inner = dir.join("outer/inner");
        fs::create_dir_all(&inner).unwrap();
        let state = AppState::for_test(&dir, &[&dir.join("outer"), &inner]);
        fs::write(inner.join("a.md"), "a").unwrap();
        fs::write(dir.join("outer/b.md"), "see [[inner/a]]").unwrap();
        for root in [1, 2] {
            indexer::index_root(&state.root_path(root).unwrap(), &state.db(root).unwrap(), false);
        }
        db::set_tags(&lock(&state.db(2).unwrap()), "a.md", &["x".into()]).unwrap();
        keeper(&state, 2).unwrap().force("a.md", b"a v1", "save").unwrap();

        let from = vec![inner.join("a.md").to_string_lossy().into_owned()];
        assert_eq!(import_local(&state, &keeper(&state, 1).unwrap(), 1, "", from, "move").unwrap(), ["a.md"]);
        assert_eq!(db::get_tags(&lock(&state.db(1).unwrap()), "a.md").unwrap(), ["x"]);
        assert!(db::get_tags(&lock(&state.db(2).unwrap()), "a.md").unwrap().is_empty());
        let key = history::library_key(&state.root_string(1).unwrap()).unwrap();
        assert_eq!(state.history.list(&key, "a.md").unwrap().len(), 1);
        assert!(!fs::read_to_string(dir.join("outer/b.md")).unwrap().contains("inner/a"), "links follow a move by drag and drop");
        state.close_dbs();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn chosen_latex_main_files_follow_a_move() {
        let main = |root, scope: &str, main: &str| notedeck_types::LatexMain { root, scope: scope.into(), main: main.into() };
        let mut all = vec![main(1, "Thesis/", "Thesis/main.tex"), main(1, "Thesis2/", "Thesis2/a.tex"), main(2, "Thesis/", "Thesis/main.tex")];
        assert!(move_latex_mains(&mut all, 1, "Thesis", "old/PhD"));
        let now: Vec<_> = all.iter().map(|m| (m.scope.as_str(), m.main.as_str())).collect();
        assert_eq!(now, [("old/PhD/", "old/PhD/main.tex"), ("Thesis2/", "Thesis2/a.tex"), ("Thesis/", "Thesis/main.tex")]);
        assert!(!move_latex_mains(&mut all, 1, "nothing", "x"));
    }

    #[test]
    fn trashed_history_returns_with_the_same_file_only_and_nothing_is_lost() {
        let b = Bench::new("follow-trash");
        b.file(1, "dir/a.md", "a v1", "first a");
        b.file(1, "b.md", "b v1", "b");
        b.keeper(1).note_replaced("b.md", "an old note", "a new note");

        // Trashing that fails sets nothing aside.
        let refused = |_: &Path| Err("no trash".to_string());
        assert!(trash_entry_sync(&b.state, &b.keeper(1), 1, "b.md".into(), refused).is_err());
        assert_eq!(b.of(1, "b.md"), ["b v1"]);

        b.trash(1, "dir");
        b.trash(1, "b.md");
        assert!(b.of(1, "dir/a.md").is_empty() && b.of(1, "b.md").is_empty());
        assert_eq!(b.note_of(1, "b.md"), 0);

        // Another size: another file. So is the same size at another time.
        fs::write(b.lib.join("b.md"), "bigger").unwrap();
        b.reindex(1);
        assert!(b.of(1, "b.md").is_empty());
        fs::write(b.lib.join("b.md"), "c").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(100);
        fs::File::options().write(true).open(b.lib.join("b.md")).unwrap().set_modified(later).unwrap();
        b.reindex(1);
        assert!(b.of(1, "b.md").is_empty() && b.note_of(1, "b.md") == 0);

        // The new one gathers history of its own, then the old one returns over it.
        b.kept(1, "b.md", "new b v1");
        b.keeper(1).note_replaced("b.md", "new note", "newer");
        fs::remove_file(b.lib.join("b.md")).unwrap();
        b.back("b.md", "b.md");
        b.reindex(1);
        assert_eq!(b.of(1, "b.md"), ["new b v1", "b v1"]);
        assert_eq!(b.note_of(1, "b.md"), 2);

        // The folder, returned while nothing was watching.
        b.back("dir", "dir");
        b.reindex(1);
        assert_eq!(b.of(1, "dir/a.md"), ["a v1"]);
        b.reindex(1);
        assert_eq!(b.of(1, "dir/a.md"), ["a v1"]);
    }

    #[test]
    fn two_files_trashed_under_one_name_each_get_their_own_history_back() {
        let b = Bench::new("follow-twice");
        b.file(1, "a.md", "one v1", "one");
        b.trash(1, "a.md");
        fs::rename(b.bin.join("a.md"), b.bin.join("one.md")).unwrap();
        b.file(1, "a.md", "two v1", "two, longer");
        assert_eq!(b.of(1, "a.md"), ["two v1"]);
        b.trash(1, "a.md");
        fs::rename(b.bin.join("a.md"), b.bin.join("two.md")).unwrap();

        b.back("one.md", "a.md");
        b.reindex(1);
        assert_eq!(b.of(1, "a.md"), ["one v1"]);
        b.trash(1, "a.md");
        fs::rename(b.bin.join("a.md"), b.bin.join("one.md")).unwrap();
        b.back("two.md", "a.md");
        b.reindex(1);
        assert_eq!(b.of(1, "a.md"), ["two v1"]);

        // Both that look alike are joined: none is left behind.
        let at = fs::metadata(b.lib.join("a.md")).unwrap().modified().unwrap();
        b.trash(1, "a.md");
        fs::write(b.lib.join("a.md"), "TWO, LONGER").unwrap();
        fs::File::options().write(true).open(b.lib.join("a.md")).unwrap().set_modified(at).unwrap();
        b.kept(1, "a.md", "twin v1");
        b.trash(1, "a.md");
        b.back("a.md", "a.md");
        b.reindex(1);
        assert_eq!(b.of(1, "a.md"), ["twin v1", "two v1"]);
    }

    #[test]
    fn history_follows_another_program_and_stays_after_it_deletes() {
        let b = Bench::new("follow-outside");
        b.file(1, "a.md", "a v1", "content of a");
        // Renamed while NoteDeck was closed, without any tags or notes.
        fs::rename(b.lib.join("a.md"), b.lib.join("b.md")).unwrap();
        b.reindex(1);
        assert_eq!(b.of(1, "b.md"), ["a v1"]);
        assert!(b.of(1, "a.md").is_empty());

        // Deleted and written again, as a branch switch does.
        fs::remove_file(b.lib.join("b.md")).unwrap();
        b.reindex(1);
        assert_eq!(b.of(1, "b.md"), ["a v1"]);
        b.file(1, "b.md", "b v2", "written again");
        assert_eq!(b.of(1, "b.md"), ["b v2", "a v1"]);

        // Two candidates: no guess.
        let at = fs::metadata(b.lib.join("b.md")).unwrap().modified().unwrap();
        fs::remove_file(b.lib.join("b.md")).unwrap();
        for name in ["c.md", "d.md"] {
            fs::write(b.lib.join(name), "written again").unwrap();
            fs::File::options().write(true).open(b.lib.join(name)).unwrap().set_modified(at).unwrap();
        }
        b.reindex(1);
        assert_eq!(b.of(1, "b.md"), ["b v2", "a v1"]);
        assert!(b.of(1, "c.md").is_empty() && b.of(1, "d.md").is_empty());
    }

    #[test]
    fn a_broken_history_never_stops_a_change() {
        let b = Bench::new("follow-broken");
        b.file(1, "a.md", "a v1", "a");
        fs::remove_dir_all(b.dir.join("data/history")).unwrap();
        fs::write(b.dir.join("data/history"), "a file where the folder should be").unwrap();
        db::set_tags(&lock(&b.state.db(1).unwrap()), "a.md", &["x".into()]).unwrap();
        let tags = |root: u32, path: &str| db::get_tags(&lock(&b.state.db(root).unwrap()), path).unwrap().len();

        let keeper = b.keeper(1);
        rename_entry_sync(&b.state, &keeper, 1, "a.md".into(), "b.md".into()).unwrap();
        assert!(keeper.take_notice().unwrap().contains("could not update its version history"));
        assert_eq!(tags(1, "b.md"), 1);
        fs::create_dir(b.lib.join("sub")).unwrap();
        let keeper = b.keeper(1);
        move_entry_sync(&b.state, &keeper, 1, "b.md".into(), "sub".into()).unwrap();
        assert!(keeper.take_notice().is_none(), "told once");
        assert_eq!(tags(1, "sub/b.md"), 1);
        b.import(2, b.lib.join("sub/b.md"), "move");
        assert_eq!(tags(2, "b.md"), 1);
        b.trash(2, "b.md");
        assert!(!b.other.join("b.md").exists());
        b.reindex(2);
    }

    /// The id of the newest version of a file, or of its note.
    fn newest(b: &Bench, root: u32, rel: &str, note: bool) -> i64 {
        let h = &b.state.history;
        let list = if note { h.list_note(&b.key(root), rel) } else { h.list(&b.key(root), rel) };
        list.unwrap()[0].id
    }

    #[test]
    fn a_version_of_another_file_library_or_part_is_refused() {
        let b = Bench::new("history-owner");
        b.file(1, "a.md", "mine", "now");
        b.file(1, "b.md", "of b", "now");
        b.file(2, "a.md", "of other", "now");
        let id = newest(&b, 1, "a.md", false);
        let keeper = b.keeper(1);
        assert_eq!(keeper.version_bytes("a.md", false, id).unwrap(), b"mine");
        assert!(keeper.version_bytes("b.md", false, id).is_err());
        assert!(keeper.version_bytes("a.md", true, id).is_err());
        assert!(b.keeper(2).version_bytes("a.md", false, id).is_err());
        let loc = b.state.loc(1).unwrap();
        let now = fsutil::version(b"now");
        assert!(keeper.restore(&loc, "b.md", id, &now).is_err());
        assert!(history_copy_sync(&loc, &keeper, "b.md", id, "2026-01-01").is_err());
        assert_eq!(fs::read_to_string(b.lib.join("b.md")).unwrap(), "now");
        assert_eq!(fs::read_dir(&b.lib).unwrap().filter(|f| f.as_ref().unwrap().path().is_file()).count(), 2);
        let _ = fs::remove_dir_all(&b.dir); // Windows: the index is still open
    }

    #[test]
    fn restore_keeps_the_current_content_first_and_restores_exact_bytes() {
        let b = Bench::new("history-restore");
        let old: &[u8] = &[0, 159, 146, 150, 13, 10];
        b.keeper(1).force("d/x.bin", old, "save").unwrap();
        let id = newest(&b, 1, "d/x.bin", false);
        fs::create_dir_all(b.lib.join("d")).unwrap();
        fs::write(b.lib.join("d/x.bin"), "current").unwrap();
        let loc = b.state.loc(1).unwrap();
        let file = b.lib.join("d/x.bin");

        // Changed since it was compared: refused, nothing kept.
        let err = b.keeper(1).restore(&loc, "d/x.bin", id, &fsutil::version(b"stale")).unwrap_err();
        assert_eq!(err, format!("{CONFLICT_PREFIX}{}", fsutil::version(b"current")));
        assert!(b.keeper(1).restore(&loc, "d/x.bin", id, "").unwrap_err().starts_with(CONFLICT_PREFIX));
        assert_eq!(fs::read(&file).unwrap(), b"current");
        assert_eq!(b.state.history.list(&b.key(1), "d/x.bin").unwrap().len(), 1);

        b.keeper(1).restore(&loc, "d/x.bin", id, &fsutil::version(b"current")).unwrap();
        assert_eq!(fs::read(&file).unwrap(), old);
        let list = b.state.history.list(&b.key(1), "d/x.bin").unwrap();
        assert_eq!(list[0].reason, "restore");
        assert_eq!(b.state.history.read(list[0].id).unwrap(), b"current");

        // A file that is gone is created again, folder included.
        fs::remove_dir_all(b.lib.join("d")).unwrap();
        assert!(b.keeper(1).restore(&loc, "d/x.bin", id, &fsutil::version(old)).unwrap_err().starts_with(CONFLICT_PREFIX));
        assert!(!file.exists());
        b.keeper(1).restore(&loc, "d/x.bin", id, "").unwrap();
        assert_eq!(fs::read(&file).unwrap(), old);
        fs::remove_dir_all(&b.dir).unwrap();
    }

    #[test]
    fn restore_does_nothing_when_the_history_cannot_keep_the_current_file() {
        let dir = fsutil::tests::temp_dir("history-blocked");
        let loc = Loc::Local(dir.clone());
        let kept = Kept::new(&dir);
        kept.keeper.force("a.md", b"old", "save").unwrap();
        let id = kept.history.list(&history::library_key(&dir.to_string_lossy()).unwrap(), "a.md").unwrap()[0].id;
        fs::write(dir.join("a.md"), "current").unwrap();
        let expected = fsutil::version(b"current");
        kept.refuse(b"current");
        let err = kept.next_command().restore(&loc, "a.md", id, &expected).unwrap_err();
        assert!(err.contains("nothing was restored"), "{err}");
        assert!(kept.limited(4).restore(&loc, "a.md", id, &expected).is_err(), "too large to keep");
        assert_eq!(fs::read_to_string(dir.join("a.md")).unwrap(), "current");
        let broken = Kept::broken(&dir);
        assert!(broken.keeper.restore(&loc, "a.md", id, &expected).is_err());
        assert_eq!(fs::read_to_string(dir.join("a.md")).unwrap(), "current");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_saved_copy_never_overwrites() {
        let b = Bench::new("history-copy");
        b.file(1, "d/a.md", "old", "now");
        let id = newest(&b, 1, "d/a.md", false);
        let loc = b.state.loc(1).unwrap();
        let stamp = "2026-12-22 14.05";
        let first = history_copy_sync(&loc, &b.keeper(1), "d/a.md", id, stamp).unwrap();
        assert_eq!(first, "d/a (2026-12-22 14.05).md");
        fs::write(b.lib.join(&first), "edited since").unwrap();
        let second = history_copy_sync(&loc, &b.keeper(1), "d/a.md", id, stamp).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(b.lib.join(&first)).unwrap(), "edited since");
        assert_eq!(fs::read_to_string(b.lib.join(&second)).unwrap(), "old");
        assert_eq!(fs::read_to_string(b.lib.join("d/a.md")).unwrap(), "now");
        assert!(history_copy_sync(&loc, &b.keeper(1), "d/a.md", id, "../x").is_err());
        let _ = fs::remove_dir_all(&b.dir); // Windows: the index is still open
    }

    #[test]
    fn a_note_is_restored_after_its_current_text_is_kept() {
        let dir = fsutil::tests::temp_dir("note-restore");
        fs::write(dir.join("a.pdf"), "x").unwrap();
        let db = Mutex::new(db::open(&dir).unwrap());
        let kept = Kept::new(&dir);
        kept.keeper.force_note("a.pdf", b"first", "save").unwrap();
        let key = history::library_key(&dir.to_string_lossy()).unwrap();
        let id = kept.history.list_note(&key, "a.pdf").unwrap()[0].id;
        db::save_file_note(&mut lock(&db), "a.pdf", "second").unwrap();
        let restore = |k: &Keeper, expected: &str| restore_note_sync(&db, k, &dir, "a.pdf", id, expected, false);
        let note = || db::get_file_note(&lock(&db), "a.pdf").unwrap();

        assert!(restore(&kept.keeper, &fsutil::version(b"stale")).unwrap_err().starts_with(CONFLICT_PREFIX));
        kept.refuse(b"second");
        assert!(restore(&kept.next_command(), &fsutil::version(b"second")).is_err());
        assert_eq!(note(), "second");
        db::save_file_note(&mut lock(&db), "a.pdf", "third").unwrap();
        restore(&kept.next_command(), &fsutil::version(b"third")).unwrap();
        assert_eq!(note(), "first");
        assert_eq!(kept.note_of("a.pdf"), [b"third".to_vec(), b"first".to_vec()]);
        assert!(kept.of("a.pdf").is_empty());
        let _ = fs::remove_dir_all(&dir); // Windows: the index is still open
    }

    #[test]
    fn history_limits_are_clamped() {
        let mut c = Config::default();
        assert!(!set_history_limits(&mut c, None, None));
        assert!(!set_history_limits(&mut c, Some(30), Some(1024)));
        assert!(set_history_limits(&mut c, Some(u32::MAX), Some(u32::MAX)));
        assert_eq!((c.history_days, c.history_max_mb), (MAX_HISTORY_DAYS, MAX_HISTORY_MB));
        assert!(set_history_limits(&mut c, Some(0), Some(0)));
        assert_eq!((c.history_days, c.history_max_mb), (0, 0));
    }

    #[test]
    fn a_preview_compares_text_and_leaves_binary_alone() {
        let p = preview("a.md", b"one\ntwo".to_vec(), Some(b"one\nTWO".to_vec()));
        assert_eq!(p.text.as_deref(), Some("one\ntwo"));
        assert!(!p.same && !p.cut && p.diff.iter().any(|l| l.tag == '-' && l.text == "two"));
        assert_eq!(p.current, fsutil::version(b"one\nTWO"));
        let gone = preview("a.md", b"x".to_vec(), None);
        assert_eq!((gone.current.as_str(), gone.diff.len()), ("", 1));
        let bin = preview("a.xlsx", vec![80, 75, 0, 3], Some(b"new".to_vec()));
        assert!(bin.text.is_none() && bin.diff.is_empty());
        let long = preview("a.txt", "l\n".repeat(3000).into_bytes(), Some(Vec::new()));
        assert!(long.cut && long.diff.len() == HISTORY_PREVIEW_LINES + 1);
        assert_eq!(long.text.unwrap().lines().count(), HISTORY_PREVIEW_LINES);
    }
}
