//! NoteDeck collaboration relay. NoteDeck copies this static binary to the server of an SSH
//! library (`~/.cache/notedeck/`) and runs it over SSH.
//!
//! `notedeck-relay connect SOCK` bridges stdin/stdout (the SSH session) to the relay server
//! listening on the Unix socket SOCK, starting the server first if none is running.
//! `notedeck-relay serve SOCK` is that server: it forwards every message of a room (an open
//! file) to the other clients in the room. The editors merge the edits themselves (Yjs), so
//! the relay keeps no document state. It exits after 10 idle minutes.
//!
//! SOCK is `<library>/.notedeck/collab/relay.sock`. Whoever may write to the library folder may
//! join, and nobody else: joining means editing the files others have open.
//!
//! Lines are JSON:
//!   client -> relay: {"t":"join","room":R} {"t":"leave","room":R} {"t":"msg","room":R,"data":D}
//!   relay -> client: {"t":"joined","room":R,"peers":N,"id":C} {"t":"msg","room":R,"from":C,"data":D}
//!                    {"t":"left","room":R,"from":C}

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const IDLE_EXIT: Duration = Duration::from_secs(600);
/// `open` flag on Linux (the only system the relay is built for besides tests).
const O_NOFOLLOW: i32 = if cfg!(target_os = "linux") {
    if cfg!(target_arch = "aarch64") { 0o100000 } else { 0o400000 }
} else {
    0x100
};
/// Longest accepted line (a big document's first sync can be large).
const MAX_LINE: usize = 64 * 1024 * 1024;

type Out = Sender<Arc<String>>;

#[derive(Default)]
struct Hub {
    /// room -> client id -> that client's outgoing queue
    rooms: HashMap<String, HashMap<u64, Out>>,
    next_id: u64,
    clients: usize,
    idle_since: Option<Instant>,
}

fn line(v: Value) -> Arc<String> {
    let mut s = v.to_string();
    s.push('\n');
    Arc::new(s)
}

impl Hub {
    fn leave(&mut self, cid: u64, room: &str) {
        let Some(peers) = self.rooms.get_mut(room) else { return };
        if peers.remove(&cid).is_none() {
            return;
        }
        let msg = line(json!({"t": "left", "room": room, "from": cid}));
        for tx in peers.values() {
            let _ = tx.send(msg.clone());
        }
        if peers.is_empty() {
            self.rooms.remove(room);
        }
    }
}

/// Read one '\n'-terminated line of at most MAX_LINE bytes. `Ok(None)` at end of stream.
fn read_line(r: &mut impl BufRead, buf: &mut Vec<u8>) -> std::io::Result<Option<()>> {
    buf.clear();
    let n = r.by_ref().take(MAX_LINE as u64 + 1).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_LINE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "line too long"));
    }
    Ok(Some(()))
}

fn handle(hub: Arc<Mutex<Hub>>, stream: UnixStream) {
    let (tx, rx) = channel::<Arc<String>>();
    let cid = {
        let mut h = hub.lock().unwrap_or_else(|e| e.into_inner());
        h.next_id += 1;
        h.clients += 1;
        h.idle_since = None;
        h.next_id
    };
    // Writer thread: a slow client never blocks the others.
    if let Ok(mut w) = stream.try_clone() {
        std::thread::spawn(move || {
            for msg in rx {
                if w.write_all(msg.as_bytes()).is_err() {
                    break;
                }
            }
            let _ = w.shutdown(std::net::Shutdown::Both);
        });
    }

    let mut joined: HashSet<String> = HashSet::new();
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    while let Ok(Some(())) = read_line(&mut reader, &mut buf) {
        let Ok(m) = serde_json::from_slice::<Value>(&buf) else { continue };
        let Some(room) = m.get("room").and_then(Value::as_str) else { continue };
        let mut h = hub.lock().unwrap_or_else(|e| e.into_inner());
        match m.get("t").and_then(Value::as_str) {
            Some("join") => {
                let peers = h.rooms.entry(room.to_string()).or_default();
                let _ = tx.send(line(json!({"t": "joined", "room": room, "peers": peers.len(), "id": cid})));
                peers.insert(cid, tx.clone());
                joined.insert(room.to_string());
            }
            Some("leave") => {
                h.leave(cid, room);
                joined.remove(room);
            }
            Some("msg") if joined.contains(room) => {
                let out = line(json!({"t": "msg", "room": room, "from": cid, "data": m.get("data")}));
                if let Some(peers) = h.rooms.get(room) {
                    for (other, ptx) in peers {
                        if *other != cid {
                            let _ = ptx.send(out.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let mut h = hub.lock().unwrap_or_else(|e| e.into_inner());
    for r in joined {
        h.leave(cid, &r);
    }
    h.clients -= 1;
    if h.clients == 0 {
        h.idle_since = Some(Instant::now());
    }
}

/// Permissions of the socket and lock file, as (mode, group): the group and others get access if
/// they can write to the library, the folder that holds `.notedeck/collab`.
fn access_like_library(collab_dir: &Path) -> (u32, Option<u32>) {
    let library = if collab_dir.ends_with(".notedeck/collab") { collab_dir.ancestors().nth(2) } else { Some(collab_dir) };
    let Some(m) = library.and_then(|d| std::fs::metadata(d).ok()) else { return (0o600, None) };
    let may = |shift: u32| m.mode() >> shift & 0o3 == 0o3; // write and search
    (0o600 | if may(3) { 0o060 } else { 0 } | if may(0) { 0o006 } else { 0 }, Some(m.gid()))
}

fn share(path: &Path, (mode, group): (u32, Option<u32>)) {
    let owned = group.is_some_and(|g| std::fs::metadata(path).is_ok_and(|m| m.gid() == g) || std::os::unix::fs::chown(path, None, Some(g)).is_ok());
    // Access for a group other than the library's would let the wrong people in.
    let mode = if owned { mode } else { mode & !0o060 };
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

/// Go to the socket's folder and return its name there: a Unix socket path holds about 100
/// bytes, less than many library paths.
fn enter_dir(sock: &str) -> Option<(std::path::PathBuf, String)> {
    let path = Path::new(sock);
    let dir = std::fs::canonicalize(path.parent()?).ok()?;
    std::env::set_current_dir(&dir).ok()?;
    Some((dir, path.file_name()?.to_str()?.to_string()))
}

fn serve(sock: &str) -> i32 {
    let Some((dir, name)) = enter_dir(sock) else { return 1 };
    run_relay(&dir, &name)
}

fn run_relay(dir: &Path, name: &str) -> i32 {
    let sock = name;
    let access = access_like_library(dir);
    // One relay per socket: whoever holds the lock owns it.
    let lock_path = format!("{sock}.lock");
    let opened = std::fs::OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).custom_flags(O_NOFOLLOW).open(&lock_path);
    let Ok(lock) = opened else {
        return 1;
    };
    if lock.try_lock().is_err() {
        return 0; // another relay is running
    }
    share(Path::new(&lock_path), access);
    let _ = std::fs::remove_file(sock);
    let listener = match UnixListener::bind(sock) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot listen on {sock}: {e}");
            return 1;
        }
    };
    share(Path::new(sock), access);

    let hub = Arc::new(Mutex::new(Hub { idle_since: Some(Instant::now()), ..Default::default() }));
    {
        let hub = hub.clone();
        let sock = sock.to_string();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(15));
            let idle = hub.lock().unwrap_or_else(|e| e.into_inner()).idle_since;
            if idle.is_some_and(|t| t.elapsed() > IDLE_EXIT) {
                let _ = std::fs::remove_file(&sock);
                std::process::exit(0);
            }
        });
    }
    for stream in listener.incoming().flatten() {
        let hub = hub.clone();
        std::thread::spawn(move || handle(hub, stream));
    }
    drop(lock);
    0
}

fn connect(sock: &str) -> i32 {
    let Some((_, name)) = enter_dir(sock) else {
        eprintln!("cannot open the folder of {sock}");
        return 1;
    };
    let mut stream = None;
    for attempt in 0..60 {
        match UnixStream::connect(&name) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            // The relay may be about to set the permissions; after that it is final.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt > 5 => {
                eprintln!("live co-editing needs write access to the library folder");
                return 1;
            }
            Err(_) => {
                if attempt == 0 {
                    // Start the server, detached from this SSH session.
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = Command::new(exe)
                            .args(["serve", sock])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .process_group(0)
                            .spawn();
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let Some(stream) = stream else {
        eprintln!("cannot reach the collaboration relay at {sock}");
        return 1;
    };
    let mut out = std::io::stdout().lock();
    if out.write_all(b"{\"t\":\"ready\"}\n").and_then(|_| out.flush()).is_err() {
        return 1;
    }

    // stdin -> relay
    let mut to_relay = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return 1,
    };
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut to_relay);
        let _ = to_relay.shutdown(std::net::Shutdown::Both);
    });
    // relay -> stdout, flushed per read so messages go out at once
    let mut from_relay = stream;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match from_relay.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.write_all(&buf[..n]).and_then(|_| out.flush()).is_err() {
                    break;
                }
            }
        }
    }
    0
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match (args.get(1).map(String::as_str), args.get(2), args.len()) {
        (Some("serve"), Some(sock), 3) => serve(sock),
        (Some("connect"), Some(sock), 3) => connect(sock),
        (Some("--version"), _, _) => {
            println!("notedeck-relay {}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => {
            eprintln!("usage: notedeck-relay serve|connect SOCKET");
            2
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_sock(tag: &str) -> String {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("ndr-{tag}-{}-{nanos}.sock", std::process::id())).to_string_lossy().into_owned()
    }

    fn send(s: &mut UnixStream, v: Value) {
        s.write_all(format!("{v}\n").as_bytes()).unwrap();
    }

    fn recv(r: &mut BufReader<UnixStream>) -> Value {
        let mut l = String::new();
        r.read_line(&mut l).unwrap();
        serde_json::from_str(&l).unwrap()
    }

    #[test]
    fn relays_messages_within_a_room() {
        let sock = temp_sock("room");
        let s2 = sock.clone();
        std::thread::spawn(move || run_relay(Path::new("/tmp"), &s2));
        let mut a = (0..50)
            .find_map(|_| UnixStream::connect(&sock).ok().or_else(|| { std::thread::sleep(Duration::from_millis(20)); None }))
            .unwrap();
        let mut b = UnixStream::connect(&sock).unwrap();
        let mut c = UnixStream::connect(&sock).unwrap();
        let (mut ra, mut rb) = (BufReader::new(a.try_clone().unwrap()), BufReader::new(b.try_clone().unwrap()));
        let mut rc = BufReader::new(c.try_clone().unwrap());

        send(&mut a, json!({"t": "join", "room": "x.md"}));
        let ja = recv(&mut ra);
        assert_eq!((ja["t"].as_str(), ja["peers"].as_u64()), (Some("joined"), Some(0)));
        send(&mut b, json!({"t": "join", "room": "x.md"}));
        assert_eq!(recv(&mut rb)["peers"], 1);
        send(&mut c, json!({"t": "join", "room": "other.md"}));
        assert_eq!(recv(&mut rc)["peers"], 0);

        send(&mut a, json!({"t": "msg", "room": "x.md", "data": "AAE="}));
        let got = recv(&mut rb);
        assert_eq!((got["t"].as_str(), got["data"].as_str(), got["from"].clone()), (Some("msg"), Some("AAE="), ja["id"].clone()));

        drop(ra);
        a.shutdown(std::net::Shutdown::Both).unwrap();
        let left = recv(&mut rb);
        assert_eq!((left["t"].as_str(), left["from"].clone()), (Some("left"), ja["id"].clone()));

        // c is in another room and saw nothing.
        c.set_read_timeout(Some(Duration::from_millis(150))).unwrap();
        let mut l = String::new();
        assert!(rc.read_line(&mut l).is_err() || l.is_empty());
        let _ = std::fs::remove_file(&sock);
    }

    #[test]
    fn only_those_who_may_write_to_the_library_can_join() {
        let lib = std::env::temp_dir().join(format!("ndr-access-{}", std::process::id()));
        let collab = lib.join(".notedeck/collab");
        std::fs::create_dir_all(&collab).unwrap();
        for (folder, want) in [(0o755, 0o600), (0o700, 0o600), (0o775, 0o660), (0o777, 0o666), (0o757, 0o606)] {
            std::fs::set_permissions(&lib, std::fs::Permissions::from_mode(folder)).unwrap();
            let access = access_like_library(&collab);
            assert_eq!(access.0, want, "{folder:o}");
            let f = collab.join("f");
            std::fs::write(&f, "").unwrap();
            share(&f, access);
            assert_eq!(std::fs::metadata(&f).unwrap().mode() & 0o777, want);
            share(&f, (access.0, None));
            assert_eq!(std::fs::metadata(&f).unwrap().mode() & 0o070, 0, "not the library's group");
        }
        std::fs::remove_dir_all(&lib).unwrap();
    }

    #[test]
    fn rejects_overlong_lines() {
        let mut r = BufReader::new(std::io::Cursor::new(vec![b'a'; MAX_LINE + 10]));
        let mut buf = Vec::new();
        assert!(read_line(&mut r, &mut buf).is_err());
        let mut r = BufReader::new(std::io::Cursor::new(b"ok\n".to_vec()));
        assert!(read_line(&mut r, &mut buf).unwrap().is_some());
        assert_eq!(buf, b"ok\n");
    }
}
