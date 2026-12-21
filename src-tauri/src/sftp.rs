//! A small SFTP (version 3) client that talks through the system `ssh` program
//! (`ssh -s <host> sftp`). Using OpenSSH means the user's keys, agent, `~/.ssh/config`
//! (aliases, ProxyJump, ports) and `known_hosts` all work as they do in a terminal.
//!
//! Requests are tagged with ids and a reader thread hands each reply to the caller
//! waiting for it, so several threads can use one connection at once and large reads
//! and writes are pipelined.

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FXP_INIT: u8 = 1;
const FXP_VERSION: u8 = 2;
const FXP_OPEN: u8 = 3;
const FXP_CLOSE: u8 = 4;
const FXP_READ: u8 = 5;
const FXP_WRITE: u8 = 6;
const FXP_LSTAT: u8 = 7;
const FXP_OPENDIR: u8 = 11;
const FXP_READDIR: u8 = 12;
const FXP_REMOVE: u8 = 13;
const FXP_MKDIR: u8 = 14;
const FXP_REALPATH: u8 = 16;
const FXP_STAT: u8 = 17;
const FXP_RENAME: u8 = 18;
const FXP_STATUS: u8 = 101;
const FXP_HANDLE: u8 = 102;
const FXP_DATA: u8 = 103;
const FXP_NAME: u8 = 104;
const FXP_ATTRS: u8 = 105;
const FXP_EXTENDED: u8 = 200;

const FX_OK: u32 = 0;
const FX_EOF: u32 = 1;
const FX_NO_SUCH_FILE: u32 = 2;
const FX_PERMISSION_DENIED: u32 = 3;

const ATTR_SIZE: u32 = 0x1;
const ATTR_UIDGID: u32 = 0x2;
const ATTR_PERMISSIONS: u32 = 0x4;
const ATTR_ACMODTIME: u32 = 0x8;
const ATTR_EXTENDED: u32 = 0x8000_0000;

const OPEN_READ: u32 = 0x1;
const OPEN_WRITE: u32 = 0x2;
const OPEN_CREAT: u32 = 0x8;
const OPEN_TRUNC: u32 = 0x10;
const OPEN_EXCL: u32 = 0x20;

/// Bytes per READ/WRITE request (OpenSSH accepts up to 256 KiB, 32 KiB is the safe minimum).
const CHUNK: u32 = 32 * 1024;
/// Requests kept in flight while streaming a file.
const PIPELINE: usize = 16;
/// Largest file read or written in one call.
pub const MAX_FILE: u64 = 512 * 1024 * 1024;
/// Most entries of one folder.
const MAX_DIR_ENTRIES: usize = 500_000;
const REPLY_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Attrs {
    pub size: Option<u64>,
    pub perms: Option<u32>,
    pub mtime: Option<u32>,
}

impl Attrs {
    pub fn is_dir(&self) -> bool {
        self.perms.is_some_and(|p| p & 0o170000 == 0o040000)
    }
    pub fn is_symlink(&self) -> bool {
        self.perms.is_some_and(|p| p & 0o170000 == 0o120000)
    }
}

#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub attrs: Attrs,
}

/// An SFTP error. `NotFound` is kept apart so callers can tell "missing" from "failed".
#[derive(Debug, Clone, PartialEq)]
pub enum SftpError {
    NotFound,
    Denied,
    Status(u32, String),
    Connection(String),
}

impl std::fmt::Display for SftpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SftpError::NotFound => write!(f, "No such file or folder on the server"),
            SftpError::Denied => write!(f, "Permission denied on the server"),
            SftpError::Status(code, msg) if msg.is_empty() => write!(f, "SFTP error {code}"),
            SftpError::Status(_, msg) => write!(f, "{msg}"),
            SftpError::Connection(msg) => write!(f, "{msg}"),
        }
    }
}

impl From<SftpError> for String {
    fn from(e: SftpError) -> String {
        e.to_string()
    }
}

pub type Res<T> = Result<T, SftpError>;

// ------------------------------------------------------------------ wire encoding

#[derive(Default)]
struct Buf(Vec<u8>);

impl Buf {
    fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn u64(mut self, v: u64) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn bytes(mut self, v: &[u8]) -> Self {
        self = self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
        self
    }
    fn str(self, v: &str) -> Self {
        self.bytes(v.as_bytes())
    }
    fn attrs(self, a: &Attrs) -> Self {
        let mut flags = 0;
        if a.size.is_some() {
            flags |= ATTR_SIZE;
        }
        if a.perms.is_some() {
            flags |= ATTR_PERMISSIONS;
        }
        if a.mtime.is_some() {
            flags |= ATTR_ACMODTIME;
        }
        let mut b = self.u32(flags);
        if let Some(s) = a.size {
            b = b.u64(s);
        }
        if let Some(p) = a.perms {
            b = b.u32(p);
        }
        if let Some(m) = a.mtime {
            b = b.u32(m).u32(m);
        }
        b
    }
}

struct Rd<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Rd { b, i: 0 }
    }
    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        if self.i + n > self.b.len() {
            return Err(SftpError::Connection("Malformed SFTP reply".into()));
        }
        let s = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(s)
    }
    fn u8(&mut self) -> Res<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Res<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Res<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> Res<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn string(&mut self) -> Res<String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
    fn attrs(&mut self) -> Res<Attrs> {
        let flags = self.u32()?;
        let mut a = Attrs::default();
        if flags & ATTR_SIZE != 0 {
            a.size = Some(self.u64()?);
        }
        if flags & ATTR_UIDGID != 0 {
            self.u32()?;
            self.u32()?;
        }
        if flags & ATTR_PERMISSIONS != 0 {
            a.perms = Some(self.u32()?);
        }
        if flags & ATTR_ACMODTIME != 0 {
            self.u32()?;
            a.mtime = Some(self.u32()?);
        }
        if flags & ATTR_EXTENDED != 0 {
            let n = self.u32()?;
            for _ in 0..n {
                self.bytes()?;
                self.bytes()?;
            }
        }
        Ok(a)
    }
}

/// One reply packet: (type, body after the request id).
type Reply = (u8, Vec<u8>);

fn status_error(body: &[u8]) -> Res<()> {
    let mut r = Rd::new(body);
    let code = r.u32()?;
    let msg = r.string().unwrap_or_default();
    match code {
        FX_OK => Ok(()),
        FX_NO_SUCH_FILE => Err(SftpError::NotFound),
        FX_PERMISSION_DENIED => Err(SftpError::Denied),
        c => Err(SftpError::Status(c, msg)),
    }
}

// ------------------------------------------------------------------ connection

/// Environment variable that makes the NoteDeck binary act as ssh's password helper
/// (`SSH_ASKPASS`): see `askpass_main` in main.rs.
pub const ASKPASS_FLAG: &str = "NOTEDECK_ASKPASS";
/// The password handed to that helper. It only lives in the environment of the `ssh`
/// processes NoteDeck starts (readable by the same user only), never on disk.
pub const ASKPASS_SECRET: &str = "NOTEDECK_SSH_PASSWORD";

/// How to reach the server: everything `ssh` needs except the remote command.
#[derive(Debug, Clone)]
pub struct SshTarget {
    /// `host`, `user@host` or an alias from `~/.ssh/config`.
    pub dest: String,
    pub port: Option<u16>,
    /// Folder for OpenSSH connection sharing sockets (Unix only), if usable.
    pub control_dir: Option<std::path::PathBuf>,
    /// Password typed in NoteDeck for this session (shared by clones), if any.
    pub password: Arc<Mutex<Option<String>>>,
}

impl SshTarget {
    pub fn new(dest: String, port: Option<u16>, control_dir: Option<std::path::PathBuf>) -> SshTarget {
        SshTarget { dest, port, control_dir, password: Arc::default() }
    }

    pub fn set_password(&self, password: Option<String>) {
        *self.password.lock().unwrap_or_else(|e| e.into_inner()) = password.filter(|p| !p.is_empty());
    }

    /// `ssh` for unattended use: new host keys accepted once, dead connections noticed.
    /// Keys and ssh-agent are always tried; with a password set, ssh gets it from NoteDeck
    /// (via `SSH_ASKPASS`) instead of prompting on a terminal, else password logins are off.
    pub fn command(&self) -> Command {
        let mut cmd = Command::new("ssh");
        let password = self.password.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match (&password, std::env::current_exe()) {
            (Some(pw), Ok(exe)) => {
                cmd.args(["-o", "BatchMode=no", "-o", "NumberOfPasswordPrompts=1"]);
                cmd.env("SSH_ASKPASS", exe);
                cmd.env("SSH_ASKPASS_REQUIRE", "force");
                // Older OpenSSH only uses SSH_ASKPASS when DISPLAY is set.
                if std::env::var_os("DISPLAY").is_none() {
                    cmd.env("DISPLAY", ":0");
                }
                cmd.env(ASKPASS_FLAG, "1");
                cmd.env(ASKPASS_SECRET, pw);
            }
            _ => {
                cmd.args(["-o", "BatchMode=yes"]);
            }
        }
        cmd.args([
            "-o", "StrictHostKeyChecking=accept-new",
            "-o", "ServerAliveInterval=15",
            "-o", "ServerAliveCountMax=3",
            "-o", "ConnectTimeout=15",
        ]);
        if let Some(dir) = &self.control_dir {
            // Reuse one authenticated connection for SFTP, git and the collaboration relay.
            cmd.arg("-o").arg("ControlMaster=auto");
            cmd.arg("-o").arg(format!("ControlPath={}/%C", dir.display()));
            cmd.arg("-o").arg("ControlPersist=300");
        }
        if let Some(p) = self.port {
            cmd.arg("-p").arg(p.to_string());
        }
        hide_window(&mut cmd);
        cmd
    }
}

#[cfg(windows)]
pub fn hide_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}

#[cfg(not(windows))]
pub fn hide_window(_cmd: &mut Command) {}

pub struct Sftp {
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    pending: Arc<Mutex<HashMap<u32, Sender<Reply>>>>,
    next_id: AtomicU32,
    alive: Arc<AtomicBool>,
    stderr: Arc<Mutex<String>>,
    pub extensions: Vec<String>,
}

impl Drop for Sftp {
    fn drop(&mut self) {
        let mut c = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// Shorten collected error output to its last part.
fn keep_end(s: &mut String) {
    if s.len() > 8192 {
        let mut cut = s.len() - 4096;
        while !s.is_char_boundary(cut) {
            cut += 1;
        }
        s.drain(..cut);
    }
}

fn read_packet(r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > 1024 * 1024 + 1024 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bad SFTP packet length"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(body)
}

impl Sftp {
    pub fn connect(target: &SshTarget) -> Res<Sftp> {
        let mut cmd = target.command();
        cmd.arg("-s").arg(&target.dest).arg("sftp");
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| SftpError::Connection(format!("Cannot run ssh ({e}). Is OpenSSH installed?")))?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut err_pipe = child.stderr.take().unwrap();
        let stderr = Arc::new(Mutex::new(String::new()));
        {
            let stderr = stderr.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                while let Ok(n) = err_pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut s = stderr.lock().unwrap_or_else(|e| e.into_inner());
                    s.push_str(&String::from_utf8_lossy(&buf[..n]));
                    keep_end(&mut s);
                }
            });
        }
        let fail = |child: &mut Child, stderr: &Mutex<String>, what: &str| {
            let _ = child.kill();
            let _ = child.wait();
            std::thread::sleep(Duration::from_millis(50));
            let msg = stderr.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string();
            SftpError::Connection(if msg.is_empty() { what.to_string() } else { explain_ssh_error(&msg) })
        };

        // Handshake on this thread, before the reader thread takes over stdout.
        let init = Buf::default().u8(FXP_INIT).u32(3).0;
        if write_frame(&mut stdin, &init).is_err() {
            return Err(fail(&mut child, &stderr, "SSH connection closed"));
        }
        let pkt = match read_packet(&mut stdout) {
            Ok(p) => p,
            Err(_) => return Err(fail(&mut child, &stderr, "SSH connection closed during login")),
        };
        let mut r = Rd::new(&pkt);
        if r.u8()? != FXP_VERSION {
            return Err(fail(&mut child, &stderr, "The server did not answer as an SFTP server"));
        }
        let _version = r.u32()?;
        let mut extensions = Vec::new();
        while r.i < pkt.len() {
            let Ok(name) = r.string() else { break };
            let _ = r.bytes();
            extensions.push(name);
        }

        let pending: Arc<Mutex<HashMap<u32, Sender<Reply>>>> = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        {
            let pending = pending.clone();
            let alive = alive.clone();
            std::thread::spawn(move || {
                loop {
                    let Ok(pkt) = read_packet(&mut stdout) else { break };
                    if pkt.len() < 5 {
                        continue;
                    }
                    let ty = pkt[0];
                    let id = u32::from_be_bytes(pkt[1..5].try_into().unwrap());
                    let tx = pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    if let Some(tx) = tx {
                        let _ = tx.send((ty, pkt[5..].to_vec()));
                    }
                }
                alive.store(false, Ordering::SeqCst);
                // Dropping the senders wakes every waiting caller with an error.
                pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
            });
        }

        Ok(Sftp {
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            pending,
            next_id: AtomicU32::new(1),
            alive,
            stderr,
            extensions,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn lost(&self) -> SftpError {
        let msg = self.stderr.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string();
        SftpError::Connection(if msg.is_empty() {
            "Lost the connection to the server".into()
        } else {
            format!("Lost the connection to the server: {}", explain_ssh_error(&msg))
        })
    }

    /// Send a request (`ty`, then `body` after the id) and get a receiver for its reply.
    fn send(&self, ty: u8, body: &[u8]) -> Res<Receiver<Reply>> {
        if !self.is_alive() {
            return Err(self.lost());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let mut frame = Vec::with_capacity(body.len() + 5);
        frame.push(ty);
        frame.extend_from_slice(&id.to_be_bytes());
        frame.extend_from_slice(body);
        let mut w = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        if write_frame(&mut *w, &frame).is_err() {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(self.lost());
        }
        Ok(rx)
    }

    fn wait(&self, rx: Receiver<Reply>) -> Res<Reply> {
        rx.recv_timeout(REPLY_TIMEOUT).map_err(|_| {
            if self.is_alive() {
                SftpError::Connection("The server stopped answering".into())
            } else {
                self.lost()
            }
        })
    }

    fn call(&self, ty: u8, body: &[u8]) -> Res<Reply> {
        let rx = self.send(ty, body)?;
        self.wait(rx)
    }

    fn expect_status(&self, ty: u8, body: &[u8]) -> Res<()> {
        let (rt, b) = self.call(ty, body)?;
        if rt != FXP_STATUS {
            return Err(SftpError::Connection("Unexpected SFTP reply".into()));
        }
        status_error(&b)
    }

    fn expect_handle(&self, ty: u8, body: &[u8]) -> Res<Vec<u8>> {
        let (rt, b) = self.call(ty, body)?;
        match rt {
            FXP_HANDLE => Ok(Rd::new(&b).bytes()?.to_vec()),
            FXP_STATUS => {
                status_error(&b)?;
                Err(SftpError::Connection("Unexpected SFTP reply".into()))
            }
            _ => Err(SftpError::Connection("Unexpected SFTP reply".into())),
        }
    }

    fn expect_attrs(&self, ty: u8, body: &[u8]) -> Res<Attrs> {
        let (rt, b) = self.call(ty, body)?;
        match rt {
            FXP_ATTRS => Rd::new(&b).attrs(),
            FXP_STATUS => {
                status_error(&b)?;
                Err(SftpError::Connection("Unexpected SFTP reply".into()))
            }
            _ => Err(SftpError::Connection("Unexpected SFTP reply".into())),
        }
    }

    fn close_handle(&self, h: &[u8]) {
        let _ = self.expect_status(FXP_CLOSE, &Buf::default().bytes(h).0);
    }

    // ------------------------------------------------------------------ operations

    pub fn realpath(&self, path: &str) -> Res<String> {
        let (rt, b) = self.call(FXP_REALPATH, &Buf::default().str(path).0)?;
        match rt {
            FXP_NAME => {
                let mut r = Rd::new(&b);
                if r.u32()? == 0 {
                    return Err(SftpError::NotFound);
                }
                r.string()
            }
            FXP_STATUS => {
                status_error(&b)?;
                Err(SftpError::NotFound)
            }
            _ => Err(SftpError::Connection("Unexpected SFTP reply".into())),
        }
    }

    /// Attributes, following symlinks.
    pub fn stat(&self, path: &str) -> Res<Attrs> {
        self.expect_attrs(FXP_STAT, &Buf::default().str(path).0)
    }

    /// Attributes of the entry itself (a symlink is reported as a symlink).
    pub fn lstat(&self, path: &str) -> Res<Attrs> {
        self.expect_attrs(FXP_LSTAT, &Buf::default().str(path).0)
    }

    pub fn exists(&self, path: &str) -> Res<bool> {
        match self.lstat(path) {
            Ok(_) => Ok(true),
            Err(SftpError::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn read_dir(&self, path: &str) -> Res<Vec<DirEntry>> {
        let h = self.expect_handle(FXP_OPENDIR, &Buf::default().str(path).0)?;
        let mut out = Vec::new();
        let result = loop {
            let (rt, b) = match self.call(FXP_READDIR, &Buf::default().bytes(&h).0) {
                Ok(r) => r,
                Err(e) => break Err(e),
            };
            match rt {
                FXP_NAME => {
                    let mut r = Rd::new(&b);
                    let n = r.u32()?;
                    for _ in 0..n {
                        let name = r.string()?;
                        let _long = r.bytes()?;
                        let attrs = r.attrs()?;
                        if name != "." && name != ".." {
                            out.push(DirEntry { name, attrs });
                        }
                    }
                    if n == 0 || out.len() > MAX_DIR_ENTRIES {
                        break Err(SftpError::Status(4, "The server's folder listing does not end".into()));
                    }
                }
                FXP_STATUS => {
                    let mut r = Rd::new(&b);
                    let code = r.u32()?;
                    break if code == FX_EOF { Ok(()) } else { status_error(&b) };
                }
                _ => break Err(SftpError::Connection("Unexpected SFTP reply".into())),
            }
        };
        self.close_handle(&h);
        result.map(|_| out)
    }

    pub fn read(&self, path: &str) -> Res<Vec<u8>> {
        let size = self.stat(path)?.size.unwrap_or(0);
        if size > MAX_FILE {
            return Err(SftpError::Status(4, "The file is too large to open over SSH".into()));
        }
        let h = self.expect_handle(
            FXP_OPEN,
            &Buf::default().str(path).u32(OPEN_READ).attrs(&Attrs::default()).0,
        )?;
        let result = self.read_handle(&h, size);
        self.close_handle(&h);
        result
    }

    /// Read from offset 0 to the end of file, keeping `PIPELINE` requests in flight.
    fn read_handle(&self, h: &[u8], size_hint: u64) -> Res<Vec<u8>> {
        let mut out: Vec<u8> = Vec::with_capacity(size_hint.min(MAX_FILE) as usize);
        loop {
            let off = out.len() as u64;
            let mut batch = Vec::new();
            for k in 0..PIPELINE as u64 {
                let o = off + k * CHUNK as u64;
                if k > 0 && o >= size_hint {
                    break;
                }
                batch.push((o, self.send(FXP_READ, &Buf::default().bytes(h).u64(o).u32(CHUNK).0)?));
            }
            let mut eof = false;
            let mut gap = false;
            for (o, rx) in batch {
                let (rt, b) = self.wait(rx)?;
                if eof || gap {
                    continue; // drain replies past the end or after a short read
                }
                match rt {
                    FXP_DATA => {
                        let data = Rd::new(&b).bytes()?;
                        if data.is_empty() {
                            return Err(SftpError::Connection("Malformed SFTP reply".into()));
                        }
                        if o != out.len() as u64 {
                            gap = true;
                            continue;
                        }
                        out.extend_from_slice(data);
                        if (data.len() as u32) < CHUNK {
                            gap = true; // short read: continue from where it stopped
                        }
                    }
                    FXP_STATUS => {
                        if Rd::new(&b).u32()? == FX_EOF {
                            eof = true;
                        } else {
                            status_error(&b)?;
                        }
                    }
                    _ => return Err(SftpError::Connection("Unexpected SFTP reply".into())),
                }
            }
            if out.len() as u64 > MAX_FILE {
                return Err(SftpError::Status(4, "The file is too large to open over SSH".into()));
            }
            if eof {
                return Ok(out);
            }
        }
    }

    fn write_new(&self, path: &str, data: &[u8], excl: bool, perms: Option<u32>) -> Res<()> {
        let flags = OPEN_WRITE | OPEN_CREAT | OPEN_TRUNC | if excl { OPEN_EXCL } else { 0 };
        let attrs = Attrs { perms, ..Default::default() };
        let h = self.expect_handle(FXP_OPEN, &Buf::default().str(path).u32(flags).attrs(&attrs).0)?;
        let mut result = Ok(());
        let mut inflight = std::collections::VecDeque::new();
        for (i, chunk) in data.chunks(CHUNK as usize).enumerate() {
            match self.send(FXP_WRITE, &Buf::default().bytes(&h).u64(i as u64 * CHUNK as u64).bytes(chunk).0) {
                Ok(rx) => inflight.push_back(rx),
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
            if inflight.len() >= PIPELINE {
                if let Err(e) = self.wait_status(inflight.pop_front().unwrap()) {
                    result = Err(e);
                    break;
                }
            }
        }
        for rx in inflight {
            let r = self.wait_status(rx);
            if result.is_ok() {
                result = r;
            }
        }
        let close = self.expect_status(FXP_CLOSE, &Buf::default().bytes(&h).0);
        result.and(close)
    }

    fn wait_status(&self, rx: Receiver<Reply>) -> Res<()> {
        let (rt, b) = self.wait(rx)?;
        if rt != FXP_STATUS {
            return Err(SftpError::Connection("Unexpected SFTP reply".into()));
        }
        status_error(&b)
    }

    /// Write a whole file, replacing it atomically when the server supports POSIX rename:
    /// the data goes to a temporary file next to it first, so readers never see half a file.
    pub fn write(&self, path: &str, data: &[u8]) -> Res<()> {
        let existing = self.stat(path).ok();
        if existing.as_ref().is_some_and(|a| a.is_dir()) {
            return Err(SftpError::Status(4, "A folder has that name".into()));
        }
        let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let tmp = format!("{dir}/.nd-{}-{nanos:x}.tmp", std::process::id());
        let perms = existing.as_ref().and_then(|a| a.perms).map(|p| p & 0o7777);
        let written = self.write_new(&tmp, data, false, perms).and_then(|_| {
            if self.has_posix_rename() {
                self.posix_rename(&tmp, path)
            } else {
                self.swap_in(&tmp, path, existing.is_some())
            }
        });
        if written.is_err() {
            let _ = self.remove(&tmp);
        }
        match written {
            // The folder is read-only but the file may not be. Any other failure (disk full,
            // connection lost) must leave the old file as it is.
            Err(SftpError::Denied) if existing.is_some() => self.write_new(path, data, false, None),
            r => r,
        }
    }

    /// Put `tmp` in the place of `path` on servers whose rename never replaces a file.
    fn swap_in(&self, tmp: &str, path: &str, exists: bool) -> Res<()> {
        if !exists {
            return self.rename(tmp, path);
        }
        let old = format!("{tmp}.old");
        self.rename(path, &old)?;
        if let Err(e) = self.rename(tmp, path) {
            let _ = self.rename(&old, path);
            return Err(e);
        }
        let _ = self.remove(&old);
        Ok(())
    }

    /// Write an executable (mode 0755), atomically: it appears complete or not at all.
    pub fn write_executable(&self, path: &str, data: &[u8]) -> Res<()> {
        let tmp = format!("{path}.nd-{}.tmp", std::process::id());
        self.write_new(&tmp, data, false, Some(0o755))?;
        let r = if self.has_posix_rename() { self.posix_rename(&tmp, path) } else { self.rename(&tmp, path) };
        if r.is_err() {
            let _ = self.remove(&tmp);
        }
        r
    }

    /// Create a file that must not exist yet.
    pub fn create(&self, path: &str, data: &[u8], perms: Option<u32>) -> Res<()> {
        self.write_new(path, data, true, perms)
    }

    pub fn mkdir(&self, path: &str) -> Res<()> {
        self.expect_status(FXP_MKDIR, &Buf::default().str(path).attrs(&Attrs::default()).0)
    }

    pub fn mkdir_all(&self, path: &str) -> Res<()> {
        if self.stat(path).map(|a| a.is_dir()).unwrap_or(false) {
            return Ok(());
        }
        if let Some((parent, _)) = path.rsplit_once('/') {
            if !parent.is_empty() {
                self.mkdir_all(parent)?;
            }
        }
        match self.mkdir(path) {
            Ok(()) => Ok(()),
            Err(e) => {
                if self.stat(path).map(|a| a.is_dir()).unwrap_or(false) {
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }

    pub fn remove(&self, path: &str) -> Res<()> {
        self.expect_status(FXP_REMOVE, &Buf::default().str(path).0)
    }

    pub fn has_posix_rename(&self) -> bool {
        self.extensions.iter().any(|e| e == "posix-rename@openssh.com")
    }

    fn posix_rename(&self, from: &str, to: &str) -> Res<()> {
        self.expect_status(
            FXP_EXTENDED,
            &Buf::default().str("posix-rename@openssh.com").str(from).str(to).0,
        )
    }

    /// Rename; fails if `to` exists (plain SFTP v3 semantics).
    pub fn rename(&self, from: &str, to: &str) -> Res<()> {
        self.expect_status(FXP_RENAME, &Buf::default().str(from).str(to).0)
    }
}

fn write_frame(w: &mut impl Write, body: &[u8]) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(body);
    w.write_all(&frame)?;
    w.flush()
}

/// Turn common OpenSSH errors into advice.
pub fn explain_ssh_error(stderr: &str) -> String {
    let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(stderr).trim();
    if stderr.contains("Permission denied") {
        format!("{last}. Check the password, or set up key login once with `ssh-copy-id <host>`.")
    } else if stderr.contains("Host key verification failed") || stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        format!("{last}. The server's host key does not match ~/.ssh/known_hosts; check it with `ssh <host>` in a terminal.")
    } else if stderr.contains("Could not resolve hostname") {
        format!("{last}. Check the host name, or add it to ~/.ssh/config.")
    } else {
        last.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_output_is_cut_between_characters() {
        for lead in 0..3 {
            let mut s = format!("{}{}", "x".repeat(lead), "€".repeat(3000));
            keep_end(&mut s);
            assert!(s.len() <= 4096 && s.ends_with('€'));
        }
    }

    #[test]
    fn attrs_roundtrip_and_kinds() {
        let a = Attrs { size: Some(42), perms: Some(0o100644), mtime: Some(1_700_000_000) };
        let b = Buf::default().attrs(&a).0;
        let back = Rd::new(&b).attrs().unwrap();
        assert_eq!(back, a);
        assert!(!back.is_dir() && !back.is_symlink());
        assert!(Attrs { perms: Some(0o040755), ..Default::default() }.is_dir());
        assert!(Attrs { perms: Some(0o120777), ..Default::default() }.is_symlink());
    }

    #[test]
    fn status_codes_map_to_errors() {
        let ok = Buf::default().u32(FX_OK).str("").str("").0;
        assert!(status_error(&ok).is_ok());
        let nf = Buf::default().u32(FX_NO_SUCH_FILE).str("No such file").str("").0;
        assert_eq!(status_error(&nf), Err(SftpError::NotFound));
        let other = Buf::default().u32(4).str("Failure").str("").0;
        assert_eq!(status_error(&other), Err(SftpError::Status(4, "Failure".into())));
    }

    #[test]
    fn explains_auth_failures() {
        let m = explain_ssh_error("user@host: Permission denied (publickey).\n");
        assert!(m.contains("ssh-copy-id"));
    }
}
