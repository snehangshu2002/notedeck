//! Text of PDF files, read in a helper process: this binary started again with [`HELPER_FLAG`]
//! set. A damaged or hostile PDF can overflow the parser's stack, which ends the process and
//! can't be caught, or make it run or allocate without end. In the app that would be a crash on
//! every start, because libraries are indexed then.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Environment variable naming the PDF the helper is to read.
const HELPER_FLAG: &str = "NOTEDECK_PDF_TEXT";
/// With it, the helper says where the letters of this page are (0: only the page count).
const PAGE_FLAG: &str = "NOTEDECK_PDF_PAGE";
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
        match std::env::var(PAGE_FLAG).ok().and_then(|n| n.parse().ok()) {
            Some(n) => layout::print(Path::new(&path), n),
            None => print_text(Path::new(&path)),
        }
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
    cmd.env(HELPER_FLAG, path).env_remove(PAGE_FLAG).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    crate::proc::hide_window(&mut cmd);
    #[cfg(unix)]
    confine(&mut cmd, MAX_MEMORY, None);
    Ok(cmd)
}

/// Limits for a program that reads a file which may be hostile: memory, the size of what it
/// writes, and no core dump.
#[cfg(unix)]
pub fn confine(cmd: &mut Command, memory: libc::rlim_t, file_size: Option<libc::rlim_t>) {
    use std::os::unix::process::CommandExt;
    // SAFETY: the closure only calls setrlimit, which is allowed between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            let limits = [
                // macOS may refuse a limit on the address space, and the program would then not start.
                #[cfg(not(target_os = "macos"))]
                (libc::RLIMIT_AS, Some(memory)),
                (libc::RLIMIT_CORE, Some(0)),
                (libc::RLIMIT_FSIZE, file_size),
            ];
            #[cfg(target_os = "macos")]
            let _ = memory;
            for (what, max) in limits {
                let Some(max) = max else { continue };
                let limit = libc::rlimit { rlim_cur: max, rlim_max: max };
                if libc::setrlimit(what, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// What can be read of a PDF. If the helper fails half way, the pages before that.
pub fn read(path: &Path) -> PdfText {
    read_within(path, TIMEOUT)
}

fn read_within(path: &Path, timeout: Duration) -> PdfText {
    let Some(text) = output(helper(path), timeout) else { return PdfText::default() };
    let mut lines = text.lines();
    PdfText {
        page_count: lines.next().and_then(|n| n.parse().ok()),
        pages: lines.map_while(|l| serde_json::from_str(l).ok()).collect(),
    }
}

/// What the helper printed, until it ended or was stopped.
fn output(cmd: std::io::Result<Command>, timeout: Duration) -> Option<String> {
    let mut child = cmd.and_then(|mut c| c.spawn()).ok()?;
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
    let at = out.windows(START.len()).position(|w| w == START)?;
    Some(String::from_utf8_lossy(&out[at + START.len()..]).into_owned())
}

/// A letter of a page. Places are in points as the page is shown, from its top left corner.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Glyph {
    pub text: String,
    /// Where it starts on the baseline.
    pub at: [f64; 2],
    /// To where it ends on the baseline.
    pub along: [f64; 2],
    /// Up by the size of the font.
    pub up: [f64; 2],
    /// From a font whose measures can't be trusted.
    pub unsure: bool,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct PageLayout {
    pub width: f64,
    pub height: f64,
    /// In the order the page draws them.
    pub glyphs: Vec<Glyph>,
}

#[derive(Debug)]
pub struct PageRead {
    /// `None`: not a readable PDF.
    pub page_count: Option<u32>,
    /// `Err` says why the letters can't be placed. `None` if no page was asked for or there is none.
    pub layout: Option<Result<PageLayout, String>>,
}

/// The page count, and for `page` (from 1) where its letters are.
pub fn read_page(path: &Path, page: u32, timeout: Duration) -> PageRead {
    let cmd = helper(path).map(|mut c| {
        c.env(PAGE_FLAG, page.to_string());
        c
    });
    let text = output(cmd, timeout).unwrap_or_default();
    let mut lines = text.lines();
    let page_count: Option<u32> = lines.next().and_then(|n| n.parse().ok());
    let layout = lines.next().map(|l| serde_json::from_str::<Result<PageLayout, String>>(l).unwrap_or_else(|_| Err("its text is too much to read".into())));
    let asked = page > 0 && page_count.is_some_and(|n| page <= n);
    // Nothing came: the helper was stopped or crashed half way.
    PageRead { page_count, layout: layout.or_else(|| asked.then(|| Err("reading it failed or took too long".into()))) }
}

/// Where the letters of a page are. Only runs in the helper.
mod layout {
    use std::collections::HashMap;
    use std::io::Write;
    use std::path::Path;

    use lopdf::content::{Content, Operation};
    use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
    use pdf_extract::{MediaBox, OutputDev, OutputError, Transform};

    use super::{Glyph, PageLayout, START};

    const MAX_OPERATIONS: usize = 2_000_000;
    const MAX_GLYPHS: usize = 200_000;
    const MAX_FORM_DEPTH: usize = 8;

    pub fn print(path: &Path, page: u32) {
        let Ok(mut doc) = Document::load(path) else { return };
        let mut out = std::io::stdout().lock();
        let count = doc.get_pages().len();
        if writeln!(out, "{}{count}", String::from_utf8_lossy(START)).and_then(|_| out.flush()).is_err() {
            return;
        }
        let Some(&id) = doc.get_pages().get(&page) else { return };
        let got = if doc.is_encrypted() && doc.decrypt("").is_err() {
            Err("it is protected by a password".to_string())
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| place(&mut doc, id, page))).unwrap_or_else(|_| Err("it has fonts or drawing commands that can't be read".into()))
        };
        if let Ok(line) = serde_json::to_string(&got) {
            let _ = writeln!(out, "{line}").and_then(|_| out.flush());
        }
    }

    fn deref<'a>(doc: &'a Document, o: &'a Object) -> &'a Object {
        doc.dereference(o).map_or(o, |(_, o)| o)
    }

    fn entry<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
        d.get(key).ok().map(|o| deref(doc, o))
    }

    /// `entry` of a page, which can stand further up the page tree.
    fn inherited<'a>(doc: &'a Document, mut d: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
        for _ in 0..64 {
            if let Some(o) = entry(doc, d, key) {
                return Some(o);
            }
            d = entry(doc, d, b"Parent")?.as_dict().ok()?;
        }
        None
    }

    fn number(o: &Object) -> Option<f64> {
        match o {
            Object::Integer(i) => Some(*i as f64),
            Object::Real(r) => Some(*r as f64),
            _ => None,
        }
        .filter(|n| n.is_finite())
    }

    fn numbers<const N: usize>(doc: &Document, o: Option<&Object>) -> Option<[f64; N]> {
        let a = o?.as_array().ok()?;
        let v: Vec<f64> = a.iter().filter_map(|x| number(deref(doc, x))).collect();
        (a.len() == N).then(|| v.try_into().ok()).flatten()
    }

    /// The part of the page that is shown: `[left, bottom, right, top]`, as pdf.js takes it.
    fn shown_box(doc: &Document, page: &Dictionary) -> [f64; 4] {
        let of = |key: &[u8]| {
            let [a, b, c, d] = numbers(doc, inherited(doc, page, key))?;
            Some([a.min(c), b.min(d), a.max(c), b.max(d)]).filter(|r| r[2] > r[0] && r[3] > r[1])
        };
        let media = of(b"MediaBox").unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let Some(crop) = of(b"CropBox") else { return media };
        let both = [crop[0].max(media[0]), crop[1].max(media[1]), crop[2].min(media[2]), crop[3].min(media[3])];
        if both[2] > both[0] && both[3] > both[1] { both } else { media }
    }

    /// The text commands of a page, with what its forms (XObjects) draw written into them.
    /// pdf-extract reads forms without their position, and other commands can make it panic.
    struct Flat<'a> {
        doc: &'a Document,
        out: Vec<Operation>,
        fonts: Dictionary,
        /// New name and font by the font as the page names it.
        names: HashMap<Vec<u8>, (Vec<u8>, bool)>,
        /// For every string that is drawn: whether its font is unsure.
        unsure: Vec<bool>,
        seen: usize,
    }

    impl<'a> Flat<'a> {
        fn font(&mut self, resources: &'a Dictionary, name: &[u8]) -> Option<(Vec<u8>, bool)> {
            let fonts = entry(self.doc, resources, b"Font")?.as_dict().ok()?;
            let object = fonts.get(name).ok()?;
            let font = deref(self.doc, object).as_dict().ok()?;
            let key = match object {
                Object::Reference(id) => format!("{} {}", id.0, id.1).into_bytes(),
                _ => format!("{font:?}").into_bytes(),
            };
            if let Some(found) = self.names.get(&key) {
                return Some(found.clone());
            }
            let kind = entry(self.doc, font, b"Subtype").and_then(|o| o.as_name().ok());
            let unsure = match kind {
                // Widths of these are in the font's own units, which are usually but not always 1/1000.
                Some(b"Type3") => numbers::<6>(self.doc, entry(self.doc, font, b"FontMatrix")).is_none_or(|m| (m[0] - 0.001).abs() > 1e-5),
                // Vertical writing.
                Some(b"Type0") => entry(self.doc, font, b"Encoding").and_then(|o| o.as_name().ok()).is_some_and(|n| n.ends_with(b"-V")),
                _ => false,
            };
            let new = format!("F{}", self.names.len()).into_bytes();
            self.fonts.set(new.clone(), object.clone());
            self.names.insert(key, (new.clone(), unsure));
            Some((new, unsure))
        }

        fn walk(&mut self, content: &[u8], resources: &'a Dictionary, mut font: Option<bool>, depth: usize) -> Result<(), String> {
            let content = Content::decode(content).map_err(|_| "its drawing commands are damaged")?;
            let mut saved = Vec::new();
            for op in content.operations {
                self.seen += 1;
                if self.seen > MAX_OPERATIONS {
                    return Err("the page has too many drawing commands".into());
                }
                let Operation { operator, operands } = op;
                let all_numbers = |n: usize| operands.len() == n && operands.iter().all(|o| number(o).is_some());
                match operator.as_str() {
                    "q" => {
                        saved.push(font);
                        self.out.push(Operation::new("q", vec![]));
                    }
                    "Q" => {
                        if let Some(f) = saved.pop() {
                            font = f;
                            self.out.push(Operation::new("Q", vec![]));
                        }
                    }
                    "BT" | "ET" | "T*" => self.out.push(Operation::new(&operator, vec![])),
                    "cm" | "Tm" if all_numbers(6) => self.out.push(Operation { operator, operands }),
                    "Td" | "TD" if all_numbers(2) => self.out.push(Operation { operator, operands }),
                    "Tc" | "Tw" | "Tz" | "TL" | "Ts" if all_numbers(1) => self.out.push(Operation { operator, operands }),
                    "Tf" => {
                        let found = match &operands[..] {
                            [Object::Name(name), size] if number(size).is_some() => self.font(resources, name).map(|f| (f, size.clone())),
                            _ => None,
                        };
                        font = found.as_ref().map(|((_, unsure), _)| *unsure);
                        if let Some(((name, _), size)) = found {
                            self.out.push(Operation::new("Tf", vec![Object::Name(name), size]));
                        }
                    }
                    "Tj" | "TJ" | "'" | "\"" => {
                        let Some(unsure) = font else { continue };
                        if operator == "\"" {
                            if let [word, letter, _] = &operands[..] {
                                if number(word).is_some() && number(letter).is_some() {
                                    self.out.push(Operation::new("Tw", vec![word.clone()]));
                                    self.out.push(Operation::new("Tc", vec![letter.clone()]));
                                }
                            }
                        }
                        if matches!(operator.as_str(), "'" | "\"") {
                            self.out.push(Operation::new("T*", vec![]));
                        }
                        if operator == "TJ" {
                            let Some(Object::Array(parts)) = operands.into_iter().next() else { continue };
                            let parts: Vec<Object> = parts.into_iter().filter(|o| matches!(o, Object::String(..)) || number(o).is_some()).collect();
                            self.unsure.extend(parts.iter().filter(|o| matches!(o, Object::String(..))).map(|_| unsure));
                            self.out.push(Operation::new("TJ", vec![Object::Array(parts)]));
                        } else if let Some(text @ Object::String(..)) = operands.into_iter().last() {
                            self.unsure.push(unsure);
                            self.out.push(Operation::new("Tj", vec![text]));
                        }
                    }
                    "Do" => {
                        let Some(Object::Name(name)) = operands.first() else { continue };
                        let form: Option<&Stream> = entry(self.doc, resources, b"XObject")
                            .and_then(|o| o.as_dict().ok())
                            .and_then(|d| entry(self.doc, d, name))
                            .and_then(|o| o.as_stream().ok())
                            .filter(|s| entry(self.doc, &s.dict, b"Subtype").and_then(|o| o.as_name().ok()) == Some(b"Form"));
                        let Some(form) = form else { continue };
                        if depth >= MAX_FORM_DEPTH {
                            return Err("its drawings are nested too deeply".into());
                        }
                        let inner = entry(self.doc, &form.dict, b"Resources").and_then(|o| o.as_dict().ok()).unwrap_or(resources);
                        let matrix = numbers::<6>(self.doc, entry(self.doc, &form.dict, b"Matrix")).unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                        self.out.push(Operation::new("q", vec![]));
                        self.out.push(Operation::new("cm", matrix.iter().map(|n| Object::Real(*n as f32)).collect()));
                        let data = form.decompressed_content().unwrap_or_else(|_| form.content.clone());
                        self.walk(&data, inner, font, depth + 1)?;
                        self.out.push(Operation::new("Q", vec![]));
                    }
                    _ => {}
                }
            }
            // What was left open must not reach what follows.
            saved.iter().for_each(|_| self.out.push(Operation::new("Q", vec![])));
            Ok(())
        }
    }

    /// pdf-extract gets the ranges (`first last width`) in the widths of composite fonts wrong,
    /// which leaves those letters with the default width. The font with its widths written out,
    /// if `font` is such a one.
    fn repair_widths(doc: &Document, font: &Object) -> Option<(Dictionary, Dictionary)> {
        const MOST: usize = 200_000;
        let font = deref(doc, font).as_dict().ok()?;
        if entry(doc, font, b"Subtype")?.as_name().ok()? != b"Type0" {
            return None;
        }
        let descendant = entry(doc, font, b"DescendantFonts")?.as_array().ok()?.first()?;
        let mut descendant = deref(doc, descendant).as_dict().ok()?.clone();
        let mut out = Vec::new();
        if let Some(Ok(w)) = entry(doc, &descendant, b"W").map(Object::as_array) {
            let w: Vec<&Object> = w.iter().map(|o| deref(doc, o)).collect();
            let code = |o: &Object| number(o).filter(|n| (0.0..=f64::from(u32::from(u16::MAX))).contains(n)).map(|n| n as i64);
            let mut i = 0;
            let mut written = 0;
            while i + 1 < w.len() && written < MOST {
                let Some(first) = code(w[i]) else { break };
                let widths: Vec<Object> = match w[i + 1] {
                    Object::Array(a) => {
                        i += 2;
                        a.iter().map(|o| Object::Real(number(deref(doc, o)).unwrap_or(0.0) as f32)).collect()
                    }
                    last => {
                        let (Some(last), Some(width)) = (code(last), w.get(i + 2).and_then(|o| number(o))) else { break };
                        i += 3;
                        vec![Object::Real(width as f32); (last - first + 1).clamp(0, (MOST - written) as i64) as usize]
                    }
                };
                written += widths.len();
                out.push(Object::Integer(first));
                out.push(Object::Array(widths));
            }
        }
        let default = entry(doc, &descendant, b"DW").and_then(number).unwrap_or(1000.0);
        descendant.set("DW", Object::Integer(default.round() as i64));
        descendant.set("W", Object::Array(out));
        Some((font.clone(), descendant))
    }

    struct Collect {
        bounds: [f64; 4],
        rotate: i64,
        unsure: Vec<bool>,
        strings: usize,
        glyphs: Vec<Glyph>,
        width: f64,
        height: f64,
        full: bool,
    }

    impl Collect {
        /// A direction in PDF space as a direction on the shown page.
        fn turn(&self, x: f64, y: f64) -> [f64; 2] {
            match self.rotate {
                90 => [y, x],
                180 => [-x, y],
                270 => [-y, -x],
                _ => [x, -y],
            }
        }

        fn place(&self, x: f64, y: f64) -> [f64; 2] {
            let [left, bottom, right, top] = self.bounds;
            match self.rotate {
                90 => [y - bottom, x - left],
                180 => [right - x, y - bottom],
                270 => [top - y, right - x],
                _ => [x - left, top - y],
            }
        }
    }

    impl OutputDev for Collect {
        fn begin_page(&mut self, _: u32, _: &MediaBox, _: Option<(f64, f64, f64, f64)>) -> Result<(), OutputError> {
            Ok(())
        }
        fn end_page(&mut self) -> Result<(), OutputError> {
            Ok(())
        }
        fn output_character(&mut self, m: &Transform, width: f64, _: f64, size: f64, text: &str) -> Result<(), OutputError> {
            let at = self.place(m.m31, m.m32);
            let along = self.turn(m.m11 * width * size, m.m12 * width * size);
            let up = self.turn(m.m21 * size, m.m22 * size);
            let middle = [at[0] + (along[0] + up[0] * 0.3) / 2.0, at[1] + (along[1] + up[1] * 0.3) / 2.0];
            // What lies outside the shown page can't be seen or highlighted.
            let inside = middle[0] >= 0.0 && middle[0] <= self.width && middle[1] >= 0.0 && middle[1] <= self.height;
            if inside && [at, along, up].concat().iter().all(|n| n.is_finite()) {
                if self.glyphs.len() == MAX_GLYPHS {
                    self.full = true;
                } else {
                    let unsure = self.strings.checked_sub(1).and_then(|i| self.unsure.get(i)).copied().unwrap_or(true);
                    self.glyphs.push(Glyph { text: text.chars().take(16).collect(), at, along, up, unsure });
                }
            }
            Ok(())
        }
        fn begin_word(&mut self) -> Result<(), OutputError> {
            self.strings += 1; // called once for every string that is drawn
            Ok(())
        }
        fn end_word(&mut self) -> Result<(), OutputError> {
            Ok(())
        }
        fn end_line(&mut self) -> Result<(), OutputError> {
            Ok(())
        }
    }

    fn place(doc: &mut Document, id: ObjectId, number_of_page: u32) -> Result<PageLayout, String> {
        let (bounds, rotate, operations, fonts, unsure) = {
            let page = doc.get_dictionary(id).map_err(|_| "the page is damaged")?;
            let bounds = shown_box(doc, page);
            let rotate = inherited(doc, page, b"Rotate").and_then(number).unwrap_or(0.0) as i64;
            let rotate = if rotate % 90 == 0 { rotate.rem_euclid(360) } else { 0 };
            let empty = Dictionary::new();
            let resources = inherited(doc, page, b"Resources").and_then(|o| o.as_dict().ok()).unwrap_or(&empty);
            let content = doc.get_page_content(id).map_err(|_| "the page is damaged")?;
            let mut flat = Flat { doc, out: Vec::new(), fonts: Dictionary::new(), names: HashMap::new(), unsure: Vec::new(), seen: 0 };
            flat.walk(&content, resources, None, 0)?;
            (bounds, rotate, flat.out, flat.fonts, flat.unsure)
        };
        // The page is replaced, in memory only, by one that pdf-extract can read.
        let mut fonts = fonts;
        let repaired: Vec<_> = fonts.iter().filter_map(|(name, font)| Some((name.clone(), repair_widths(doc, font)?))).collect();
        for (name, (mut font, descendant)) in repaired {
            let descendant = doc.add_object(descendant);
            font.set("DescendantFonts", vec![Object::Reference(descendant)]);
            let font = doc.add_object(font);
            fonts.set(name, Object::Reference(font));
        }
        let content = Content { operations }.encode().map_err(|_| "its drawing commands are damaged")?;
        let content = doc.add_object(Stream::new(Dictionary::new(), content));
        let mut resources = Dictionary::new();
        resources.set("Font", Object::Dictionary(fonts));
        let page = doc.get_object_mut(id).and_then(Object::as_dict_mut).map_err(|_| "the page is damaged")?;
        page.set("Contents", Object::Reference(content));
        page.set("Resources", Object::Dictionary(resources));
        page.set("MediaBox", bounds.iter().map(|n| Object::Real(*n as f32)).collect::<Vec<_>>());
        page.remove(b"ArtBox");

        let (w, h) = (bounds[2] - bounds[0], bounds[3] - bounds[1]);
        let (width, height) = if rotate % 180 == 0 { (w, h) } else { (h, w) };
        let mut got = Collect { bounds, rotate, unsure, strings: 0, glyphs: Vec::new(), width, height, full: false };
        pdf_extract::output_doc_page(doc, &mut got, number_of_page).map_err(|_| "its text can't be read")?;
        if got.full {
            return Err("the page has too many letters".into());
        }
        Ok(PageLayout { width, height, glyphs: got.glyphs })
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
