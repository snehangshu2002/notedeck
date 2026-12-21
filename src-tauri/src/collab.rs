//! Real-time co-editing of files in SSH libraries (Overleaf style).
//!
//! The editors merge edits themselves (Yjs CRDT in the CodeMirror bundle); this module only
//! carries their messages. For each SSH library one `ssh` session runs a tiny relay
//! (`crates/notedeck-relay`, a static Linux binary embedded in the app and copied to
//! `~/.cache/notedeck/` on the server) which forwards a room's messages to everyone else in
//! it. A room is one open file. Everyone who opens the library over SSH reaches the same relay
//! through a Unix socket in the library's `.notedeck/collab/` folder, so nothing has to be
//! installed or exposed on the server.
//!
//! Events to the UI: `collab` with `{root, path, t, from, data}` where `t` is `msg`, `left` or
//! `down` (the relay connection dropped; the editor rejoins).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::remote::{shell_quote, RemoteLib};
use crate::state::AppState;
use notedeck_types::{CollabIdentity, CollabJoin};

/// Relay binaries by server CPU (`uname -m`), built by build.rs. Empty when not built.
const RELAY_X86_64: &[u8] = include_bytes!(env!("NOTEDECK_RELAY_X86_64"));
const RELAY_AARCH64: &[u8] = include_bytes!(env!("NOTEDECK_RELAY_AARCH64"));
const RELAY_DIR: &str = ".notedeck/collab";

type R<T> = Result<T, String>;

struct Conn {
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    alive: Arc<std::sync::atomic::AtomicBool>,
    joins: Arc<Mutex<HashMap<String, Sender<Value>>>>,
}

impl Conn {
    fn send(&self, v: &Value) -> R<()> {
        let mut line = serde_json::to_string(v).map_err(|e| e.to_string())?;
        line.push('\n');
        let mut w = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(line.as_bytes()).and_then(|_| w.flush()).map_err(|_| "The collaboration relay closed".to_string())
    }

    fn alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let mut c = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let _ = c.kill();
        let _ = c.wait();
    }
}

#[derive(Default)]
pub struct Collab {
    conns: Mutex<HashMap<u32, Arc<Conn>>>,
    identity: Mutex<Option<CollabIdentity>>,
}

impl Collab {
    pub fn shutdown(&self) {
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// FNV-1a, for short stable names.
fn fnv_bytes(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn fnv(s: &str) -> u64 {
    fnv_bytes(s.as_bytes())
}

/// Socket path on the server: inside the library when short enough (so only people who can
/// open the library can join), else in /tmp.
fn socket_path(base: &str) -> String {
    let p = format!("{}/{RELAY_DIR}/relay.sock", base.trim_end_matches('/'));
    if p.len() < 100 {
        p
    } else {
        format!("/tmp/notedeck-collab-{:016x}.sock", fnv(base))
    }
}

/// The relay binary for a server CPU as `uname -m` names it.
fn relay_for(machine: &str) -> R<&'static [u8]> {
    let bin = match machine.trim() {
        "x86_64" | "amd64" => RELAY_X86_64,
        "aarch64" | "arm64" => RELAY_AARCH64,
        other => return Err(format!("Live collaboration supports x86_64 and ARM64 Linux servers (this one is {other})")),
    };
    if bin.is_empty() {
        return Err("This NoteDeck build has no collaboration relay for that server type".into());
    }
    Ok(bin)
}

/// Copy the relay to `~/.cache/notedeck/` on the server (once per version) and return its path.
fn install_relay(lib: &RemoteLib) -> R<String> {
    let mut cmd = lib.target.command();
    cmd.arg(&lib.target.dest).arg("uname -sm");
    let out = cmd.output().map_err(|e| format!("Cannot run ssh: {e}"))?;
    let uname = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (os, machine) = uname.split_once(' ').unwrap_or((&uname, ""));
    if os != "Linux" {
        return Err(format!("Live collaboration needs a Linux server (this one runs {os})"));
    }
    let bin = relay_for(machine)?;
    let sftp = lib.sftp()?;
    let home = sftp.realpath(".").map_err(String::from)?;
    let dir = format!("{}/.cache/notedeck", home.trim_end_matches('/'));
    // Named by content, so a new version never replaces one that is running.
    let path = format!("{dir}/notedeck-relay-{:016x}", fnv_bytes(bin));
    let present = sftp.stat(&path).ok().and_then(|a| a.size) == Some(bin.len() as u64);
    if !present {
        sftp.mkdir_all(&dir).map_err(String::from)?;
        sftp.write_executable(&path, bin).map_err(String::from)?;
    }
    Ok(path)
}

fn connect(app: &AppHandle, root: u32, lib: &RemoteLib) -> R<Conn> {
    let base = lib.base()?;
    let relay = install_relay(lib)?;
    // The socket lives in the library; keep the folder out of git.
    lib.mkdir(RELAY_DIR)?;
    let ignore = format!("{RELAY_DIR}/.gitignore");
    if !lib.exists(&ignore).unwrap_or(true) {
        let _ = lib.save(&ignore, b"*\n", None);
    }
    let remote_cmd = format!("exec {} connect {}", shell_quote(&relay), shell_quote(&socket_path(&base)));
    let mut cmd = lib.target.command();
    cmd.arg(&lib.target.dest).arg(remote_cmd);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Cannot run ssh: {e}"))?;
    let stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let stderr = child.stderr.take().unwrap();

    // Wait for the bridge to report that it reached the relay.
    let mut first = String::new();
    let ok = stdout.read_line(&mut first).map(|n| n > 0).unwrap_or(false) && first.contains("\"ready\"");
    if !ok {
        let _ = child.kill();
        let mut err = String::new();
        let _ = BufReader::new(stderr).read_line(&mut err);
        let _ = child.wait();
        let err = err.trim();
        return Err(if err.is_empty() {
            "Cannot start the collaboration relay on the server".into()
        } else {
            format!("Collaboration relay: {err}")
        });
    }
    std::thread::spawn(move || {
        // Drain stderr so ssh never blocks on it.
        let mut r = BufReader::new(stderr);
        let mut s = String::new();
        while r.read_line(&mut s).map(|n| n > 0).unwrap_or(false) {
            s.clear();
        }
    });

    let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let joins: Arc<Mutex<HashMap<String, Sender<Value>>>> = Arc::default();
    {
        let (alive, joins, app) = (alive.clone(), joins.clone(), app.clone());
        std::thread::spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match stdout.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                let t = v.get("t").and_then(|t| t.as_str()).unwrap_or("");
                let room = v.get("room").and_then(|r| r.as_str()).unwrap_or("").to_string();
                if t == "joined" {
                    if let Some(tx) = joins.lock().unwrap_or_else(|e| e.into_inner()).remove(&room) {
                        let _ = tx.send(v);
                    }
                    continue;
                }
                let _ = app.emit(
                    "collab",
                    json!({ "root": root, "path": room, "t": t, "from": v.get("from"), "data": v.get("data") }),
                );
            }
            alive.store(false, std::sync::atomic::Ordering::SeqCst);
            joins.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let _ = app.emit("collab", json!({ "root": root, "path": null, "t": "down" }));
        });
    }
    Ok(Conn { stdin: Mutex::new(stdin), child: Mutex::new(child), alive, joins })
}

fn conn_for(app: &AppHandle, root: u32) -> R<Arc<Conn>> {
    let collab = app.state::<Collab>();
    if let Some(c) = collab.conns.lock().unwrap_or_else(|e| e.into_inner()).get(&root) {
        if c.alive() {
            return Ok(c.clone());
        }
    }
    let lib = app
        .state::<AppState>()
        .remote(root)
        .ok_or("Live collaboration is available for libraries opened over SSH")?;
    let c = Arc::new(connect(app, root, &lib)?);
    collab.conns.lock().unwrap_or_else(|e| e.into_inner()).insert(root, c.clone());
    Ok(c)
}

fn git_config(key: &str) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    // Read-only lookup through git itself (~/.gitconfig, ~/.config/git/config, system config,
    // includes), run from the home folder so no repository's local config leaks in.
    cmd.args(["config", "--get", key]);
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        cmd.current_dir(home);
    }
    crate::sftp::hide_window(&mut cmd);
    let out = cmd.output().ok()?;
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !v.is_empty()).then_some(v)
}

/// Who you are to the other editors: your git `user.name` and `user.email`.
pub fn identity(collab: &Collab) -> CollabIdentity {
    let mut g = collab.identity.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = g.as_ref() {
        return i.clone();
    }
    let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_else(|_| "Someone".into());
    let id = CollabIdentity {
        name: git_config("user.name").unwrap_or(user),
        email: git_config("user.email").unwrap_or_default(),
    };
    *g = Some(id.clone());
    id
}

#[tauri::command]
pub fn collab_identity(collab: State<Collab>) -> CollabIdentity {
    identity(&collab)
}

/// Join the room of `path`. `peers` tells the editor whether to take the text from the
/// others (peers > 0) or from the file.
#[tauri::command]
pub async fn collab_join(app: AppHandle, root: u32, path: String) -> R<CollabJoin> {
    crate::remote::rel_parts(&path)?;
    tauri::async_runtime::spawn_blocking(move || {
        let c = conn_for(&app, root)?;
        let (tx, rx) = channel();
        c.joins.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone(), tx);
        c.send(&json!({ "t": "join", "room": path }))?;
        let v = rx.recv_timeout(Duration::from_secs(15)).map_err(|_| "The collaboration relay did not answer".to_string())?;
        Ok(CollabJoin {
            peers: v.get("peers").and_then(|p| p.as_u64()).unwrap_or(0) as u32,
            id: v.get("id").and_then(|p| p.as_u64()).unwrap_or(0) as u32,
            identity: identity(&app.state::<Collab>()),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Forward an editor message (base64 Yjs sync or awareness update) to the room.
#[tauri::command]
pub fn collab_send(collab: State<Collab>, root: u32, path: String, data: String) -> R<()> {
    let c = collab.conns.lock().unwrap_or_else(|e| e.into_inner()).get(&root).cloned().ok_or("Not connected")?;
    c.send(&json!({ "t": "msg", "room": path, "data": data }))
}

#[tauri::command]
pub fn collab_leave(collab: State<Collab>, root: u32, path: String) {
    if let Some(c) = collab.conns.lock().unwrap_or_else(|e| e.into_inner()).get(&root).cloned() {
        let _ = c.send(&json!({ "t": "leave", "room": path }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_relay_by_cpu() {
        assert!(relay_for("sparc64").is_err());
        for m in ["x86_64", "amd64", "aarch64", "arm64"] {
            // Built by build.rs when the musl targets are installed.
            if let Ok(bin) = relay_for(m) {
                assert_eq!(&bin[1..4], b"ELF");
            }
        }
    }

    #[test]
    fn socket_path_stays_short() {
        assert_eq!(socket_path("/srv/notes"), "/srv/notes/.notedeck/collab/relay.sock");
        let long = format!("/home/user/{}", "x".repeat(120));
        let p = socket_path(&long);
        assert!(p.starts_with("/tmp/notedeck-collab-") && p.len() < 100);
        assert_eq!(p, socket_path(&long));
    }
}
