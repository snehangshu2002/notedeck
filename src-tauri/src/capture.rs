//! `notedeck --capture ["text"]`, handled before any window or library is opened. The text is
//! stored in the spool first, so it is never lost. A running app takes it from there; without
//! one, this process appends it and exits.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notedeck_types::{Config, Root};

use crate::daily::{self, Appender};
use crate::db;
use crate::history::History;
use crate::remote;
use crate::spool::{self, Entry};
use crate::state::Loc;

/// The `identifier` of tauri.conf.json: it names the config and data folders.
const APP_ID: &str = "dev.notedeck.app";

const ADDED: i32 = 0;
const USAGE: i32 = 1;
/// Kept in the spool, but not in a note yet.
const WAITING: i32 = 2;
/// Not stored at all.
const LOST: i32 = 3;

/// What the command line asks for: `None` without `--capture`, `Some(None)` for the window.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Option<Option<String>> {
    let mut args = args.into_iter().map(|a| a.to_string_lossy().into_owned());
    let first = args.next()?;
    let text = if first == "--capture" {
        let rest: Vec<String> = args.collect();
        (!rest.is_empty()).then(|| rest.join(" "))
    } else {
        Some(first.strip_prefix("--capture=")?.to_string())
    };
    Some(text)
}

#[derive(Debug, PartialEq)]
pub enum Next {
    Exit(i32, String),
    /// Start the app as usual and show the quick capture window.
    Window,
}

/// The config, read without touching it (the app repairs a broken one, this process must not).
fn read_config(config_dir: &Path) -> Config {
    ["config.json", "config.json.bak"]
        .iter()
        .find_map(|f| serde_json::from_slice(&fs::read(config_dir.join(f)).ok()?).ok())
        .unwrap_or_default()
}

fn local(root: &Root) -> Result<Loc, String> {
    if remote::is_remote(&root.path) {
        return Err("The library is opened over SSH: the line is added while NoteDeck is running".into());
    }
    Ok(Loc::Local(PathBuf::from(&root.path)))
}

/// Problems that can be told right away, even when the running app does the writing.
fn preflight(config: &Config) -> Result<(), String> {
    let root = daily::library(config)?;
    if !remote::is_remote(&root.path) && !Path::new(&root.path).is_dir() {
        return Err(format!("The library folder is missing: {}", root.path));
    }
    if config.capture_target == "inbox" {
        daily::inbox_path(config)?;
    } else {
        daily::daily_path(config, &daily::stamp(db::now()))?;
    }
    Ok(())
}

fn waiting(why: &str) -> Next {
    Next::Exit(WAITING, format!("Not added yet: {why}\nThe text is kept and NoteDeck will add it later."))
}

pub fn run(text: Option<String>, config_dir: &Path, data_dir: &Path) -> Next {
    let spool_dir = spool::dir(config_dir);
    let Some(text) = text else {
        if !spool::app_running(&spool_dir) {
            return Next::Window;
        }
        return match spool::ask_window(&spool_dir) {
            Ok(()) => Next::Exit(ADDED, String::new()),
            Err(e) => Next::Exit(LOST, format!("Cannot reach NoteDeck: {e}")),
        };
    };
    if text.trim().is_empty() {
        return Next::Exit(USAGE, "Nothing to add. Usage: notedeck --capture \"text\"".into());
    }
    let name = match spool::add(&spool_dir, &Entry { text, time: db::now(), pending: None }) {
        Ok(n) => n,
        Err(e) => return Next::Exit(LOST, format!("Cannot store the text: {e}")),
    };
    let config = read_config(config_dir);
    if let Err(e) = preflight(&config) {
        return waiting(&e);
    }
    if spool::app_running(&spool_dir) {
        return Next::Exit(ADDED, "Sent to the running NoteDeck.".into());
    }
    let history = Arc::new(History::new(data_dir.join("history")));
    let app = Appender { config: &config, libs: &local, history: &history };
    // Everything that waits, so lines keep their order.
    match spool::drain(&spool_dir, |_| true, |e, mark| app.append(e, mark)) {
        Ok(out) => match out.into_iter().find(|o| o.name == name).map(|o| o.result) {
            Some(Ok((note, notice))) => {
                if let Some(n) = notice {
                    eprintln!("{n}");
                }
                Next::Exit(ADDED, format!("Added to {}", note.path))
            }
            Some(Err(e)) => waiting(&e),
            // An app or another capture took it over.
            None => Next::Exit(ADDED, "Added.".into()),
        },
        Err(e) => waiting(&e),
    }
}

/// Handle `--capture` if it was given. Exits the process unless the app has to start; true when
/// it should then show the quick capture window.
pub fn main_hook() -> bool {
    let Some(text) = parse(std::env::args_os().skip(1)) else { return false };
    let (Some(config), Some(data)) = (dirs::config_dir(), dirs::data_dir()) else {
        eprintln!("No home folder to store the text in");
        std::process::exit(LOST);
    };
    match run(text, &config.join(APP_ID), &data.join(APP_ID)) {
        Next::Window => true,
        Next::Exit(code, message) => {
            if !message.is_empty() {
                if code == ADDED {
                    println!("{message}");
                } else {
                    eprintln!("{message}");
                }
            }
            std::process::exit(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daily::tests::setup;

    fn args(a: &[&str]) -> Option<Option<String>> {
        parse(a.iter().map(OsString::from))
    }

    #[test]
    fn command_line() {
        assert_eq!(args(&[]), None);
        assert_eq!(args(&["file.md"]), None);
        assert_eq!(args(&["--capture"]), Some(None));
        assert_eq!(args(&["--capture", "buy milk"]), Some(Some("buy milk".into())));
        assert_eq!(args(&["--capture", "buy", "milk"]), Some(Some("buy milk".into())));
        assert_eq!(args(&["--capture=--x"]), Some(Some("--x".into())));
    }

    #[test]
    fn the_folders_are_the_apps_own() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["identifier"], APP_ID);
    }

    #[test]
    fn with_no_app_running_the_line_is_added_here() {
        let l = setup("cli");
        let (conf, data) = (l.dir.join("config"), l.dir.join("data"));
        let spool_dir = spool::dir(&conf);
        // No library yet: kept, and said.
        let Next::Exit(code, message) = run(Some("first".into()), &conf, &data) else { panic!() };
        assert_eq!((code, message.contains("add a folder")), (WAITING, true));
        assert_eq!(spool::list(&spool_dir).len(), 1);
        fs::write(conf.join("config.json"), serde_json::to_string(&l.config).unwrap()).unwrap();
        let Next::Exit(code, message) = run(Some("second".into()), &conf, &data) else { panic!() };
        assert_eq!(code, ADDED, "{message}");
        assert!(spool::list(&spool_dir).is_empty());
        let note = fs::read_to_string(l.lib.join(message.strip_prefix("Added to ").unwrap())).unwrap();
        assert!(note.find("first").unwrap() < note.find("second").unwrap());
        assert_eq!(run(None, &conf, &data), Next::Window);
        assert!(matches!(run(Some(" ".into()), &conf, &data), Next::Exit(USAGE, _)));
        let _ = fs::remove_dir_all(&l.dir); // the history may still be pruning
    }

    #[test]
    fn a_running_app_gets_the_text_instead() {
        let l = setup("cli-run");
        let (conf, data) = (l.dir.join("config"), l.dir.join("data"));
        fs::create_dir_all(&conf).unwrap();
        fs::write(conf.join("config.json"), serde_json::to_string(&l.config).unwrap()).unwrap();
        let held = spool::app_lock(&spool::dir(&conf)).unwrap();
        assert!(matches!(run(Some("x".into()), &conf, &data), Next::Exit(ADDED, _)));
        assert_eq!(spool::list(&spool::dir(&conf)).len(), 1);
        assert!(!l.lib.join("Daily").exists());
        assert!(matches!(run(None, &conf, &data), Next::Exit(ADDED, _)));
        assert!(spool::take_window_request(&spool::dir(&conf)));
        drop(held);
        let _ = fs::remove_dir_all(&l.dir); // the history may still be pruning
    }
}
