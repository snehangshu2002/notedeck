//! Pages of a PDF as images, made by an installed program: `pdftoppm` (Poppler), else `mutool`
//! (MuPDF). Nothing is shipped or downloaded. The PDF may be hostile, so the program gets limits
//! on time, memory and the size of what it writes.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const MISSING: &str = "Showing PDF pages as images needs `pdftoppm` or `mutool`, and neither is installed. On Linux the user can install the package poppler-utils; on Windows, Poppler or MuPDF, with its folder on the PATH. read_file still gives the text of the PDF.";

/// A picture that is larger than this is made again smaller.
const WANTED: usize = 1_500_000;
/// One that is still larger than this is not returned.
const LARGEST: usize = 4_000_000;

pub struct Programs {
    pub pdftoppm: &'static str,
    pub mutool: &'static str,
    pub timeout: Duration,
}

impl Default for Programs {
    fn default() -> Self {
        Programs { pdftoppm: "pdftoppm", mutool: "mutool", timeout: Duration::from_secs(30) }
    }
}

pub struct Picture {
    pub data: Vec<u8>,
    pub media: &'static str,
}

#[derive(Debug)]
enum Failure {
    NotInstalled,
    Other(String),
}

/// A folder for the pictures that goes away with its content.
struct Scratch(PathBuf);

impl Scratch {
    fn new(cache: &Path) -> Result<Self, String> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = cache.join("mcp-pdf").join(format!("{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot make a temporary folder: {e}"))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(mut cmd: Command, timeout: Duration) -> Result<(), Failure> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    crate::proc::hide_window(&mut cmd);
    #[cfg(unix)]
    crate::pdftext::confine(&mut cmd, 2 << 30, Some(64 << 20));
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Failure::NotInstalled,
        _ => Failure::Other(format!("it can't be started: {e}")),
    })?;
    let stderr = child.stderr.take();
    // Drained, so that a program with much to say doesn't wait for a reader.
    let reader = std::thread::spawn(move || {
        let mut said = Vec::new();
        if let Some(mut s) = stderr {
            let _ = (&mut s).take(2000).read_to_end(&mut said);
            let _ = std::io::copy(&mut s, &mut std::io::sink());
        }
        String::from_utf8_lossy(&said).trim().to_string()
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(None) if start.elapsed() <= timeout => std::thread::sleep(Duration::from_millis(10)),
            Ok(Some(status)) => break Some(status),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    match status {
        Some(s) if s.success() => Ok(()),
        // Not joined: something the program started could still hold the pipe.
        None => Err(Failure::Other("it took too long".into())),
        Some(_) => Err(Failure::Other(reader.join().unwrap_or_default().lines().last().unwrap_or("it failed").to_string())),
    }
}

/// One page with `pdftoppm`, or with `mutool`. `pdf` must be an absolute path, so that it is
/// never read as an option.
fn page(programs: &Programs, pdf: &Path, number: u32, dir: &Path) -> Result<Picture, Failure> {
    let poppler = [("png", 1600), ("jpg", 1600), ("jpg", 1100), ("jpg", 800)];
    let mupdf = [("png", 1600), ("png", 1100), ("png", 800), ("png", 600)];
    let mut use_mutool = false;
    let mut step = 0;
    loop {
        let (kind, size) = if use_mutool { mupdf[step] } else { poppler[step] };
        let out = dir.join(format!("page.{kind}"));
        let _ = std::fs::remove_file(&out);
        let cmd = if use_mutool {
            let mut c = crate::proc::command(programs.mutool);
            c.args(["draw", "-q", "-F", "png", "-w"]).arg(size.to_string()).arg("-h").arg(size.to_string());
            c.arg("-o").arg(&out).arg(pdf).arg(number.to_string());
            c
        } else {
            let mut c = crate::proc::command(programs.pdftoppm);
            c.args(["-cropbox", "-singlefile", "-f"]).arg(number.to_string()).arg("-l").arg(number.to_string());
            c.arg("-scale-to").arg(size.to_string());
            match kind {
                "png" => c.arg("-png"),
                _ => c.args(["-jpeg", "-jpegopt", "quality=80"]),
            };
            c.arg(pdf).arg(dir.join("page"));
            c
        };
        match run(cmd, programs.timeout) {
            Err(Failure::NotInstalled) if !use_mutool => {
                use_mutool = true;
                continue;
            }
            other => other?,
        }
        let length = std::fs::metadata(&out).map_err(|_| Failure::Other("it made no picture".into()))?.len() as usize;
        step += 1;
        let last = step == poppler.len();
        if length <= WANTED || (last && length <= LARGEST) {
            let data = std::fs::read(&out).map_err(|e| Failure::Other(e.to_string()))?;
            return Ok(Picture { data, media: if kind == "png" { "image/png" } else { "image/jpeg" } });
        }
        if last {
            return Err(Failure::Other("the picture is too large".into()));
        }
    }
}

/// The pages `numbers` (from 1) of the PDF at the absolute path `pdf`.
pub fn render(programs: &Programs, pdf: &Path, numbers: &[u32], cache: &Path) -> Result<Vec<Picture>, String> {
    if !pdf.is_absolute() {
        return Err("The path of the PDF is not absolute.".into());
    }
    let scratch = Scratch::new(cache)?;
    numbers
        .iter()
        .map(|&n| {
            page(programs, pdf, n, &scratch.0).map_err(|e| match e {
                Failure::NotInstalled => MISSING.to_string(),
                Failure::Other(why) => format!("Page {n} can't be shown as an image: {why}. read_file gives the text of the PDF."),
            })
        })
        .collect()
}
