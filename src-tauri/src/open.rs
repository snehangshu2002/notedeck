//! `notedeck <folder or file> …`: from a terminal, or from "Open with" in a file manager. A NoteDeck
//! that is running opens them; without one, this process starts with them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use notedeck_types::Opened;
use tauri::{AppHandle, Manager, State};

use crate::library::{is_hidden, is_ignored_dir};
use crate::spool::{self, OpenAsk};
use crate::state::{lock, to_rel, AppDirs, AppState};
use notedeck_types::note_recent;

type R<T> = Result<T, String>;

const HELP: &str = "NoteDeck, a notes library

Usage:
  notedeck                      start NoteDeck
  notedeck .                    open the folder you are in
  notedeck <folder or file> …   open folders and files
  notedeck --capture [\"text\"]   add a line to today's note, or show the quick capture window
  notedeck --version
  notedeck --help";

/// How long a running NoteDeck gets to take the paths before this process opens them itself.
const TAKE_LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
enum Ask {
    Help,
    Version,
    Open(Vec<PathBuf>),
}

/// What a file manager or a shell passes as one path.
fn path_of(arg: OsString) -> PathBuf {
    if let Some(rest) = arg.to_str().and_then(|a| a.strip_prefix("file://")) {
        let decoded = percent_encoding::percent_decode_str(rest).decode_utf8_lossy().into_owned();
        // file:///C:/notes
        let drive = cfg!(windows) && decoded.as_bytes().get(2) == Some(&b':');
        return PathBuf::from(if drive { &decoded[1..] } else { &decoded });
    }
    // Windows: "C:\" in quotes arrives as C:" because the backslash escapes the quote.
    match arg.to_str() {
        Some(a) if cfg!(windows) && a.ends_with('"') => PathBuf::from(format!("{}\\", a.trim_end_matches('"'))),
        _ => PathBuf::from(arg),
    }
}

/// `base`: the folder that relative paths start from. Without one they are left out.
fn parse(args: impl IntoIterator<Item = OsString>, base: Option<&Path>) -> Ask {
    let mut paths = Vec::new();
    let mut options = true;
    for arg in args {
        match arg.to_str() {
            Some("--") if options => {
                options = false;
                continue;
            }
            Some("--help" | "-h") if options => return Ask::Help,
            Some("--version" | "-V") if options => return Ask::Version,
            Some(o) if options && o.starts_with('-') => {
                eprintln!("notedeck: unknown option {o} (see notedeck --help)");
                continue;
            }
            Some("") => continue,
            _ => {}
        }
        let path = path_of(arg);
        if path.is_absolute() {
            paths.push(path);
        } else if let Some(base) = base {
            paths.push(base.join(path));
        }
    }
    Ask::Open(paths)
}

/// The current folder, unless NoteDeck was started from no folder in particular: after an update
/// the Windows setup starts it again with the same arguments, but somewhere else.
fn base() -> Option<PathBuf> {
    let dir = std::env::current_dir().ok()?;
    if cfg!(windows) {
        let own = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_path_buf()));
        let system = std::env::var_os("SystemRoot").map(PathBuf::from);
        if own.as_deref() == Some(&dir) || system.is_some_and(|s| dir.starts_with(s)) {
            return None;
        }
    }
    Some(dir)
}

/// Give the paths to the NoteDeck that is running. False: it did not take them.
fn hand_over(dir: &Path, ask: &OpenAsk, limit: Duration) -> bool {
    let Ok(file) = spool::ask_open(dir, ask) else { return false };
    let until = Instant::now() + limit;
    while file.exists() {
        // It may be ending (a relaunch), or hang.
        if Instant::now() > until || !spool::app_running(dir) {
            // Whoever removes the file opens the paths.
            return std::fs::remove_file(&file).is_err();
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    true
}

/// Handle the arguments. Exits the process unless the app has to start, then with these paths.
pub fn main_hook() -> Vec<String> {
    let paths = match parse(std::env::args_os().skip(1), base().as_deref()) {
        Ask::Help => {
            println!("{HELP}");
            std::process::exit(0)
        }
        Ask::Version => {
            println!("NoteDeck {}", env!("CARGO_PKG_VERSION"));
            std::process::exit(0)
        }
        Ask::Open(paths) => paths,
    };
    if paths.is_empty() {
        return Vec::new();
    }
    let (there, missing): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| p.exists());
    for p in &missing {
        eprintln!("notedeck: {} does not exist", p.display());
    }
    // On Windows nobody sees that message, so the app says it.
    let paths = if there.is_empty() && cfg!(windows) { missing } else { there };
    if paths.is_empty() {
        std::process::exit(1);
    }
    let paths: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    if let Some(dirs) = AppDirs::outside_app() {
        let dir = spool::dir(&dirs.config);
        // Lets the running window come to the front (Wayland).
        let token = std::env::var("XDG_ACTIVATION_TOKEN").or_else(|_| std::env::var("DESKTOP_STARTUP_ID")).unwrap_or_default();
        if spool::app_running(&dir) && hand_over(&dir, &OpenAsk { paths: paths.clone(), token }, TAKE_LIMIT) {
            std::process::exit(0);
        }
    }
    paths
}

/// Paths the main window has not opened yet.
#[derive(Default)]
pub struct Opening(Mutex<Vec<String>>);

impl Opening {
    pub fn add(&self, paths: Vec<String>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend(paths);
    }
}

/// The main window takes them when it starts and at every `open-paths` event.
#[tauri::command]
pub fn take_open_paths(opening: State<Opening>) -> Vec<String> {
    std::mem::take(&mut opening.0.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The library that shows `abs`, and its path there (`""`: the library itself).
fn shown_in(roots: &[notedeck_types::Root], abs: &Path, is_dir: bool) -> Option<(notedeck_types::Root, String)> {
    let shows = |rel: &str| {
        let mut parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
        let file = if is_dir { None } else { parts.pop() };
        !parts.iter().any(|p| is_ignored_dir(p)) && !file.is_some_and(is_hidden)
    };
    roots
        .iter()
        .filter_map(|r| Some((r, to_rel(Path::new(&r.path), abs)?)))
        .filter(|(_, rel)| shows(rel))
        .max_by_key(|(r, _)| r.path.len())
        .map(|(r, rel)| (r.clone(), rel))
}

/// Folders that hold far more than notes: everything in a library is indexed and watched.
fn is_broad(dir: &Path, home: Option<&Path>) -> bool {
    let home = home.and_then(|h| h.canonicalize().ok());
    dir.parent().is_none() || home.is_some_and(|h| h.starts_with(dir))
}

/// The folder to ask about before it is opened: a very large one that isn't a library yet.
pub(crate) fn must_ask(roots: &[notedeck_types::Root], abs: &Path, sure: bool, home: Option<&Path>) -> Option<String> {
    let new = abs.is_dir() && !roots.iter().any(|r| Path::new(&r.path) == abs);
    (!sure && new && is_broad(abs, home)).then(|| abs.display().to_string())
}

/// What `abs` (canonical) is opened as. `None`: a folder that has to become a library first. A file
/// that no library shows is opened on its own, without its folder.
fn place(state: &AppState, abs: &Path, sure: bool, home: Option<&Path>) -> R<Option<Opened>> {
    let is_dir = abs.is_dir();
    let roots = state.roots();
    if let Some((root, path)) = shown_in(&roots, abs, is_dir) {
        return Ok(Some(Opened { root, path, is_dir, ..Default::default() }));
    }
    if is_dir {
        return Ok(must_ask(&roots, abs, sure, home).map(|ask| Opened { ask, is_dir, ..Default::default() }));
    }
    let name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if is_hidden(&name) {
        return Err(format!("NoteDeck does not show hidden files: {name}"));
    }
    let dir = abs.parent().ok_or("This file is in no folder")?;
    let root = state.add_loose(dir, &name);
    note_recent(&mut lock(&state.config).recent_files, &abs.to_string_lossy(), &name, crate::db::now());
    Ok(Some(Opened { root, path: name, loose: true, ..Default::default() }))
}

/// Open a folder or file from outside. A folder that no library shows becomes one; a file that none
/// shows is opened on its own. `sure`: also a very large folder, after asking.
#[tauri::command]
pub async fn open_path(app: AppHandle, path: String, sure: bool) -> R<Opened> {
    tauri::async_runtime::spawn_blocking(move || open_sync(&app, &path, sure)).await.map_err(|e| e.to_string())?
}

pub(crate) fn open_sync(app: &AppHandle, path: &str, sure: bool) -> R<Opened> {
    let state = app.state::<AppState>();
    let abs = std::fs::canonicalize(path).map_err(|_| format!("Not found: {path}"))?;
    if let Some(opened) = place(&state, &abs, sure, dirs::home_dir().as_deref())? {
        if opened.loose {
            // Only the list of recent files changed.
            state.save_config()?;
        }
        return Ok(opened);
    }
    let root = crate::commands::add_root_path(app, &state, &abs)?;
    Ok(Opened { root, is_dir: true, added: true, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;
    use notedeck_types::Root;

    fn ask(args: &[&str]) -> Ask {
        parse(args.iter().map(OsString::from), Some(&std::env::temp_dir()))
    }

    #[test]
    fn command_line() {
        let here = std::env::temp_dir();
        assert_eq!(ask(&[]), Ask::Open(vec![]));
        assert_eq!(ask(&["."]), Ask::Open(vec![here.join(".")]));
        let abs = here.join("a b.md");
        assert_eq!(ask(&["x/y.md", abs.to_str().unwrap()]), Ask::Open(vec![here.join("x/y.md"), abs]));
        assert_eq!(ask(&["--help"]), Ask::Help);
        assert_eq!(ask(&["-V"]), Ask::Version);
        assert_eq!(ask(&["--what", "a"]), Ask::Open(vec![here.join("a")]), "an unknown option is left out");
        assert_eq!(ask(&["--", "--help"]), Ask::Open(vec![here.join("--help")]));
        assert_eq!(parse([OsString::from(".")], None), Ask::Open(vec![]), "no folder to start from");
        #[cfg(unix)]
        assert_eq!(ask(&["file:///tmp/a%20b.md"]), Ask::Open(vec!["/tmp/a b.md".into()]));
        #[cfg(windows)]
        {
            assert_eq!(ask(&["file:///C:/a%20b.md"]), Ask::Open(vec!["C:/a b.md".into()]));
            assert_eq!(ask(&["D:\""]), Ask::Open(vec!["D:\\".into()]));
        }
    }

    /// The file types of the Linux packages, the Windows setup and the Arch package are the same,
    /// and NoteDeck shows all of them.
    #[test]
    fn the_packages_offer_what_can_be_opened() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.linux.conf.json")).unwrap();
        // It names the .deb, which apt and the update check know as `notedeck`.
        assert_eq!(conf["productName"], "notedeck");
        assert_eq!(conf["bundle"]["linux"]["deb"]["replaces"], serde_json::json!(["note-deck"]));
        let menu = include_str!("../notedeck.desktop");
        assert!(menu.contains("{{exec_arg}}") && menu.contains("MimeType={{mime_type}}"), "file managers offer it");
        let types = conf["bundle"]["fileAssociations"].as_array().unwrap();
        let exts: Vec<&str> = types.iter().flat_map(|t| t["ext"].as_array().unwrap()).map(|e| e.as_str().unwrap()).collect();
        for e in &exts {
            assert_ne!(crate::library::kind_of(Path::new(&format!("a.{e}"))), "other", "{e}");
        }
        let hooks = include_str!("../installer/hooks.nsh");
        let windows: Vec<&str> =
            hooks.lines().filter_map(|l| l.trim().strip_prefix("!insertmacro ${ND_DO} \"")?.strip_suffix('"')).collect();
        assert_eq!(windows, exts);
        let mimes: String = types.iter().map(|t| format!("{};", t["mimeType"].as_str().unwrap())).collect();
        assert!(include_str!("../../packaging/arch/PKGBUILD").lines().any(|l| l == format!("MimeType={mimes}")));
    }

    /// Finder offers the same files, without making NoteDeck the program that opens them. It has no
    /// entry for folders.
    #[test]
    fn finder_offers_the_same_types() {
        let exts = |conf: &str| -> (Vec<String>, Vec<serde_json::Value>) {
            let conf: serde_json::Value = serde_json::from_str(conf).unwrap();
            let types = conf["bundle"]["fileAssociations"].as_array().unwrap().clone();
            let exts = types.iter().flat_map(|t| t["ext"].as_array().unwrap()).map(|e| e.as_str().unwrap().to_string()).collect();
            (exts, types)
        };
        let (mac, types) = exts(include_str!("../tauri.macos.conf.json"));
        assert_eq!(mac, exts(include_str!("../tauri.linux.conf.json")).0);
        assert!(types.iter().all(|t| t["rank"] == "Alternate"));
    }

    #[test]
    fn the_innermost_library_that_shows_it_is_used() {
        let d = temp_dir("open").canonicalize().unwrap();
        for p in ["lib/sub/deep", "lib/node_modules/x", "other"] {
            std::fs::create_dir_all(d.join(p)).unwrap();
        }
        let root = |id, p: &str| Root { id, name: String::new(), path: d.join(p).to_string_lossy().into_owned() };
        let roots = [root(1, "lib"), root(2, "lib/sub")];
        let found = |p: &str, dir| shown_in(&roots, &d.join(p), dir).map(|(r, rel)| (r.id, rel));
        assert_eq!(found("lib", true), Some((1, String::new())));
        assert_eq!(found("lib/a.md", false), Some((1, "a.md".into())));
        assert_eq!(found("lib/sub/deep", true), Some((2, "deep".into())));
        assert_eq!(found("lib/node_modules/x", true), None, "the tree leaves it out");
        assert_eq!(found("lib/.env", false), None);
        assert_eq!(found("other", true), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_is_opened_on_its_own_and_stays_out_of_the_settings() {
        let d = temp_dir("open-loose").canonicalize().unwrap();
        for p in ["lib", "other/sub"] {
            std::fs::create_dir_all(d.join(p)).unwrap();
        }
        for p in ["lib/in.md", "other/a.md", "other/b.md", "other/.env"] {
            std::fs::write(d.join(p), "x").unwrap();
        }
        let state = AppState::for_test(&d, &[&d.join("lib")]);
        let open = |p: &str| place(&state, &d.join(p), false, None).map(|o| o.unwrap());

        let a = open("other/a.md").unwrap();
        assert!(a.loose && !a.added && !a.is_dir && a.root.is_loose());
        assert_eq!((a.path.as_str(), a.root.name.as_str()), ("a.md", "other"));
        assert_eq!(Path::new(&a.root.path), d.join("other"));
        assert_eq!(open("other/a.md").unwrap().root, a.root, "the same file, the same id");
        assert_ne!(open("other/b.md").unwrap().root.id, a.root.id);
        assert_eq!(state.roots().len(), 1, "no library was added");
        assert!(open("other/.env").unwrap_err().contains("hidden"));
        let inside = open("lib/in.md").unwrap();
        assert!(!inside.loose && inside.root.id == 1);
        {
            let c = lock(&state.config);
            let recent: Vec<&str> = c.recent_files.iter().map(|r| r.name.as_str()).collect();
            assert_eq!(recent, ["b.md", "a.md"]);
        }

        // Neither the file's folder nor a tab of it is saved.
        lock(&state.config).open_tabs = vec![
            notedeck_types::TabRef { root: a.root.id, path: "a.md".into(), preview: false },
            notedeck_types::TabRef { root: 1, path: "in.md".into(), preview: false },
        ];
        state.save_config().unwrap();
        let saved: notedeck_types::Config = serde_json::from_slice(&std::fs::read(d.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved.roots.len(), 1);
        assert_eq!(saved.open_tabs.iter().map(|t| t.root).collect::<Vec<_>>(), [1]);

        // Once its folder is a library, the file is opened there.
        lock(&state.config).roots.push(Root { id: 2, name: "other".into(), path: d.join("other").to_string_lossy().into_owned() });
        let again = open("other/a.md").unwrap();
        assert!(!again.loose && again.root.id == 2);
        state.close_loose(a.root.id);
        assert!(state.root_string(a.root.id).is_err());
        drop(state);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_broad_folder_is_asked_about_before_it_is_new() {
        let home = temp_dir("open-ask").canonicalize().unwrap();
        std::fs::create_dir_all(home.join("Notes")).unwrap();
        let ask = |roots: &[Root], p: &Path, sure| must_ask(roots, p, sure, Some(&home));
        assert_eq!(ask(&[], &home, false), Some(home.display().to_string()));
        assert_eq!(ask(&[], &home, true), None);
        assert_eq!(ask(&[], &home.join("Notes"), false), None);
        let open = [Root { id: 1, name: String::new(), path: home.to_string_lossy().into_owned() }];
        assert_eq!(ask(&open, &home, false), None, "it is open already");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_home_folder_is_asked_about() {
        let home = temp_dir("open-home").canonicalize().unwrap();
        std::fs::create_dir_all(home.join("Notes")).unwrap();
        assert!(is_broad(&home, Some(&home)));
        assert!(is_broad(home.parent().unwrap(), Some(&home)));
        assert!(!is_broad(&home.join("Notes"), Some(&home)));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn paths_go_to_the_running_app_or_come_back() {
        let d = temp_dir("open-hand");
        let ask = OpenAsk { paths: vec!["/a".into()], token: "t".into() };
        assert!(!hand_over(&d, &ask, Duration::from_secs(5)), "nobody runs");
        assert!(spool::take_open(&d).is_empty(), "and nothing stays behind");
        let held = spool::app_lock(&d).unwrap();
        assert!(!hand_over(&d, &ask, Duration::from_millis(100)), "it hangs");
        assert!(spool::take_open(&d).is_empty());
        let (dir, sent) = (d.clone(), ask.clone());
        let sender = std::thread::spawn(move || hand_over(&dir, &sent, Duration::from_secs(10)));
        let taken = loop {
            let got = spool::take_open(&d);
            if !got.is_empty() {
                break got;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(taken, [ask]);
        assert!(sender.join().unwrap());
        drop(held);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
