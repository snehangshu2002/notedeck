//! Libraries on another machine, reached over SSH (SFTP). Nothing is mirrored: the tree,
//! reads and writes go to the server each time. Library roots of this kind are stored as
//! `ssh://[user@]host[:port]/path` (`/~/notes` is relative to the remote home folder).
//!
//! Some features need a local file (search indexing, Word/PowerPoint/spreadsheet parsing,
//! LaTeX compiles). For those a file is fetched on demand into a read cache under the app's
//! cache folder (`stage`); edits always go straight back to the server.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter, Manager};

use crate::state::lock;
use crate::fsutil;
use crate::history::Keeper;
use crate::library::{is_hidden, kind_of};
use crate::sftp::{Attrs, Sftp, SftpError, SshTarget};
use crate::state::{AppState, Db};
use notedeck_types::Node;

/// How often an open SSH library is checked for changes made elsewhere.
const POLL_EVERY: Duration = Duration::from_secs(4);
/// The same while no window of the app is in use.
const POLL_IDLE: Duration = Duration::from_secs(30);
const POLL_DOWN: Duration = Duration::from_secs(16);
const POLL_DOWN_IDLE: Duration = Duration::from_secs(120);
/// Largest tree listed (entries); deeper or bigger trees are cut off.
const MAX_ENTRIES: usize = 20_000;
const MAX_DEPTH: usize = 32;
/// Text-like files up to this size are fetched for the search index.
const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;

pub fn is_remote(path: &str) -> bool {
    path.starts_with("ssh://")
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteSpec {
    /// `host` or `user@host` (anything `ssh` accepts, including config aliases).
    pub dest: String,
    pub port: Option<u16>,
    /// Folder on the server: absolute, or starting with `~` for the home folder.
    pub path: String,
}

impl RemoteSpec {
    /// Parse `ssh://[user@]host[:port]/path`, or scp style `[user@]host:path`.
    pub fn parse(s: &str) -> Option<RemoteSpec> {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix("ssh://") {
            let (auth, path) = match rest.find('/') {
                Some(i) => (&rest[..i], &rest[i..]),
                None => (rest, "/~"),
            };
            let (dest, port) = match auth.rsplit_once(':') {
                Some((d, p)) if !p.is_empty() => (d, Some(p.parse::<u16>().ok()?)),
                Some((d, _)) => (d, None),
                None => (auth, None),
            };
            // `/~/notes` means `~/notes`.
            let path = match path.strip_prefix("/~") {
                Some(r) => format!("~{r}"),
                None => path.to_string(),
            };
            return Self::checked(dest, port, &path);
        }
        // scp style: host:path (not a Windows drive letter like C:\).
        let (dest, path) = s.split_once(':')?;
        if dest.len() <= 1 || dest.contains('/') || dest.contains('\\') {
            return None;
        }
        let path = if path.is_empty() { "~".to_string() } else if path.starts_with('/') || path.starts_with('~') { path.to_string() } else { format!("~/{path}") };
        Self::checked(dest, None, &path)
    }

    fn checked(dest: &str, port: Option<u16>, path: &str) -> Option<RemoteSpec> {
        let dest = dest.trim();
        // `dest` becomes an ssh argument: refuse anything that could read as an option.
        if dest.is_empty()
            || dest.starts_with('-')
            || dest.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '\'' | '"' | ';' | '&' | '|' | '`' | '$'))
        {
            return None;
        }
        let path = path.trim_end_matches('/');
        let path = if path.is_empty() { "/" } else { path };
        if path.chars().any(|c| c.is_control()) {
            return None;
        }
        Some(RemoteSpec { dest: dest.to_string(), port, path: path.to_string() })
    }

    pub fn url(&self) -> String {
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        let path = match self.path.strip_prefix('~') {
            Some(r) => format!("/~{r}"),
            None => self.path.clone(),
        };
        format!("ssh://{}{port}{path}", self.dest)
    }

    /// Folder name for data kept about this address: readable, and unique through the hash.
    fn local_key(&self) -> String {
        let h = fsutil::fnv1a(self.url().as_bytes());
        let host: String = self.dest.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '_' }).take(60).collect();
        format!("{host}-{h:016x}")
    }

    /// Display name for a new library: the last folder name, with the host.
    pub fn default_name(&self) -> String {
        let leaf = self.path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        let leaf = if leaf.is_empty() || leaf == "~" { "home" } else { leaf };
        let host = self.dest.rsplit('@').next().unwrap_or(&self.dest);
        format!("{leaf} ({host})")
    }
}

/// Validate a library-relative path ('/'-separated) and return its components.
pub fn rel_parts(rel: &str) -> Result<Vec<&str>, String> {
    let rel = rel.trim_matches('/');
    if rel.is_empty() {
        return Ok(vec![]);
    }
    let mut out = Vec::new();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => return Err("Invalid path".into()),
            p if p.contains('\\') || p.chars().any(|c| c.is_control()) => return Err("Invalid path".into()),
            p => out.push(p),
        }
    }
    Ok(out)
}

/// Quote a string for a POSIX shell (the remote login shell runs git and the relay).
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Folder for OpenSSH connection-sharing sockets: short enough for a Unix socket path.
pub fn control_dir(cache_dir: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        return None; // Windows OpenSSH has no ControlMaster.
    }
    let name = format!("nd-ssh-{}", user_tag());
    let mut candidates = vec![cache_dir.join("ssh"), std::env::temp_dir().join(&name)];
    // Both are too long on macOS, whose temporary folder is deep below /var/folders.
    if cfg!(target_os = "macos") {
        candidates.push(Path::new("/tmp").join(&name));
    }
    for dir in candidates {
        // %C expands to 40 hex characters; sun_path holds about 104 bytes.
        if dir.as_os_str().len() + 42 > 100 {
            continue;
        }
        if std::fs::create_dir_all(&dir).is_ok() && make_private(&dir) {
            return Some(dir);
        }
    }
    None
}

/// Close `dir` to other users. False if it is somebody else's folder, or a link.
#[cfg(unix)]
fn make_private(dir: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    // SAFETY: getuid has no preconditions.
    let mine = |m: std::fs::Metadata| m.is_dir() && m.uid() == unsafe { libc::getuid() };
    dir.symlink_metadata().is_ok_and(mine) && std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).is_ok()
}

#[cfg(not(unix))]
fn make_private(_dir: &Path) -> bool {
    true
}

#[cfg(unix)]
fn user_tag() -> String {
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }.to_string()
}

#[cfg(not(unix))]
fn user_tag() -> String {
    "u".into()
}

/// One SSH library: a lazily (re)connected SFTP session plus the last listing of its tree.
pub struct RemoteLib {
    pub id: u32,
    pub spec: RemoteSpec,
    pub target: SshTarget,
    conn: Mutex<Option<Arc<Sftp>>>,
    base: Mutex<Option<String>>,
    /// Local folder of this library's index, tags, companion notes and highlights. They exist
    /// nowhere else, so it is in the app's data folder and named after the library's address:
    /// opening the same address again finds them.
    pub local: PathBuf,
    /// Copies fetched from the server (`stage`), in the app's cache folder.
    files: PathBuf,
    /// Where `local` used to be (the cache folder, by library number).
    old_local: PathBuf,
    tree: Mutex<Option<Vec<Node>>>,
    stopped: AtomicBool,
    /// The poller rests here; true ends the rest early.
    nudged: (Mutex<bool>, Condvar),
    /// Held from the version check to the write, so two saves in this app (an editor's and a
    /// captured line's) can't both pass the check.
    saving: Mutex<()>,
}

impl RemoteLib {
    pub fn new(id: u32, spec: RemoteSpec, cache_dir: &Path, data_dir: &Path) -> RemoteLib {
        let key = spec.local_key();
        let target = SshTarget::new(spec.dest.clone(), spec.port, control_dir(cache_dir));
        RemoteLib {
            id,
            spec,
            target,
            conn: Mutex::new(None),
            base: Mutex::new(None),
            local: data_dir.join("remote").join(&key),
            files: cache_dir.join("remote").join(&key).join("files"),
            old_local: cache_dir.join("remote").join(id.to_string()),
            tree: Mutex::new(None),
            stopped: AtomicBool::new(false),
            nudged: Default::default(),
            saving: Mutex::new(()),
        }
    }

    /// Use `password` for this session (None: keys and ssh-agent only) and reconnect.
    pub fn set_password(&self, password: Option<String>) {
        self.target.set_password(password);
        *self.conn.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        *self.conn.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.look_now();
    }

    /// Have the poller look at once: the user came back, or the library is closed.
    pub fn look_now(&self) {
        *lock(&self.nudged.0) = true;
        self.nudged.1.notify_all();
    }

    fn rest(&self, time: Duration) {
        let nudged = self.nudged.1.wait_timeout_while(lock(&self.nudged.0), time, |n| !*n);
        *nudged.unwrap_or_else(|e| e.into_inner()).0 = false;
    }

    /// A connection is open now (no network use).
    pub fn connected(&self) -> bool {
        self.conn.try_lock().is_ok_and(|c| c.is_some())
    }

    /// Folder of fetched copies (`stage`), laid out like the library.
    pub fn files_dir(&self) -> PathBuf {
        self.files.clone()
    }

    /// Create `local`, bringing the data over from the cache folder where older builds kept it.
    pub fn ensure_local(&self) -> Result<(), String> {
        let meta = self.local.join(crate::db::META_DIR);
        if meta.exists() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.local).map_err(|e| e.to_string())?;
        let old = self.old_local.join(crate::db::META_DIR);
        if old.is_dir() && std::fs::rename(&old, &meta).is_err() {
            // Another file system: copy under another name first, so a half copy is never used.
            let part = self.local.join("incoming");
            let _ = std::fs::remove_dir_all(&part);
            crate::library::copy_recursive(&old, &part)
                .and_then(|_| std::fs::rename(&part, &meta))
                .map_err(|e| format!("Cannot move this library's notes and tags: {e}"))?;
        }
        Ok(())
    }

    /// Forget the fetched copies.
    pub fn clear_files(&self) {
        let _ = std::fs::remove_dir_all(&self.files);
    }

    /// The live SFTP session, connecting (again) if needed.
    pub fn sftp(&self) -> Result<Arc<Sftp>, String> {
        let mut g = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = g.as_ref() {
            if c.is_alive() {
                return Ok(c.clone());
            }
        }
        let c = match Sftp::connect(&self.target) {
            Ok(c) => Arc::new(c),
            Err(e) => {
                return Err(format!("Cannot connect to {}: {e}", self.spec.dest));
            }
        };
        let mut base = self.base.lock().unwrap_or_else(|e| e.into_inner());
        if base.is_none() {
            let p = &self.spec.path;
            // SFTP starts in the home folder, so `~/x` is the relative path `x`.
            let rel = if p == "~" { ".".to_string() } else if let Some(r) = p.strip_prefix("~/") { r.to_string() } else { p.clone() };
            let real = c.realpath(&rel).map_err(|e| format!("{}: {e}", self.spec.path))?;
            let attrs = c.stat(&real).map_err(|e| format!("{}: {e}", self.spec.path))?;
            if !attrs.is_dir() {
                return Err(format!("{} is not a folder on {}", self.spec.path, self.spec.dest));
            }
            *base = Some(real);
        }
        *g = Some(c.clone());
        Ok(c)
    }

    /// Absolute path of the library folder on the server.
    pub fn base(&self) -> Result<String, String> {
        if let Some(b) = self.base.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Ok(b);
        }
        self.sftp()?;
        self.base.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| "Not connected".into())
    }

    /// Server path of a library-relative path.
    pub fn abs(&self, rel: &str) -> Result<String, String> {
        let parts = rel_parts(rel)?;
        let base = self.base()?;
        if parts.is_empty() {
            return Ok(base);
        }
        let base = base.trim_end_matches('/');
        Ok(format!("{base}/{}", parts.join("/")))
    }

    /// Run an operation, reconnecting once if the connection had dropped.
    fn with<T>(&self, f: impl Fn(&Sftp) -> Result<T, SftpError>) -> Result<T, String> {
        let c = self.sftp()?;
        match f(&c) {
            Err(SftpError::Connection(_)) if !c.is_alive() => {
                let c = self.sftp()?;
                f(&c).map_err(String::from)
            }
            r => r.map_err(String::from),
        }
    }

    pub fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
        let p = self.abs(rel)?;
        self.with(|c| c.read(&p))
    }

    /// Replace a file; with `expected`, only if it still has that version (`fsutil::save`).
    pub fn save(&self, rel: &str, data: &[u8], expected: Option<&str>) -> Result<String, String> {
        self.save_replacing(rel, data, expected).map(|(version, _)| version)
    }

    /// `save` that also returns the content its check read (`None` without `expected`).
    pub fn save_replacing(&self, rel: &str, data: &[u8], expected: Option<&str>) -> Result<(String, Option<Vec<u8>>), String> {
        if rel_parts(rel)?.is_empty() {
            return Err("Invalid path".into());
        }
        let p = self.abs(rel)?;
        let _one = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let mut old = None;
        if expected.is_some() {
            old = self.read_opt(rel)?;
            if let Some(cur) = &old {
                fsutil::check_version(cur, data, expected)?;
            }
        }
        self.with(|c| c.write(&p, data))?;
        self.forget_tree();
        Ok((fsutil::version(data), old))
    }

    /// The file's bytes, or `None` when it doesn't exist.
    pub fn read_opt(&self, rel: &str) -> Result<Option<Vec<u8>>, String> {
        let p = self.abs(rel)?;
        self.with(|c| match c.read(&p) {
            Ok(b) => Ok(Some(b)),
            Err(SftpError::NotFound) => Ok(None),
            Err(e) => Err(e),
        })
    }

    /// Create a new file; fails if it exists.
    pub fn create(&self, rel: &str, data: &[u8]) -> Result<(), String> {
        self.create_with(rel, data, None)
    }

    pub fn create_with(&self, rel: &str, data: &[u8], perms: Option<u32>) -> Result<(), String> {
        let p = self.abs(rel)?;
        self.with(|c| c.create(&p, data, perms)).map_err(|e| {
            if self.exists(rel).unwrap_or(false) { format!("“{}” already exists", rel.rsplit('/').next().unwrap_or(rel)) } else { e }
        })?;
        self.forget_tree();
        Ok(())
    }

    pub fn stat(&self, rel: &str) -> Result<Option<Attrs>, String> {
        let p = self.abs(rel)?;
        match self.sftp()?.stat(&p) {
            Ok(a) => Ok(Some(a)),
            Err(SftpError::NotFound) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn exists(&self, rel: &str) -> Result<bool, String> {
        let p = self.abs(rel)?;
        self.with(|c| c.exists(&p))
    }

    /// Delete a file for good (used for build leftovers, not for user files).
    pub fn remove_file(&self, rel: &str) -> Result<(), String> {
        if rel_parts(rel)?.is_empty() {
            return Err("Invalid path".into());
        }
        let p = self.abs(rel)?;
        self.with(|c| c.remove(&p))?;
        self.forget_tree();
        Ok(())
    }

    pub fn mkdir(&self, rel: &str) -> Result<(), String> {
        let p = self.abs(rel)?;
        self.with(|c| c.mkdir_all(&p))?;
        self.forget_tree();
        Ok(())
    }

    /// Rename or move; refuses to replace an existing entry.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        let (a, b) = (self.abs(from)?, self.abs(to)?);
        let case_only = a.eq_ignore_ascii_case(&b) && a != b;
        if !case_only && self.exists(to)? {
            return Err(format!("“{}” already exists", to.rsplit('/').next().unwrap_or(to)));
        }
        self.with(|c| c.rename(&a, &b))?;
        self.forget_tree();
        Ok(())
    }

    /// First free `dir/name`, `dir/name (2).ext`, … on the server.
    pub fn unique_rel(&self, dir: &str, name: &str) -> Result<String, String> {
        let join = |n: &str| if dir.is_empty() { n.to_string() } else { format!("{dir}/{n}") };
        let first = join(name);
        if !self.exists(&first)? {
            return Ok(first);
        }
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
            _ => (name.to_string(), String::new()),
        };
        for i in 2..10_000 {
            let c = join(&format!("{stem} ({i}){ext}"));
            if !self.exists(&c)? {
                return Ok(c);
            }
        }
        Err("No free name".into())
    }

    /// (mtime, size, is folder), as in the listing.
    pub fn stamp(&self, rel: &str) -> Option<(i64, i64, bool)> {
        let a = self.stat(rel).ok()??;
        let size = if a.is_dir() { 0 } else { a.size.unwrap_or(0) };
        Some((a.mtime.unwrap_or(0) as i64, size as i64, a.is_dir()))
    }

    /// "Delete": move into `.notedeck/trash/` inside the library, so it can be recovered
    /// on the server (there is no system trash over SFTP).
    pub fn trash(&self, rel: &str) -> Result<(), String> {
        if rel_parts(rel)?.is_empty() {
            return Err("Cannot delete library root".into());
        }
        self.mkdir(".notedeck/trash")?;
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let dst = self.unique_rel(".notedeck/trash", &format!("{}-{name}", now_secs()))?;
        self.rename(rel, &dst)
    }

    // ------------------------------------------------------------------ tree

    fn forget_tree(&self) {
        *self.tree.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// The whole tree (hidden entries skipped, folders first), like `library::tree`.
    pub fn tree(&self) -> Result<Vec<Node>, String> {
        if let Some(t) = self.tree.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Ok(t);
        }
        let t = self.scan()?;
        *self.tree.lock().unwrap_or_else(|e| e.into_inner()) = Some(t.clone());
        Ok(t)
    }

    pub fn scan(&self) -> Result<Vec<Node>, String> {
        let c = self.sftp()?;
        let base = self.base()?;
        let mut count = 0usize;
        scan_dir(&c, &base, "", 0, &mut count).map_err(String::from)
    }

    /// Fetch a file into the read cache (if it changed since the last fetch) and return the
    /// local copy. Its modification time is set to the server's, so the indexer's change
    /// check works on it.
    pub fn stage(&self, rel: &str) -> Result<PathBuf, String> {
        let parts = rel_parts(rel)?;
        if parts.is_empty() {
            return Err("Invalid path".into());
        }
        let attrs = self.stat(rel)?.ok_or("File not found on the server")?;
        if attrs.is_dir() {
            return Err("That is a folder".into());
        }
        let local = local_copy(&self.files, &parts)?;
        let want = (attrs.mtime.unwrap_or(0) as i64, attrs.size.unwrap_or(0) as i64);
        if crate::library::stamp(&local) == Some(want) {
            return Ok(local);
        }
        let data = self.read(rel)?;
        if let Some(parent) = local.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&local, &data).map_err(|e| e.to_string())?;
        if let Some(m) = attrs.mtime {
            if let Ok(f) = std::fs::File::options().write(true).open(&local) {
                let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(m as u64));
            }
        }
        Ok(local)
    }

    /// Fetch every file under `dir` (for LaTeX projects: included files, images, .bib),
    /// skipping hidden entries and files over `max_file` bytes. Returns the local folder.
    pub fn stage_dir(&self, dir: &str, max_file: u64, max_total: u64) -> Result<PathBuf, String> {
        let tree = self.tree()?;
        let mut files = Vec::new();
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        flatten(&tree, &mut files);
        let mut total = 0u64;
        for n in files {
            if n.is_dir || !n.path.starts_with(&prefix) || n.size > max_file {
                continue;
            }
            total += n.size;
            if total > max_total {
                break;
            }
            self.stage(&n.path)?;
        }
        let local = self.staged_path(dir)?;
        std::fs::create_dir_all(&local).map_err(|e| e.to_string())?;
        Ok(local)
    }

    /// Local path of a fetched copy (it may not exist yet).
    pub fn staged_path(&self, rel: &str) -> Result<PathBuf, String> {
        local_copy(&self.files, &rel_parts(rel)?)
    }
}

/// Where the copy of a server file goes. Its name comes from the server and may mean something
/// else here: on Windows, adding `C:x` to a path replaces the path.
fn local_copy(files: &Path, parts: &[&str]) -> Result<PathBuf, String> {
    let mut local = files.to_path_buf();
    for p in parts {
        let mut c = Path::new(p).components();
        match (c.next(), c.next()) {
            (Some(std::path::Component::Normal(n)), None) => local.push(n),
            _ => return Err(format!("“{p}” can't be stored on this computer")),
        }
    }
    Ok(local)
}

fn scan_dir(c: &Sftp, base: &str, rel: &str, depth: usize, count: &mut usize) -> Result<Vec<Node>, SftpError> {
    let dir_abs = if rel.is_empty() { base.to_string() } else { format!("{}/{rel}", base.trim_end_matches('/')) };
    let entries = match c.read_dir(&dir_abs) {
        Ok(e) => e,
        Err(SftpError::Denied | SftpError::NotFound) if depth > 0 => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut nodes = Vec::new();
    for e in entries {
        if is_hidden(&e.name) || *count >= MAX_ENTRIES {
            continue;
        }
        *count += 1;
        let child_rel = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
        let mut attrs = e.attrs;
        if attrs.is_symlink() {
            attrs = match c.stat(&format!("{}/{}", dir_abs.trim_end_matches('/'), e.name)) {
                Ok(a) => a,
                Err(_) => continue, // dangling link
            };
        }
        let is_dir = attrs.is_dir();
        let children = if is_dir && depth < MAX_DEPTH { Some(scan_dir(c, base, &child_rel, depth + 1, count)?) } else { None };
        nodes.push(Node {
            kind: if is_dir { "folder".into() } else { kind_of(Path::new(&e.name)).into() },
            name: e.name,
            path: child_rel,
            is_dir,
            size: if is_dir { 0 } else { attrs.size.unwrap_or(0) },
            modified: attrs.mtime.unwrap_or(0) as i64,
            children,
        });
    }
    crate::library::sort_nodes(&mut nodes);
    Ok(nodes)
}

pub fn flatten<'a>(nodes: &'a [Node], out: &mut Vec<&'a Node>) {
    for n in nodes {
        out.push(n);
        if let Some(c) = &n.children {
            flatten(c, out);
        }
    }
}

/// (mtime, size, is_dir) of every entry, for change detection.
fn snapshot(nodes: &[Node]) -> HashMap<String, (i64, u64, bool)> {
    let mut flat = Vec::new();
    flatten(nodes, &mut flat);
    flat.into_iter().map(|n| (n.path.clone(), (n.modified, n.size, n.is_dir))).collect()
}

fn indexable(n: &Node) -> bool {
    !n.is_dir && n.size <= MAX_INDEX_BYTES && matches!(n.kind.as_str(), "markdown" | "text" | "latex" | "html" | "notebook")
}

/// Fetch and index one file of an SSH library.
pub fn index_one(lib: &RemoteLib, db: &Db, rel: &str) {
    if fetch_and_index(lib, db, rel) {
        crate::indexer::resolve_all_links(&mut lock(db));
    }
}

/// True: resolve the links at the end.
fn fetch_and_index(lib: &RemoteLib, db: &Db, rel: &str) -> bool {
    lib.stage(rel).is_ok_and(|local| crate::indexer::index_changed(&lib.files_dir(), db, &local))
}

/// Index everything in the listing `tree`, and forget what is not in it.
pub fn index_all(lib: &RemoteLib, db: &Db, tree: &[Node]) {
    let mut flat = Vec::new();
    flatten(tree, &mut flat);
    for n in flat.iter().filter(|n| indexable(n)) {
        if lib.stopped.load(Ordering::SeqCst) {
            return;
        }
        fetch_and_index(lib, db, &n.path);
    }
    prune_index(db, &snapshot(tree));
    crate::indexer::resolve_all_links(&mut lock(db));
}

/// How long to rest after a listing that took `took`. `used`: a window of the app has the focus.
fn rest_after(took: Duration, down: bool, used: bool) -> Duration {
    match (down, used) {
        (true, true) => POLL_DOWN,
        (true, false) => POLL_DOWN_IDLE,
        // A large library is not listed without a break.
        (false, true) => POLL_EVERY.max(took * 2),
        (false, false) => POLL_IDLE.max(took * 4),
    }
}

/// Watch an SSH library by listing it every few seconds: index what changed and tell the
/// UI (`library-changed`), as the file watcher does for local folders. The first pass
/// indexes the library and sends `index-done`.
pub fn start_poller(app: AppHandle, lib: Arc<RemoteLib>, db: Db) {
    std::thread::spawn(move || {
        let mut last: Option<HashMap<String, (i64, u64, bool)>> = None;
        let mut was_down = false;
        while !lib.stopped.load(Ordering::SeqCst) {
            let scanned = crate::db::now();
            let began = std::time::Instant::now();
            let history = || crate::commands::keeper(&app.state::<AppState>(), lib.id).ok();
            let listing = lib.scan();
            let took = began.elapsed();
            match listing {
                Ok(tree) => {
                    let snap = snapshot(&tree);
                    *lib.tree.lock().unwrap_or_else(|e| e.into_inner()) = Some(tree.clone());
                    let mut flat = Vec::new();
                    flatten(&tree, &mut flat);
                    match &last {
                        None => {
                            index_all(&lib, &db, &tree);
                            if lib.stopped.load(Ordering::SeqCst) {
                                return;
                            }
                            carry_data(&lib, &db, &HashMap::new(), &snap, history().as_ref(), scanned);
                            let _ = app.emit("library-changed", lib.id);
                            let _ = app.emit("index-done", lib.id);
                        }
                        Some(prev) => {
                            if *prev != snap || was_down {
                                for n in flat.iter().filter(|n| indexable(n)) {
                                    if prev.get(&n.path).map(|p| (p.0, p.1)) != Some((n.modified, n.size)) {
                                        fetch_and_index(&lib, &db, &n.path);
                                    }
                                }
                                carry_data(&lib, &db, prev, &snap, history().as_ref(), scanned);
                                prune_index(&db, &snap);
                                crate::indexer::resolve_all_links(&mut lock(&db));
                                let _ = app.emit("library-changed", lib.id);
                            }
                        }
                    }
                    last = Some(snap);
                    was_down = false;
                }
                Err(_) => {
                    if !was_down {
                        let _ = app.emit("library-changed", lib.id);
                    }
                    was_down = true;
                }
            }
            let used = app.webview_windows().values().any(|w| w.is_focused().unwrap_or(false));
            lib.rest(rest_after(took, was_down, used));
        }
    });
}

type Snapshot = HashMap<String, (i64, u64, bool)>;

/// Tags, notes and history follow files renamed on the server, or taken back out of
/// `.notedeck/trash`. `scanned` is when the listing behind `snap` was started.
fn carry_data(lib: &RemoteLib, db: &Db, prev: &Snapshot, snap: &Snapshot, history: Option<&Keeper>, scanned: i64) {
    let only_in = |a: &Snapshot, b: &Snapshot| -> Vec<crate::keep::Stamped> {
        a.iter().filter(|(p, v)| !v.2 && !b.contains_key(*p)).map(|(p, v)| (p.clone(), v.0, v.1 as i64)).collect()
    };
    let (gone, fresh) = (only_in(prev, snap), only_in(snap, prev));
    let stamp = |p: &str| snap.get(p).map(|v| (v.0, v.1 as i64, v.2));
    {
        let mut conn = db.lock().unwrap_or_else(|e| e.into_inner());
        let _ = crate::keep::follow_moves(&mut conn, &lib.local, false, &gone, &fresh);
        let _ = crate::keep::restore_returned(&mut conn, &lib.local, false, stamp);
    }
    if let Some(keeper) = history {
        // A file trashed after the listing was made is still in it.
        keeper.outside_changes(&gone, &fresh, stamp, scanned);
    }
}

/// Drop index rows of files that are gone from the server.
fn prune_index(db: &Db, snap: &HashMap<String, (i64, u64, bool)>) {
    let conn = db.lock().unwrap_or_else(|e| e.into_inner());
    for p in crate::db::all_indexed_paths(&conn).unwrap_or_default() {
        if !snap.contains_key(&p) {
            let _ = crate::db::remove_index(&conn, &p);
        }
    }
}

/// Name search over the last listing (`library::name_matches` for SSH libraries).
pub fn name_matches(tree: &[Node], terms: &[String], limit: usize) -> Vec<crate::library::NameMatch> {
    if terms.is_empty() || limit == 0 {
        return vec![];
    }
    let mut flat = Vec::new();
    flatten(tree, &mut flat);
    let mut out: Vec<crate::library::NameMatch> = flat
        .into_iter()
        .filter_map(|n| {
            let hay = n.path.to_lowercase();
            if !terms.iter().all(|t| hay.contains(t.as_str())) {
                return None;
            }
            let lname = n.name.to_lowercase();
            let in_name = terms.iter().all(|t| lname.contains(t.as_str()));
            Some(crate::library::NameMatch {
                path: n.path.clone(),
                name: n.name.clone(),
                is_dir: n.is_dir,
                kind: if n.is_dir { "folder" } else { kind_of(Path::new(&n.name)) },
                rank: (if in_name { 0 } else { 1 }, n.name.chars().count()),
            })
        })
        .collect();
    out.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.path.cmp(&b.path)));
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn connection_sockets_go_only_into_an_own_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::fsutil::tests::temp_dir("control");
        let (own, link) = (dir.join("own"), dir.join("link"));
        std::fs::create_dir(&own).unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(make_private(&own));
        assert_eq!(std::fs::metadata(&own).unwrap().permissions().mode() & 0o777, 0o700);
        std::os::unix::fs::symlink(&own, &link).unwrap();
        assert!(!make_private(&link));
        // SAFETY: getuid has no preconditions.
        assert!(unsafe { libc::getuid() } == 0 || !make_private(Path::new("/usr")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copies_of_server_files_stay_in_their_folder() {
        let files = Path::new("/cache/files");
        assert_eq!(local_copy(files, &["a", "b c.md"]).unwrap(), files.join("a").join("b c.md"));
        for bad in ["..", "/etc", "a/b"] {
            assert!(local_copy(files, &["a", bad]).is_err(), "{bad}");
        }
        for drive in ["C:x", "C:", "\\\\server"] {
            assert_eq!(local_copy(files, &[drive]).is_err(), cfg!(windows), "{drive}");
        }
    }

    #[test]
    fn metadata_lives_in_the_data_folder_by_address_and_moves_there_once() {
        let dir = crate::fsutil::tests::temp_dir("remote-local");
        let (cache, data) = (dir.join("cache"), dir.join("data"));
        let spec = || RemoteSpec::parse("bob@box:notes").unwrap();
        // What older builds left in the cache folder.
        let old = cache.join("remote/3/.notedeck");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("meta.json"), "{}").unwrap();

        let lib = RemoteLib::new(3, spec(), &cache, &data);
        lib.ensure_local().unwrap();
        assert!(lib.local.starts_with(&data) && lib.files_dir().starts_with(&cache));
        assert_eq!(std::fs::read_to_string(lib.local.join(".notedeck/meta.json")).unwrap(), "{}");

        // Added again later under another number: the same folder, so the same notes.
        assert_eq!(RemoteLib::new(9, spec(), &cache, &data).local, lib.local);
        let other = RemoteSpec::parse("bob@box:notes2").unwrap();
        assert_ne!(RemoteLib::new(3, other, &cache, &data).local, lib.local);
        // Another library that gets an old number must not inherit its data.
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_ssh_urls_and_scp_style() {
        let s = RemoteSpec::parse("ssh://alice@lab.example.org:2222/srv/notes/").unwrap();
        assert_eq!(s, RemoteSpec { dest: "alice@lab.example.org".into(), port: Some(2222), path: "/srv/notes".into() });
        assert_eq!(s.url(), "ssh://alice@lab.example.org:2222/srv/notes");

        let h = RemoteSpec::parse("ssh://box/~/notes").unwrap();
        assert_eq!(h.path, "~/notes");
        assert_eq!(h.url(), "ssh://box/~/notes");
        assert_eq!(RemoteSpec::parse(&h.url()).unwrap(), h);

        let scp = RemoteSpec::parse("bob@server:projects/thesis").unwrap();
        assert_eq!(scp, RemoteSpec { dest: "bob@server".into(), port: None, path: "~/projects/thesis".into() });
        assert_eq!(RemoteSpec::parse("server:/data").unwrap().path, "/data");
        assert_eq!(RemoteSpec::parse("ssh://server").unwrap().path, "~");
        assert_eq!(scp.default_name(), "thesis (server)");
    }

    #[test]
    fn rejects_option_injection_and_local_paths() {
        assert!(RemoteSpec::parse("ssh://-oProxyCommand=x/tmp").is_none());
        assert!(RemoteSpec::parse("-oProxyCommand=evil:/x").is_none());
        assert!(RemoteSpec::parse("ssh://a b/x").is_none());
        assert!(RemoteSpec::parse("ssh://h;rm/x").is_none());
        assert!(RemoteSpec::parse("C:\\Users\\me").is_none());
        assert!(RemoteSpec::parse("/home/me/notes").is_none());
        assert!(RemoteSpec::parse("ssh://h:notaport/x").is_none());
    }

    #[test]
    fn rel_paths_cannot_escape() {
        assert_eq!(rel_parts("a/b/c.md").unwrap(), vec!["a", "b", "c.md"]);
        assert_eq!(rel_parts("/a//./b/").unwrap(), vec!["a", "b"]);
        assert!(rel_parts("a/../../etc").is_err());
        assert!(rel_parts("..").is_err());
        assert!(rel_parts("").unwrap().is_empty());
    }

    #[test]
    fn quotes_for_the_shell() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn name_matches_on_a_listing() {
        let leaf = |p: &str| Node { name: p.rsplit('/').next().unwrap().into(), path: p.into(), is_dir: false, kind: "markdown".into(), size: 1, modified: 0, children: None };
        let tree = vec![Node {
            name: "Physics".into(),
            path: "Physics".into(),
            is_dir: true,
            kind: "folder".into(),
            size: 0,
            modified: 0,
            children: Some(vec![leaf("Physics/Quantum.md"), leaf("Physics/waves.md")]),
        }];
        let r = name_matches(&tree, &["quantum".into()], 8);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].path, "Physics/Quantum.md");
        let r = name_matches(&tree, &["phys".into(), "wav".into()], 8);
        assert_eq!((r[0].path.as_str(), r[0].rank.0), ("Physics/waves.md", 1));
    }

    #[test]
    fn a_server_is_listed_less_often_while_nobody_uses_the_app() {
        let secs = Duration::from_secs;
        assert_eq!(rest_after(secs(1), false, true), secs(4));
        assert_eq!(rest_after(secs(15), false, true), secs(30), "a large library gets a break");
        assert_eq!(rest_after(secs(1), false, false), secs(30));
        assert!(rest_after(secs(1), true, false) > rest_after(secs(1), true, true));
    }
}
