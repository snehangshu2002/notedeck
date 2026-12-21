//! Text of PDF files, read in a helper process: this binary started again with [`HELPER_FLAG`]
//! set. A damaged or hostile PDF can overflow the parser's stack, which ends the process and
//! can't be caught, or make it run or allocate without end. In the app that would be a crash on
//! every start, because libraries are indexed then.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Environment variable naming the PDF the helper is to read.
const HELPER_FLAG: &str = "NOTEDECK_PDF_TEXT";
/// Printed before the result (the helper of the unit tests prints other things first).
const START: &[u8] = b"\x01notedeck-pdf\x01";
const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_OUTPUT: u64 = 64 * 1024 * 1024;
#[cfg(unix)]
const MAX_MEMORY: libc::rlim_t = 4 << 30;

#[derive(Default, Debug, PartialEq)]
pub struct PdfText {
    /// Known even when the text can't be read. `None`: not a readable PDF.
    pub page_count: Option<i64>,
    pub pages: Vec<String>,
}

/// If this process was started as the helper, do its work and exit.
pub fn helper_main() {
    if let Some(path) = std::env::var_os(HELPER_FLAG) {
        print_text(Path::new(&path));
        std::process::exit(0);
    }
}

/// Page count and pages as JSON lines, each written as soon as it is known.
fn print_text(path: &Path) {
    let Ok(mut doc) = lopdf::Document::load(path) else { return };
    let mut out = std::io::stdout().lock();
    let mut put = |line: &str| out.write_all(line.as_bytes()).and_then(|_| out.write_all(b"\n")).and_then(|_| out.flush()).is_ok();
    let count = doc.get_pages().len();
    if !put(&format!("{}{count}", String::from_utf8_lossy(START))) || (doc.is_encrypted() && doc.decrypt("").is_err()) {
        return;
    }
    for n in 1..=count as u32 {
        let mut text = String::new();
        // The parser also panics on unusual files: that page is left empty.
        let read = std::panic::AssertUnwindSafe(|| pdf_extract::output_doc_page(&doc, &mut pdf_extract::PlainTextOutput::new(&mut text), n));
        let _ = std::panic::catch_unwind(read);
        if !put(&serde_json::to_string(&text).unwrap_or_else(|_| "\"\"".into())) {
            return;
        }
    }
}

fn helper(path: &Path) -> std::io::Result<Command> {
    let mut cmd = Command::new(std::env::current_exe()?);
    #[cfg(test)]
    cmd.args(["--exact", "pdftext::tests::helper", "--nocapture"]);
    cmd.env(HELPER_FLAG, path).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    crate::sftp::hide_window(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: the closure only calls setrlimit, which is allowed between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                for (what, max) in [(libc::RLIMIT_AS, MAX_MEMORY), (libc::RLIMIT_CORE, 0)] {
                    let limit = libc::rlimit { rlim_cur: max, rlim_max: max };
                    if libc::setrlimit(what, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    Ok(cmd)
}

/// What can be read of a PDF. If the helper fails half way, the pages before that.
pub fn read(path: &Path) -> PdfText {
    read_within(path, TIMEOUT)
}

fn read_within(path: &Path, timeout: Duration) -> PdfText {
    let Ok(mut child) = helper(path).and_then(|mut c| c.spawn()) else { return PdfText::default() };
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(s) = stdout {
            let _ = s.take(MAX_OUTPUT).read_to_end(&mut out);
        }
        out // the pipe closes here, which stops a helper that has more to say
    });
    let start = Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = reader.join().unwrap_or_default();
    let Some(at) = out.windows(START.len()).position(|w| w == START) else { return PdfText::default() };
    let text = String::from_utf8_lossy(&out[at + START.len()..]);
    let mut lines = text.lines();
    PdfText {
        page_count: lines.next().and_then(|n| n.parse().ok()),
        pages: lines.map_while(|l| serde_json::from_str(l).ok()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not a test: what `helper` starts in the test binary.
    #[test]
    fn helper() {
        helper_main();
    }

    /// A PDF of these numbered objects (the first is the catalog).
    fn pdf(name: &str, objects: &[String]) -> std::path::PathBuf {
        let mut pdf = String::from("%PDF-1.4\n");
        let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for (i, o) in objects.iter().enumerate() {
            xref.push_str(&format!("{:010} 00000 n \n", pdf.len()));
            pdf.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let start = pdf.len();
        pdf.push_str(&format!("{xref}trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF", objects.len() + 1));
        let path = crate::fsutil::tests::temp_dir("pdf").join(name);
        std::fs::write(&path, pdf).unwrap();
        path
    }

    fn stream(dict: &str, body: &str) -> String {
        format!("<<{dict}/Length {}>>\nstream\n{body}\nendstream", body.len())
    }

    #[test]
    fn a_pdf_that_crashes_the_parser_does_not_crash_the_app() {
        let page = |n: u32, xobjects: &str| {
            format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 99 99]/Contents {n} 0 R/Resources<</XObject<<{xobjects}>>/Font<</A 7 0 R>>>>>>")
        };
        // Page 2 draws a form that draws itself.
        let path = pdf("loop.pdf", &[
            "<</Type/Catalog/Pages 2 0 R>>".into(),
            "<</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>>".into(),
            page(5, ""),
            page(6, "/F 8 0 R"),
            stream("", "BT /A 12 Tf 10 10 Td (Hello) Tj ET"),
            stream("", "/F Do"),
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".into(),
            stream("/Type/XObject/Subtype/Form/BBox[0 0 9 9]/Resources<</XObject<</F 8 0 R>>>>", "/F Do"),
        ]);
        let got = read(&path);
        assert_eq!(got.page_count, Some(2));
        assert_eq!(got.pages.len(), 1);
        assert_eq!(got.pages[0].trim(), "Hello", "the page before the bad one is kept");

        let deep = format!("{}{}", "[".repeat(50_000), "]".repeat(50_000));
        let nested = pdf("deep.pdf", &[format!("<</Type/Catalog/Pages 2 0 R/X {deep}>>"), "<</Type/Pages/Kids[]/Count 0>>".into()]);
        assert!(read(&nested).pages.is_empty());
        assert_eq!(read(Path::new("/nonexistent.pdf")), PdfText::default());
    }

    #[test]
    fn a_pdf_that_takes_too_long_is_given_up() {
        let start = Instant::now();
        read_within(&pdf("a.pdf", &["<</Type/Catalog>>".into()]), Duration::ZERO);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
