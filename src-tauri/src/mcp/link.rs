//! How `notedeck --mcp` reaches the running app: a port on this computer that only programs of
//! the same user can use, because they can read the key in `<config folder>/mcp.json`.
//!
//! The first line of a connection is the key, the second the call, and one line comes back. It
//! is not HTTP on purpose: whatever a web page sends starts with a method, so it is not the key.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager};

use super::{lock, server, Reply, R};
use crate::fsutil;
use crate::state::AppState;

const FILE: &str = "mcp.json";
const MAX_CALL: u64 = 32 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 16;
/// A program that connects has the key at hand.
const HELLO: Duration = Duration::from_secs(5);
/// Longer than any tool may take.
const ANSWER: Duration = Duration::from_secs(20 * 60);

#[derive(Serialize, Deserialize)]
struct Door {
    port: u16,
    key: String,
}

#[derive(Serialize, Deserialize)]
struct Call {
    tool: String,
    args: Value,
    /// The name the client gave itself. An older program does not send it.
    #[serde(default)]
    client: String,
}

// ------------------------------------------------------------------ the app's side

struct Open {
    stop: Arc<AtomicBool>,
    addr: SocketAddr,
    file: PathBuf,
}

static OPEN: Mutex<Option<Open>> = Mutex::new(None);

/// Open or close the door as the settings say. Called by the app that holds the app lock
/// (`desktop::start`): at start, when it takes the lock and when the settings change. True when
/// the door is wanted but could not be opened, so it has to be tried again.
pub fn tend(app: &AppHandle, config_dir: &Path) -> bool {
    let wanted = lock(&app.state::<AppState>().config).mcp_enabled;
    let mut open = lock(&OPEN);
    match (wanted, open.is_some()) {
        (true, false) => {
            let app = app.clone();
            match start(config_dir, move |tool, args, client| super::call_in_app(&app, tool, args, client)) {
                Ok(o) => *open = Some(o),
                Err(e) => eprintln!("mcp: {e}"),
            }
        }
        (false, true) => {
            if let Some(o) = open.take() {
                o.close();
            }
        }
        _ => {}
    }
    wanted && open.is_none()
}

impl Open {
    fn close(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = fs::remove_file(&self.file);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1)); // wakes `accept`
    }
}

fn start(config_dir: &Path, handle: impl Fn(&str, Value, &str) -> Reply + Send + Sync + 'static) -> R<Open> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    // Two v4 UUIDs: 244 random bits from the system.
    let key = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let file = config_dir.join(FILE);
    write_private(&file, &serde_json::to_vec(&Door { port: addr.port(), key: key.clone() }).map_err(|e| e.to_string())?)?;
    let stop = Arc::new(AtomicBool::new(false));
    let (stopped, handle) = (stop.clone(), Arc::new(handle));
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
            let (key, handle, busy) = (key.clone(), handle.clone(), busy.clone());
            std::thread::spawn(move || {
                let _ = serve(stream, &key, &*handle);
                busy.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Ok(Open { stop, addr, file })
}

/// Written so that no other user can read the key, not even for a moment.
fn write_private(file: &Path, bytes: &[u8]) -> R<()> {
    let _ = fs::remove_file(file);
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file).and_then(|mut f| f.write_all(bytes)).map_err(|e| format!("{}: {e}", file.display()))
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn serve(mut stream: TcpStream, key: &str, handle: &dyn Fn(&str, Value, &str) -> Reply) -> std::io::Result<()> {
    stream.set_read_timeout(Some(HELLO))?;
    let mut input = BufReader::new(stream.try_clone()?);
    let mut hello = Vec::new();
    input.by_ref().take(key.len() as u64 + 1).read_until(b'\n', &mut hello)?;
    if !same(&hello, format!("{key}\n").as_bytes()) {
        return Ok(());
    }
    let mut line = Vec::new();
    input.take(MAX_CALL).read_until(b'\n', &mut line)?;
    let reply = match serde_json::from_slice::<Call>(&line) {
        Ok(c) => server::guarded(|| handle(&c.tool, c.args, &c.client)),
        Err(_) => Reply::error("The call is too large, or damaged."),
    };
    let mut out = serde_json::to_vec(&reply)?;
    out.push(b'\n');
    stream.write_all(&out)
}

// ------------------------------------------------------------------ the other side

/// Have the running app answer a call.
pub fn ask(config_dir: &Path, tool: &str, args: Value, client: &str) -> R<Reply> {
    const NOT_THERE: &str = "NoteDeck is running but doesn't answer yet. Try again in a few seconds. If that doesn't help, the user should restart NoteDeck.";
    let door = fsutil::read_opt(&config_dir.join(FILE))?.and_then(|b| serde_json::from_slice::<Door>(&b).ok()).ok_or(NOT_THERE)?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, door.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|_| NOT_THERE)?;
    stream.set_read_timeout(Some(ANSWER)).map_err(|e| e.to_string())?;
    let mut out = format!("{}\n", door.key).into_bytes();
    out.extend(serde_json::to_vec(&Call { tool: tool.into(), args, client: client.into() }).map_err(|e| e.to_string())?);
    out.push(b'\n');
    if out.len() as u64 > MAX_CALL {
        return Err("The call is too large.".into());
    }
    stream.write_all(&out).map_err(|_| NOT_THERE)?;
    let mut line = Vec::new();
    BufReader::new(stream).read_until(b'\n', &mut line).map_err(|e| format!("NoteDeck stopped answering: {e}. The change may have been made: look before you try again."))?;
    if line.is_empty() {
        return Err(NOT_THERE.into()); // the key was not accepted: an old file, or another program
    }
    serde_json::from_slice(&line).map_err(|_| "NoteDeck stopped answering. The change may have been made: look before you try again.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;
    use crate::mcp::Part;

    #[test]
    fn only_a_program_with_the_key_is_answered() {
        let dir = temp_dir("mcp-link");
        assert!(ask(&dir, "x", Value::Null, "").unwrap_err().contains("doesn't answer"), "no door");
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let open = start(&dir, move |tool, args, client| {
            seen.fetch_add(1, Ordering::SeqCst);
            if tool == "panic" {
                panic!("on purpose");
            }
            Reply { parts: vec![Part::Text(format!("{tool} {args} {client}"))], error: false }
        })
        .unwrap();
        let long = "\u{e9}\n".repeat(200_000);
        let reply = ask(&dir, "echo", long.clone().into(), "Me").unwrap();
        assert_eq!(reply.parts, [Part::Text(format!("echo {} Me", Value::from(long)))]);
        assert!(ask(&dir, "panic", Value::Null, "").unwrap().error);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        for hello in ["POST / HTTP/1.1\r\nHost: x\r\n\r\n", "\n", "wrong\n{\"tool\":\"echo\",\"args\":null}\n"] {
            let mut s = TcpStream::connect(open.addr).unwrap();
            s.write_all(hello.as_bytes()).unwrap();
            let mut back = Vec::new();
            let _ = s.read_to_end(&mut back); // closed, perhaps with a reset
            assert!(back.is_empty(), "{hello}");
        }
        let file = dir.join(FILE);
        fs::write(&file, serde_json::to_vec(&Door { port: open.addr.port(), key: "0".repeat(64) }).unwrap()).unwrap();
        assert!(ask(&dir, "echo", Value::Null, "").is_err(), "a wrong key");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // As an older program sends it.
        assert_eq!(serde_json::from_str::<Call>(r#"{"tool":"a","args":null}"#).unwrap().client, "");

        open.close();
        assert!(!file.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
