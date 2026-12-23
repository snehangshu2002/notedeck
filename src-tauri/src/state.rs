//! Application state: configuration (library roots, settings) and per-root databases.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use tauri::{AppHandle, Manager};

use crate::db;
use crate::drafts::Drafts;
use crate::fsutil;
use crate::history::{History, Limits};
use crate::remote::{self, RemoteLib, RemoteSpec};
use crate::watcher::WatchHandle;

pub type Db = Arc<Mutex<Connection>>;

// Config, Root and TabRef cross the IPC boundary and live in `notedeck-types`.
pub use notedeck_types::{Config, Root};

pub struct AppState {
    pub config: Mutex<Config>,
    config_path: PathBuf,
    pub cache_dir: PathBuf,
    data_dir: PathBuf,
    /// Earlier versions of the files of all libraries.
    pub history: Arc<History>,
    /// Unsaved editor content, for crash recovery.
    pub drafts: Arc<Drafts>,
    /// Where Google sync keeps `sync.db`, so that links follow files the app moves.
    pub google_data: std::sync::OnceLock<PathBuf>,
    /// Something to tell the user once the window is up.
    pub notice: Mutex<Option<String>>,
    dbs: Mutex<HashMap<u32, Db>>,
    pub watchers: Mutex<HashMap<u32, WatchHandle>>,
    remotes: Mutex<HashMap<u32, Arc<RemoteLib>>>,
}

/// The `identifier` of tauri.conf.json: it names the config, data and cache folders.
pub const APP_ID: &str = "dev.notedeck.app";

/// The app's own folders.
#[derive(Clone, Debug)]
pub struct AppDirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}

impl AppDirs {
    pub fn of(app: &AppHandle) -> Result<Self, String> {
        if let Some(d) = Self::for_testing() {
            return Ok(d);
        }
        let p = app.path();
        let s = |e: tauri::Error| e.to_string();
        Ok(AppDirs {
            config: p.app_config_dir().map_err(s)?,
            data: p.app_data_dir().map_err(s)?,
            cache: p.app_cache_dir().map_err(s)?,
        })
    }

    /// The same folders, found without a running app.
    pub fn outside_app() -> Option<Self> {
        Self::for_testing().or_else(|| {
            Some(AppDirs {
                config: dirs::config_dir()?.join(APP_ID),
                data: dirs::data_dir()?.join(APP_ID),
                cache: dirs::cache_dir()?.join(APP_ID),
            })
        })
    }

    /// Debug builds: `NOTEDECK_HOME=<folder>` keeps a test run away from the real settings.
    fn for_testing() -> Option<Self> {
        #[cfg(debug_assertions)]
        if let Some(home) = std::env::var_os("NOTEDECK_HOME").filter(|h| !h.is_empty()) {
            let home = PathBuf::from(home);
            return Some(AppDirs { config: home.join("config"), data: home.join("data"), cache: home.join("cache") });
        }
        None
    }
}

/// Where a library lives.
#[derive(Clone)]
pub enum Loc {
    Local(PathBuf),
    Remote(Arc<RemoteLib>),
}

impl AppState {
    pub fn load(app: &AppHandle) -> Result<Self, String> {
        let dirs = AppDirs::of(app)?;
        std::fs::create_dir_all(&dirs.config).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&dirs.cache).map_err(|e| e.to_string())?;
        let (config, notice) = load_config(&dirs.config.join("config.json"))?;
        let state = Self::with(config, &dirs);
        *state.notice.lock().unwrap_or_else(|e| e.into_inner()) = notice;
        Ok(state)
    }

    /// A state for a process without the app (`notedeck --mcp`), from a config that was already
    /// read. Such a process must not call `save_config`: the file belongs to the app.
    pub fn with(config: Config, dirs: &AppDirs) -> Self {
        AppState {
            config: Mutex::new(config),
            config_path: dirs.config.join("config.json"),
            cache_dir: dirs.cache.clone(),
            history: Arc::new(History::new(dirs.data.join("history"))),
            drafts: Arc::new(Drafts::new(dirs.data.join("drafts"))),
            data_dir: dirs.data.clone(),
            google_data: Default::default(),
            notice: Mutex::new(None),
            dbs: Mutex::new(HashMap::new()),
            watchers: Mutex::new(HashMap::new()),
            remotes: Mutex::new(HashMap::new()),
        }
    }

    /// A state with local libraries `roots` (ids from 1) and everything else under `dir`.
    #[cfg(test)]
    pub fn for_test(dir: &Path, roots: &[&Path]) -> Self {
        let roots = (1..).zip(roots).map(|(id, p)| Root { id, path: p.to_string_lossy().into_owned(), name: format!("{id}") });
        AppState {
            config: Mutex::new(Config { roots: roots.collect(), ..Config::default() }),
            config_path: dir.join("config.json"),
            cache_dir: dir.join("cache"),
            history: Arc::new(History::new(dir.join("data/history"))),
            drafts: Arc::new(Drafts::new(dir.join("data/drafts"))),
            data_dir: dir.join("data"),
            google_data: Default::default(),
            notice: Mutex::new(None),
            dbs: Mutex::new(HashMap::new()),
            watchers: Mutex::new(HashMap::new()),
            remotes: Mutex::new(HashMap::new()),
        }
    }

    /// The app's data folder.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn save_config(&self) -> Result<(), String> {
        let cfg = self.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let json = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
        fsutil::atomic_write(&self.config_path, json.as_bytes())
    }

    pub fn roots(&self) -> Vec<Root> {
        self.config.lock().unwrap_or_else(|e| e.into_inner()).roots.clone()
    }

    pub fn history_limits(&self) -> Limits {
        Limits::of(&self.config.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn root_string(&self, id: u32) -> Result<String, String> {
        self.config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .roots
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.path.clone())
            .ok_or_else(|| format!("Unknown library #{id}"))
    }

    pub fn is_remote(&self, id: u32) -> bool {
        self.root_string(id).map(|p| remote::is_remote(&p)).unwrap_or(false)
    }

    /// Folder of a local library. SSH libraries have none: features that only work on
    /// local folders get this error instead of touching some unrelated local path.
    pub fn root_path(&self, id: u32) -> Result<PathBuf, String> {
        let p = self.root_string(id)?;
        if remote::is_remote(&p) {
            return Err("This isn't available for libraries opened over SSH yet".into());
        }
        Ok(PathBuf::from(p))
    }

    /// The SSH library `id`, if it is one (created on first use).
    pub fn remote(&self, id: u32) -> Option<Arc<RemoteLib>> {
        let p = self.root_string(id).ok()?;
        if !remote::is_remote(&p) {
            return None;
        }
        let mut g = self.remotes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = g.get(&id) {
            return Some(r.clone());
        }
        let spec = RemoteSpec::parse(&p)?;
        let lib = Arc::new(RemoteLib::new(id, spec, &self.cache_dir, &self.data_dir));
        g.insert(id, lib.clone());
        Some(lib)
    }

    pub fn loc(&self, id: u32) -> Result<Loc, String> {
        if let Some(r) = self.remote(id) {
            return Ok(Loc::Remote(r));
        }
        Ok(Loc::Local(self.root_path(id)?))
    }

    /// Local folder holding the library's `.notedeck` data (index, meta.json, companion
    /// notes): the library itself, or a private folder in the app's data for SSH libraries.
    pub fn meta_root(&self, id: u32) -> Result<PathBuf, String> {
        match self.loc(id)? {
            Loc::Local(p) => Ok(p),
            Loc::Remote(r) => {
                r.ensure_local()?;
                Ok(r.local.clone())
            }
        }
    }

    /// Join a library-relative path (always '/'-separated) onto the root,
    /// refusing anything that could escape the root.
    pub fn resolve(&self, id: u32, rel: &str) -> Result<PathBuf, String> {
        let root = self.root_path(id)?;
        safe_join(&root, rel)
    }

    /// Like `resolve`, but a link as the last part stays that link: for renaming, moving and
    /// deleting, which must act on the entry the user sees and not on what it points to.
    pub fn resolve_entry(&self, id: u32, rel: &str) -> Result<PathBuf, String> {
        entry_path(&self.root_path(id)?, rel)
    }

    /// Whether tags and notes of library `id` are also kept in files next to the user's own: never
    /// on a server.
    pub fn adjacent_for(&self, id: u32) -> bool {
        self.adjacent_sidecars() && !self.is_remote(id)
    }

    pub fn adjacent_sidecars(&self) -> bool {
        self.config.lock().unwrap_or_else(|e| e.into_inner()).adjacent_sidecars
    }

    pub fn db(&self, id: u32) -> Result<Db, String> {
        let mut dbs = self.dbs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(db) = dbs.get(&id) {
            return Ok(db.clone());
        }
        let root = self.meta_root(id)?;
        // Opening the index makes its folder: that must not bring back a library that was moved
        // away or is on a disk that isn't there, or new notes would go into the empty copy.
        if !root.is_dir() {
            return Err(format!("The library folder is missing: {}", root.display()));
        }
        let adjacent = self.adjacent_for(id);
        let conn = db::open_with_sidecars(&root, adjacent).map_err(|e| format!("Cannot open index: {e}"))?;
        let db = Arc::new(Mutex::new(conn));
        dbs.insert(id, db.clone());
        Ok(db)
    }

    /// Close every library database: Windows can't move a folder while one is open in it.
    #[cfg(test)]
    pub fn close_dbs(&self) {
        self.dbs.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// A `RemoteLib` that isn't one of the libraries, to try out a connection.
    pub fn probe(&self, spec: RemoteSpec) -> RemoteLib {
        RemoteLib::new(0, spec, &self.cache_dir, &self.data_dir)
    }

    /// The user is back: look at the SSH libraries now.
    pub fn look_at_remotes(&self) {
        for lib in lock(&self.remotes).values() {
            lib.look_now();
        }
    }

    /// Close a library. What the user wrote about an SSH library's files (tags, companion notes,
    /// highlights) exists only on this computer: it is kept, and returned here as the folder to
    /// delete if the user asked for that.
    pub fn drop_root(&self, id: u32) -> Option<PathBuf> {
        self.dbs.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        self.watchers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        let r = self.remotes.lock().unwrap_or_else(|e| e.into_inner()).remove(&id)?;
        r.stop();
        r.clear_files();
        Some(r.local.clone())
    }
}

impl Loc {
    /// A local file holding `rel`: the file itself, or a copy fetched from the server.
    /// May use the network: call it off the main thread.
    pub fn local_file(&self, rel: &str) -> Result<PathBuf, String> {
        match self {
            Loc::Local(root) => safe_join(root, rel),
            Loc::Remote(r) => r.stage(rel),
        }
    }

    /// Folder that plays the library root for tools that need local files (LaTeX, kernels).
    pub fn work_root(&self) -> PathBuf {
        match self {
            Loc::Local(root) => root.clone(),
            Loc::Remote(r) => r.files_dir(),
        }
    }

    pub fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
        match self {
            Loc::Local(root) => std::fs::read(safe_join(root, rel)?).map_err(|e| e.to_string()),
            Loc::Remote(r) => r.read(rel),
        }
    }

    /// The file's bytes, or `None` when it doesn't exist.
    pub fn read_opt(&self, rel: &str) -> Result<Option<Vec<u8>>, String> {
        match self {
            Loc::Local(root) => fsutil::read_opt(&safe_join(root, rel)?),
            Loc::Remote(r) => r.read_opt(rel),
        }
    }

    /// Replace a file in one step and return its new version. With `expected` (the version the
    /// caller read), a file changed by someone else since is left alone (`CONFLICT_PREFIX`).
    pub fn save(&self, rel: &str, data: &[u8], expected: Option<&str>) -> Result<String, String> {
        match self {
            Loc::Local(root) => fsutil::save(&safe_join(root, rel)?, data, expected),
            Loc::Remote(r) => r.save(rel, data, expected),
        }
    }

    /// `save` that also returns what was stored just before (`None`: no file, or it could not
    /// be read), for the version history. An SSH file is read only once.
    pub fn save_replacing(&self, rel: &str, data: &[u8], expected: Option<&str>) -> Result<(String, Option<Vec<u8>>), String> {
        match self {
            Loc::Local(root) => {
                // Reading is for the history only: the save does its own check.
                let old = fsutil::read_opt(&safe_join(root, rel)?).ok().flatten();
                Ok((self.save(rel, data, expected)?, old))
            }
            Loc::Remote(r) => r.save_replacing(rel, data, expected),
        }
    }

    /// `save` for text, refusing to replace a file that isn't UTF-8: the editor only had an
    /// approximation of it.
    ///
    /// Also returns the content read just before saving (`None`: there was no file), for the
    /// version history.
    pub fn save_text_replacing(&self, rel: &str, text: &str, expected: Option<&str>) -> Result<(String, Option<Vec<u8>>), String> {
        let old = self.read_opt(rel)?.map(fsutil::utf8).transpose()?;
        let version = self.save(rel, text.as_bytes(), expected)?;
        Ok((version, old.map(String::into_bytes)))
    }

    #[cfg(test)]
    pub fn save_text(&self, rel: &str, text: &str, expected: Option<&str>) -> Result<String, String> {
        self.save_text_replacing(rel, text, expected).map(|(version, _)| version)
    }
}

/// Read the settings. A file that can't be read is set aside, never just replaced by defaults:
/// it holds the list of libraries. Then the last good copy is used, if there is one.
fn load_config(path: &Path) -> Result<(Config, Option<String>), String> {
    let good = path.with_extension("json.bak");
    let err = match fsutil::read_opt(path) {
        Ok(None) if !good.exists() => return Ok((Config::default(), None)), // first start
        Ok(None) => "it is missing".to_string(),
        Ok(Some(bytes)) => match serde_json::from_slice::<Config>(&bytes) {
            Ok(c) => {
                let _ = fsutil::atomic_write(&good, &bytes);
                return Ok((c, None));
            }
            Err(e) => {
                let stem = path.with_extension(format!("broken-{}.json", db::now()));
                std::fs::copy(path, &stem).map_err(|e| format!("The settings file is damaged and can't be set aside: {e}"))?;
                format!("{e}. The damaged file was kept as {}", stem.display())
            }
        },
        Err(e) => return Err(format!("Cannot read the settings file {}: {e}", path.display())),
    };
    let saved = std::fs::read(&good).ok().and_then(|b| serde_json::from_slice::<Config>(&b).ok());
    let what = if saved.is_some() { "The settings from the last good start are used" } else { "Default settings are used, so add your libraries again" };
    let msg = format!("The settings file could not be read: {err}.\n\n{what}. Your notes are not affected.");
    Ok((saved.unwrap_or_default(), Some(msg)))
}

/// Resolve `path` to its canonical location even if trailing segments don't exist yet,
/// walking up to the nearest existing ancestor and re-appending missing components.
pub(crate) fn canonicalize_allow_missing(path: &Path) -> Result<PathBuf, String> {
    let mut missing = Vec::new();
    let mut cur = path;
    loop {
        match cur.symlink_metadata() {
            Ok(_) => {
                // Rejects dangling symlinks and symlink loops rather than trusting link names.
                let mut out = cur.canonicalize().map_err(|_| "Invalid path".to_string())?;
                for part in missing.into_iter().rev() {
                    out.push(part);
                }
                return Ok(out);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = cur.file_name() else {
                    return Err("Invalid path".into());
                };
                missing.push(name.to_os_string());
                cur = cur.parent().ok_or_else(|| "Invalid path".to_string())?;
            }
            Err(_) => return Err("Invalid path".into()),
        }
    }
}

pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let canonical_root = root.canonicalize().map_err(|_| "Invalid library root".to_string())?;
    let rel = rel.trim_matches('/');
    let mut out = canonical_root.clone();
    if rel.is_empty() {
        return Ok(canonical_root);
    }
    for part in Path::new(rel).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return Err("Invalid path".into()),
        }
    }
    let resolved = canonicalize_allow_missing(&out)?;
    if !resolved.starts_with(&canonical_root) {
        return Err("Path escapes library root".into());
    }
    Ok(resolved)
}

/// Path of the entry `rel` in `root`, not following it if it is a link. Never `root` itself.
fn entry_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim_matches('/');
    let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(n)), None) => Ok(safe_join(root, dir)?.join(n)),
        _ => Err("Invalid path".into()),
    }
}

/// Convert an absolute path inside `root` into a '/'-separated relative path.
pub fn to_rel(root: &Path, abs: &Path) -> Option<String> {
    let owned;
    let rel = match abs.strip_prefix(root) {
        Ok(r) => r,
        Err(_) => {
            let c_root = root.canonicalize().ok()?;
            owned = canonicalize_allow_missing(abs).ok()?;
            owned.strip_prefix(&c_root).ok()?
        }
    };
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(p) => Some(p.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    Some(parts.join("/"))
}

/// Lock `m`, also after a thread panicked while it held the lock.
pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-state-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_library_folder_is_not_made_again() {
        let dir = temp_dir("missing");
        let (lib, away) = (dir.join("lib"), dir.join("away"));
        fs::create_dir_all(&lib).unwrap();
        fs::rename(&lib, &away).unwrap();
        let state = AppState::for_test(&dir, &[&lib]);
        assert!(state.db(1).err().unwrap().contains("missing"));
        assert!(!lib.exists());
        fs::rename(&away, &lib).unwrap();
        assert!(state.db(1).is_ok(), "it works again once the folder is back");
        drop(state);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn config_deserializes_legacy_json_with_defaults() {
        let cfg: Config = serde_json::from_str(r#"{"roots":[],"next_id":2,"theme":"dark","font_size":16,"sidebar_width":300}"#).unwrap();
        assert!(cfg.autosave);
        assert_eq!(cfg.default_editor_mode, "view");
        assert!(cfg.open_tabs.is_empty());
        assert_eq!(cfg.latex_engine, "auto");
        assert!(!cfg.adjacent_sidecars);
    }

    #[test]
    fn an_old_config_gets_the_history_limits() {
        let cfg: Config = serde_json::from_str(r#"{"roots":[],"next_id":2,"theme":"dark","latex_mains":[]}"#).unwrap();
        assert_eq!((cfg.history_days, cfg.history_max_mb), (30, 1024));
    }

    #[test]
    fn a_broken_config_is_kept_and_the_last_good_one_used() {
        let dir = temp_dir("config");
        let path = dir.join("config.json");
        assert!(load_config(&path).unwrap().1.is_none(), "a first start is not a problem");

        fs::write(&path, r#"{"roots":[{"id":1,"path":"/notes","name":"Notes"}],"next_id":2,"theme":"dark","font_size":16,"sidebar_width":300}"#).unwrap();
        assert_eq!(load_config(&path).unwrap().0.roots.len(), 1);

        fs::write(&path, r#"{"roots":[{"id":1,"pa"#).unwrap();
        let (cfg, notice) = load_config(&path).unwrap();
        assert_eq!(cfg.roots.len(), 1, "the library list survives");
        assert!(notice.unwrap().contains("last good start"));
        let kept = fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).find(|e| e.file_name().to_string_lossy().contains("broken")).unwrap();
        assert!(fs::read_to_string(kept.path()).unwrap().ends_with("\"pa"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn text_that_is_not_utf8_is_never_overwritten() {
        let dir = temp_dir("latin1");
        fs::write(dir.join("old.txt"), b"caf\xe9").unwrap();
        let loc = Loc::Local(dir.clone());
        assert!(loc.save_text("old.txt", "caf\u{fffd}!", None).is_err());
        assert_eq!(fs::read(dir.join("old.txt")).unwrap(), b"caf\xe9");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn safe_join_allows_nonexistent_child_inside_root() {
        let root = temp_dir("valid");
        let joined = safe_join(&root, "nested/new-folder/note.md").unwrap();
        assert_eq!(joined, root.canonicalize().unwrap().join("nested/new-folder/note.md"));
        assert!(safe_join(&root, "../escape.md").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn safe_join_blocks_symlink_escape_and_handles_symlinked_root() {
        use std::os::unix::fs::symlink;

        let base = temp_dir("sym");
        let root = base.join("lib");
        let outside = base.join("outside");
        let root_link = base.join("lib-link");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "nope").unwrap();
        fs::write(root.join("ok.md"), "yes").unwrap();
        symlink(&outside, root.join("escape-dir")).unwrap();
        symlink(outside.join("secret.txt"), root.join("escape-file.txt")).unwrap();
        symlink(outside.join("missing.txt"), root.join("dangling-escape.txt")).unwrap();
        symlink(&root, &root_link).unwrap();

        assert!(safe_join(&root, "escape-file.txt").is_err());
        assert!(safe_join(&root, "escape-dir/secret.txt").is_err());
        assert!(safe_join(&root, "escape-dir/new/child.txt").is_err());
        assert!(safe_join(&root, "dangling-escape.txt").is_err());

        // Symlinked root itself resolves cleanly and round-trips through to_rel.
        let ok = safe_join(&root_link, "ok.md").unwrap();
        assert_eq!(ok, root.canonicalize().unwrap().join("ok.md"));
        assert_eq!(to_rel(&root_link, &ok), Some("ok.md".into()));
        let created = safe_join(&root_link, "sub/new.md").unwrap();
        assert_eq!(to_rel(&root_link, &created), Some("sub/new.md".into()));

        // The entry itself, whatever it points to; never the library or something above it.
        for link in ["escape-dir", "dangling-escape.txt"] {
            assert_eq!(entry_path(&root, link).unwrap(), root.canonicalize().unwrap().join(link));
        }
        for bad in ["", "/", ".", "..", "sub/..", "escape-dir/secret.txt", "../lib"] {
            assert!(entry_path(&root, bad).is_err(), "{bad}");
        }

        // Safe intra-root symlink still allowed.
        symlink(root.join("ok.md"), root.join("alias.md")).unwrap();
        assert_eq!(safe_join(&root, "alias.md").unwrap(), root.canonicalize().unwrap().join("ok.md"));

        let _ = fs::remove_dir_all(&base);
    }
}
