//! Word (.docx) → HTML in pure Rust (zip + quick-xml), replacing docx-preview/JSZip in the UI.
//!
//! Covers what notes usually contain: paragraphs with style-inherited formatting, headings
//! (also feeding the outline), numbered and bulleted lists, tables (column and row spans,
//! shading), hyperlinks and bookmarks, images, text boxes, headers/footers, footnotes and
//! endnotes, explicit page and section breaks. There is no line-level pagination: a "page"
//! ends only where the document forces one.
//!
//! All document text is HTML-escaped and only whitelisted CSS values are emitted, so the
//! result can be put straight into the app DOM. Images are not inlined: they are referenced as
//! `<notefile base>__docx/<token>/<zip entry>` and served by `protocol.rs` from the .docx,
//! limited to the entries returned in [`Rendered::media`].

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use quick_xml::events::Event;
use quick_xml::Reader;
use zip::ZipArchive;

use crate::markdown::{word_stats, HeadingItem};
pub use notedeck_types::DocxPreview;

/// Largest XML part read (decompressed), against zip bombs.
pub(crate) const MAX_PART_BYTES: u64 = 256 * 1024 * 1024;
/// Largest image served from a document.
pub const MAX_MEDIA_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
/// Deepest XML read. The tree is walked and freed recursively, so its depth is stack space, and a
/// stack overflow ends the app. Real documents stay far below it.
const MAX_XML_DEPTH: usize = 512;
/// Most elements and texts in one XML part: a tree takes many times the memory of its XML.
const MAX_XML_NODES: usize = 4_000_000;


pub struct Rendered {
    pub preview: DocxPreview,
    /// Zip entries the HTML references as images (the only ones the protocol will serve).
    pub media: HashSet<String>,
}

// ------------------------------------------------------------------ minimal XML tree

#[derive(Debug, Default)]
pub(crate) struct El {
    /// Local name (namespace prefix dropped).
    pub(crate) name: String,
    /// Attributes by local name.
    attrs: Vec<(String, String)>,
    kids: Vec<Node>,
}

#[derive(Debug)]
enum Node {
    El(El),
    Text(String),
}

fn local(q: &str) -> &str {
    q.rsplit_once(':').map_or(q, |(_, l)| l)
}

impl El {
    pub(crate) fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    /// Every attribute with this local name (`id` and `r:id` both have the local name `id`).
    pub(crate) fn attr_all<'a>(&'a self, k: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.attrs.iter().filter(move |(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    pub(crate) fn els(&self) -> impl Iterator<Item = &El> {
        self.kids.iter().filter_map(|n| match n {
            Node::El(e) => Some(e),
            Node::Text(_) => None,
        })
    }
    pub(crate) fn child(&self, name: &str) -> Option<&El> {
        self.els().find(|e| e.name == name)
    }
    pub(crate) fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a El> + 'a {
        self.els().filter(move |e| e.name == name)
    }
    /// `<name w:val="…"/>` child's value.
    pub(crate) fn val(&self, name: &str) -> Option<&str> {
        self.child(name).and_then(|e| e.attr("val"))
    }
    /// On/off property: present and not switched off.
    fn on(&self, name: &str) -> Option<bool> {
        self.child(name)
            .map(|e| !matches!(e.attr("val"), Some("0" | "false" | "off" | "none")))
    }
    /// First descendant with this name (depth-first).
    pub(crate) fn find(&self, name: &str) -> Option<&El> {
        for e in self.els() {
            if e.name == name {
                return Some(e);
            }
            if let Some(f) = e.find(name) {
                return Some(f);
            }
        }
        None
    }
    /// Concatenated text nodes (for `w:t` and friends).
    pub(crate) fn text(&self) -> String {
        let mut s = String::new();
        for k in &self.kids {
            if let Node::Text(t) = k {
                s.push_str(t);
            }
        }
        s
    }
}

pub(crate) fn parse_xml(xml: &str) -> Result<El, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<El> = vec![El { name: "#document".into(), ..Default::default() }];
    let attrs_of = |e: &quick_xml::events::BytesStart| -> Vec<(String, String)> {
        e.attributes()
            .flatten()
            .map(|a| {
                let key = local(a.key.as_ref()).to_string();
                let v = a
                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map(|v| v.into_owned())
                    .unwrap_or_else(|_| a.value.clone().into_owned());
                (key, v)
            })
            .collect()
    };
    let mut nodes = 0;
    loop {
        nodes += 1;
        if nodes > MAX_XML_NODES || stack.len() > MAX_XML_DEPTH {
            return Err("The document is too complex to show".into());
        }
        let ev = reader.read_event().map_err(|e| format!("Bad XML: {e}"))?;
        match ev {
            Event::Start(e) => {
                let name = local(e.name().as_ref()).to_string();
                stack.push(El { name, attrs: attrs_of(&e), kids: vec![] });
            }
            Event::Empty(e) => {
                let name = local(e.name().as_ref()).to_string();
                let el = El { name, attrs: attrs_of(&e), kids: vec![] };
                stack.last_mut().expect("root").kids.push(Node::El(el));
            }
            Event::End(_) => {
                if stack.len() > 1 {
                    let el = stack.pop().expect("open element");
                    stack.last_mut().expect("root").kids.push(Node::El(el));
                }
            }
            Event::Text(t) => {
                let s = t.xml10_content();
                if !s.is_empty() {
                    stack.last_mut().expect("root").kids.push(Node::Text(s.into_owned()));
                }
            }
            Event::CData(t) => {
                let s = t.into_inner().into_owned();
                stack.last_mut().expect("root").kids.push(Node::Text(s));
            }
            Event::GeneralRef(r) => {
                let ch = match r.resolve_char_ref() {
                    Ok(Some(c)) => Some(c.to_string()),
                    _ => match &*r {
                        "amp" => Some("&".into()),
                        "lt" => Some("<".into()),
                        "gt" => Some(">".into()),
                        "quot" => Some("\"".into()),
                        "apos" => Some("'".into()),
                        _ => None,
                    },
                };
                if let Some(c) = ch {
                    stack.last_mut().expect("root").kids.push(Node::Text(c));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    // Close anything left open by a truncated part.
    while stack.len() > 1 {
        let el = stack.pop().expect("open element");
        stack.last_mut().expect("root").kids.push(Node::El(el));
    }
    Ok(stack.pop().expect("root"))
}

// ------------------------------------------------------------------ package

pub(crate) struct Pkg {
    pub(crate) zip: ZipArchive<File>,
}

#[derive(Clone, Debug)]
pub(crate) struct Rel {
    pub(crate) target: String,
    pub(crate) external: bool,
}

pub(crate) type Rels = HashMap<String, Rel>;

impl Pkg {
    fn open(path: &Path) -> Result<Self, String> {
        let f = File::open(path).map_err(|e| format!("Cannot open document: {e}"))?;
        let zip = ZipArchive::new(f).map_err(|e| format!("Not a valid .docx file: {e}"))?;
        Ok(Pkg { zip })
    }

    pub(crate) fn part(&mut self, name: &str) -> Option<El> {
        let entry = self.zip.by_name(name).ok()?;
        let mut s = String::new();
        entry.take(MAX_PART_BYTES).read_to_string(&mut s).ok()?;
        parse_xml(&s).ok()
    }

    pub(crate) fn rels(&mut self, part: &str) -> Rels {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let rels_name = if dir.is_empty() { format!("_rels/{file}.rels") } else { format!("{dir}/_rels/{file}.rels") };
        let mut out = HashMap::new();
        let Some(root) = self.part(&rels_name) else { return out };
        let Some(rels) = root.child("Relationships") else { return out };
        for r in rels.children("Relationship") {
            let (Some(id), Some(target)) = (r.attr("Id"), r.attr("Target")) else { continue };
            let external = r.attr("TargetMode") == Some("External");
            let target = if external { target.to_string() } else { resolve_target(dir, target) };
            out.insert(id.to_string(), Rel { target, external });
        }
        out
    }
}

/// Resolve a relationship target against the folder of the part that refers to it.
pub(crate) fn resolve_target(dir: &str, target: &str) -> String {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        vec![]
    } else {
        dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Read one image entry of a .docx for the protocol handler.
pub fn read_media(path: &Path, entry: &str) -> Option<Vec<u8>> {
    let f = File::open(path).ok()?;
    let mut zip = ZipArchive::new(f).ok()?;
    let e = zip.by_name(entry).ok()?;
    if e.size() > MAX_MEDIA_BYTES {
        return None;
    }
    let mut buf = Vec::with_capacity(e.size() as usize);
    e.take(MAX_MEDIA_BYTES).read_to_end(&mut buf).ok()?;
    Some(buf)
}

// ------------------------------------------------------------------ styles

#[derive(Clone, Default, Debug)]
struct RunProps {
    b: Option<bool>,
    i: Option<bool>,
    u: Option<bool>,
    strike: Option<bool>,
    caps: Option<bool>,
    small_caps: Option<bool>,
    hidden: Option<bool>,
    color: Option<String>,
    /// Points.
    sz: Option<f32>,
    highlight: Option<String>,
    shd: Option<String>,
    valign: Option<String>,
    font: Option<String>,
}

impl RunProps {
    fn from_el(rpr: Option<&El>) -> Self {
        let Some(r) = rpr else { return Self::default() };
        RunProps {
            b: r.on("b"),
            i: r.on("i"),
            u: r.child("u").map(|u| !matches!(u.attr("val"), Some("none" | "0"))),
            strike: r.on("strike").or(r.on("dstrike")),
            caps: r.on("caps"),
            small_caps: r.on("smallCaps"),
            hidden: r.on("vanish"),
            color: r.val("color").and_then(hex_color),
            sz: r.val("sz").and_then(|v| v.parse::<f32>().ok()).map(|hp| hp / 2.0),
            highlight: r.val("highlight").and_then(highlight_color).map(str::to_string),
            shd: r.child("shd").and_then(|s| s.attr("fill")).and_then(hex_color),
            valign: r.val("vertAlign").filter(|v| matches!(*v, "superscript" | "subscript")).map(str::to_string),
            font: r.child("rFonts").and_then(|f| f.attr("ascii").or(f.attr("hAnsi"))).and_then(safe_font),
        }
    }

    fn merge(&mut self, o: &RunProps) {
        macro_rules! take {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* };
        }
        take!(b, i, u, strike, caps, small_caps, hidden, color, sz, highlight, shd, valign, font);
    }
}

#[derive(Clone, Default, Debug)]
struct ParaProps {
    jc: Option<String>,
    /// Twips.
    ind_left: Option<i64>,
    /// Twips; negative for a hanging indent.
    ind_first: Option<i64>,
    before: Option<i64>,
    after: Option<i64>,
    /// Line height as a multiple (from `w:spacing w:line` with lineRule auto).
    line: Option<f32>,
    outline: Option<u8>,
    num: Option<(String, usize)>,
    page_break_before: Option<bool>,
    shd: Option<String>,
}

impl ParaProps {
    fn from_el(ppr: Option<&El>) -> Self {
        let Some(p) = ppr else { return Self::default() };
        let ind = p.child("ind");
        let twips = |e: Option<&El>, k: &[&str]| -> Option<i64> {
            let e = e?;
            k.iter().find_map(|k| e.attr(k)).and_then(|v| v.parse::<f64>().ok()).map(|v| v as i64)
        };
        let spacing = p.child("spacing");
        let line = spacing.and_then(|s| {
            let rule = s.attr("lineRule").unwrap_or("auto");
            let v = s.attr("line")?.parse::<f32>().ok()?;
            (rule == "auto" && v > 0.0).then_some(v / 240.0)
        });
        let num = p.child("numPr").and_then(|n| {
            let id = n.val("numId")?.to_string();
            let lvl = n.val("ilvl").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
            Some((id, lvl.min(8)))
        });
        ParaProps {
            jc: p.val("jc").map(str::to_string),
            ind_left: twips(ind, &["left", "start"]),
            ind_first: twips(ind, &["firstLine"]).or_else(|| twips(ind, &["hanging"]).map(|h| -h)),
            before: twips(spacing, &["before"]),
            after: twips(spacing, &["after"]),
            line,
            outline: p.val("outlineLvl").and_then(|v| v.parse::<u8>().ok()),
            num,
            page_break_before: p.on("pageBreakBefore"),
            shd: p.child("shd").and_then(|s| s.attr("fill")).and_then(hex_color),
        }
    }

    fn merge(&mut self, o: &ParaProps) {
        macro_rules! take {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* };
        }
        take!(jc, ind_left, ind_first, before, after, line, outline, num, page_break_before, shd);
    }
}

#[derive(Default, Debug)]
struct Style {
    name: String,
    based_on: Option<String>,
    ppr: ParaProps,
    rpr: RunProps,
}

#[derive(Default, Debug)]
struct Styles {
    map: HashMap<String, Style>,
    default_para: Option<String>,
    doc_rpr: RunProps,
    doc_ppr: ParaProps,
}

impl Styles {
    fn parse(root: Option<El>) -> Self {
        let mut st = Styles::default();
        let Some(root) = root else { return st };
        let Some(styles) = root.child("styles") else { return st };
        if let Some(dd) = styles.child("docDefaults") {
            st.doc_rpr = RunProps::from_el(dd.child("rPrDefault").and_then(|r| r.child("rPr")));
            st.doc_ppr = ParaProps::from_el(dd.child("pPrDefault").and_then(|p| p.child("pPr")));
        }
        for s in styles.children("style") {
            let Some(id) = s.attr("styleId") else { continue };
            if s.attr("type") == Some("paragraph") && matches!(s.attr("default"), Some("1" | "true")) {
                st.default_para = Some(id.to_string());
            }
            st.map.insert(
                id.to_string(),
                Style {
                    name: s.val("name").unwrap_or(id).to_string(),
                    based_on: s.val("basedOn").map(str::to_string),
                    ppr: ParaProps::from_el(s.child("pPr")),
                    rpr: RunProps::from_el(s.child("rPr")),
                },
            );
        }
        st
    }

    /// Style chain from the root ancestor down to `id`.
    fn chain(&self, id: &str) -> Vec<&Style> {
        let mut out: Vec<&Style> = Vec::new();
        let mut cur = Some(id);
        while let Some(c) = cur {
            let Some(s) = self.map.get(c) else { break };
            if out.len() > 20 || out.iter().any(|o| std::ptr::eq(*o as *const Style, s as *const Style)) {
                break;
            }
            out.push(s);
            cur = s.based_on.as_deref();
        }
        out.reverse();
        out
    }

    fn para(&self, id: Option<&str>) -> (ParaProps, RunProps, Option<u8>) {
        let mut pp = self.doc_ppr.clone();
        let mut rp = self.doc_rpr.clone();
        let mut level = None;
        if let Some(id) = id {
            for s in self.chain(id) {
                pp.merge(&s.ppr);
                rp.merge(&s.rpr);
                let n = s.name.to_ascii_lowercase();
                if n == "title" {
                    level = Some(1);
                } else if let Some(d) = n.strip_prefix("heading ").and_then(|d| d.trim().parse::<u8>().ok()) {
                    level = Some(d);
                }
            }
        }
        (pp, rp, level)
    }

    fn run(&self, id: &str) -> RunProps {
        let mut rp = RunProps::default();
        for s in self.chain(id) {
            rp.merge(&s.rpr);
        }
        rp
    }
}

// ------------------------------------------------------------------ numbering

#[derive(Clone, Debug, Default)]
struct Level {
    fmt: String,
    text: String,
    start: u32,
    ind_left: Option<i64>,
}

#[derive(Default, Debug)]
struct Numbering {
    /// numId -> (abstractNumId, start overrides by level)
    nums: HashMap<String, (String, HashMap<usize, u32>)>,
    abstracts: HashMap<String, Vec<Level>>,
    counters: HashMap<String, [u32; 9]>,
}

impl Numbering {
    fn parse(root: Option<El>) -> Self {
        let mut n = Numbering::default();
        let Some(root) = root else { return n };
        let Some(numbering) = root.child("numbering") else { return n };
        for a in numbering.children("abstractNum") {
            let Some(id) = a.attr("abstractNumId") else { continue };
            let mut levels = vec![Level::default(); 9];
            for l in a.children("lvl") {
                let Some(i) = l.attr("ilvl").and_then(|v| v.parse::<usize>().ok()).filter(|i| *i < 9) else { continue };
                levels[i] = Level {
                    fmt: l.val("numFmt").unwrap_or("decimal").to_string(),
                    text: l.val("lvlText").unwrap_or("").to_string(),
                    start: l.val("start").and_then(|v| v.parse().ok()).unwrap_or(1),
                    ind_left: l
                        .child("pPr")
                        .and_then(|p| p.child("ind"))
                        .and_then(|i| i.attr("left").or(i.attr("start")))
                        .and_then(|v| v.parse::<f64>().ok())
                        .map(|v| v as i64),
                };
            }
            n.abstracts.insert(id.to_string(), levels);
        }
        for num in numbering.children("num") {
            let (Some(id), Some(abs)) = (num.attr("numId"), num.val("abstractNumId")) else { continue };
            let mut overrides = HashMap::new();
            for o in num.children("lvlOverride") {
                if let (Some(l), Some(s)) = (
                    o.attr("ilvl").and_then(|v| v.parse::<usize>().ok()),
                    o.child("startOverride").and_then(|s| s.attr("val")).and_then(|v| v.parse::<u32>().ok()),
                ) {
                    overrides.insert(l, s);
                }
            }
            n.nums.insert(id.to_string(), (abs.to_string(), overrides));
        }
        n
    }

    /// Advance the counter for this list level and return (marker text, level indent in twips).
    fn next(&mut self, num_id: &str, ilvl: usize) -> Option<(String, Option<i64>)> {
        let (abs, overrides) = self.nums.get(num_id)?;
        let levels = self.abstracts.get(abs)?;
        let starts: Vec<u32> = (0..9).map(|i| overrides.get(&i).copied().unwrap_or(levels[i].start)).collect();
        let c = self.counters.entry(num_id.to_string()).or_insert([0; 9]);
        c[ilvl] = if c[ilvl] == 0 { starts[ilvl] } else { c[ilvl].saturating_add(1) };
        for d in c.iter_mut().skip(ilvl + 1) {
            *d = 0;
        }
        let lvl = &levels[ilvl];
        let marker = match lvl.fmt.as_str() {
            "none" => String::new(),
            "bullet" => bullet_char(&lvl.text),
            _ => {
                let mut s = String::new();
                let mut chars = lvl.text.chars().peekable();
                while let Some(ch) = chars.next() {
                    if ch == '%' {
                        if let Some(d) = chars.peek().and_then(|d| d.to_digit(10)) {
                            chars.next();
                            let k = (d as usize).saturating_sub(1).min(8);
                            let v = if c[k] == 0 { starts[k] } else { c[k] };
                            s.push_str(&format_num(v, &levels[k].fmt));
                            continue;
                        }
                    }
                    s.push(ch);
                }
                s
            }
        };
        Some((marker, lvl.ind_left))
    }
}

fn bullet_char(text: &str) -> String {
    let mapped: String = text.chars().map(symbol_char).collect();
    if mapped.trim().is_empty() { "•".into() } else { mapped }
}

/// Symbol/Wingdings private-use code points commonly used for bullets.
fn symbol_char(c: char) -> char {
    match c as u32 {
        0xF0B7 | 0xF09F | 0xF06C => '•',
        0xF0A7 | 0xF06E => '▪',
        0xF0D8 => '➢',
        0xF0FC => '✓',
        0xF076 => '❖',
        0xF0A8 => '□',
        0xF000..=0xF0FF => '•',
        _ if c == 'o' => '◦',
        _ => c,
    }
}

pub(crate) fn format_num(n: u32, fmt: &str) -> String {
    match fmt {
        "lowerLetter" => letters(n).to_lowercase(),
        "upperLetter" => letters(n),
        "lowerRoman" => roman(n).to_lowercase(),
        "upperRoman" => roman(n),
        "decimalZero" => format!("{n:02}"),
        _ => n.to_string(),
    }
}

fn letters(n: u32) -> String {
    if n == 0 {
        return String::new();
    }
    if n > 780 {
        return n.to_string(); // Word goes no further than 30 letters
    }
    // Word repeats the letter: a … z, aa … zz.
    let ch = (b'A' + ((n - 1) % 26) as u8) as char;
    std::iter::repeat(ch).take(((n - 1) / 26 + 1) as usize).collect()
}

fn roman(mut n: u32) -> String {
    if n == 0 || n >= 4000 {
        return n.to_string();
    }
    let table = [
        (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"),
        (50, "L"), (40, "XL"), (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I"),
    ];
    let mut s = String::new();
    for (v, r) in table {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

// ------------------------------------------------------------------ value sanitizing

pub(crate) fn hex_color(v: &str) -> Option<String> {
    (v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit())).then(|| format!("#{}", v.to_ascii_lowercase()))
}

fn highlight_color(v: &str) -> Option<&'static str> {
    Some(match v {
        "yellow" => "#ffff00",
        "green" => "#00ff00",
        "cyan" => "#00ffff",
        "magenta" => "#ff00ff",
        "blue" => "#0000ff",
        "red" => "#ff0000",
        "darkBlue" => "#000080",
        "darkCyan" => "#008080",
        "darkGreen" => "#008000",
        "darkMagenta" => "#800080",
        "darkRed" => "#800000",
        "darkYellow" => "#808000",
        "darkGray" => "#808080",
        "lightGray" => "#c0c0c0",
        "black" => "#000000",
        "white" => "#ffffff",
        _ => return None,
    })
}

/// Font names go into a quoted CSS string: allow only harmless characters.
pub(crate) fn safe_font(v: &str) -> Option<String> {
    let ok = !v.is_empty() && v.len() < 64 && v.chars().all(|c| c.is_alphanumeric() || " -_.".contains(c));
    ok.then(|| v.to_string())
}

fn anchor_id(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    format!("bm-{s}")
}

fn esc_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
}

pub(crate) fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    esc_into(&mut o, s);
    o
}

/// Twips (1/20 pt) to CSS px.
fn px(twips: i64) -> String {
    format!("{:.1}px", twips as f64 / 15.0)
}

pub(crate) const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "svg", "webp", "ico"];

// ------------------------------------------------------------------ renderer

struct Ctx<'a> {
    styles: &'a Styles,
    numbering: Numbering,
    rels: Rels,
    media_base: String,
    media: HashSet<String>,
    outline: Vec<HeadingItem>,
    text: String,
    /// Text of the paragraph being rendered (for outline entries).
    para_text: String,
    /// Set when a run asks for a page break; the body loop starts a new page.
    page_break: bool,
    /// Inside a text box: paragraphs become block spans (a <p> can't nest in a <p>).
    inline_blocks: usize,
    /// Footnote / endnote ids in reference order.
    notes: Vec<(&'static str, String)>,
    depth: usize,
}

impl<'a> Ctx<'a> {
    fn blocks(&mut self, parent: &El, out: &mut String) {
        if self.depth > MAX_DEPTH {
            return;
        }
        self.depth += 1;
        for el in parent.els() {
            match el.name.as_str() {
                "p" => self.paragraph(el, out),
                "tbl" => self.table(el, out),
                "sdt" => {
                    if let Some(c) = el.child("sdtContent") {
                        self.blocks(c, out);
                    }
                }
                "customXml" | "sdtContent" | "ins" => self.blocks(el, out),
                "bookmarkStart" => self.bookmark(el, out),
                _ => {}
            }
        }
        self.depth -= 1;
    }

    fn bookmark(&mut self, el: &El, out: &mut String) {
        if let Some(name) = el.attr("name").filter(|n| *n != "_GoBack") {
            let _ = write!(out, "<a id=\"{}\"></a>", anchor_id(name));
        }
    }

    fn paragraph(&mut self, p: &El, out: &mut String) {
        let ppr_el = p.child("pPr");
        let style_id = ppr_el.and_then(|x| x.val("pStyle")).map(str::to_string).or_else(|| self.styles.default_para.clone());
        let (mut pp, base, mut level) = self.styles.para(style_id.as_deref());
        pp.merge(&ParaProps::from_el(ppr_el));
        if let Some(o) = pp.outline.filter(|o| *o < 9) {
            level = Some(o + 1);
        }

        let saved_text = std::mem::take(&mut self.para_text);
        let mut inner = String::new();
        if let Some((num_id, ilvl)) = pp.num.clone().filter(|(id, _)| id != "0") {
            if let Some((marker, lvl_ind)) = self.numbering.next(&num_id, ilvl) {
                if pp.ind_left.is_none() {
                    pp.ind_left = lvl_ind;
                }
                if !marker.is_empty() {
                    inner.push_str("<span class=\"docx-marker\">");
                    esc_into(&mut inner, &marker);
                    inner.push_str("</span>");
                    self.para_text.push_str(&marker);
                    self.para_text.push(' ');
                }
            }
        }
        self.inline(p, &base, &mut inner);

        let mut style = String::new();
        if let Some(jc) = pp.jc.as_deref() {
            let a = match jc {
                "center" => "center",
                "right" | "end" => "right",
                "both" | "distribute" => "justify",
                _ => "",
            };
            if !a.is_empty() {
                let _ = write!(style, "text-align:{a};");
            }
        }
        if let Some(l) = pp.ind_left.filter(|l| *l != 0) {
            let _ = write!(style, "margin-left:{};", px(l));
        }
        if let Some(f) = pp.ind_first.filter(|f| *f != 0) {
            let _ = write!(style, "text-indent:{};", px(f));
        }
        if let Some(b) = pp.before.filter(|b| *b > 0) {
            let _ = write!(style, "margin-top:{};", px(b));
        }
        if let Some(a) = pp.after.filter(|a| *a > 0) {
            let _ = write!(style, "margin-bottom:{};", px(a));
        }
        if let Some(l) = pp.line.filter(|l| (0.5..=5.0).contains(l)) {
            let _ = write!(style, "line-height:{:.2};", l * 1.15);
        }
        if let Some(s) = &pp.shd {
            let _ = write!(style, "background:{s};");
        }
        if let Some(sz) = base.sz.filter(|s| Some(*s) != self.styles.doc_rpr.sz && *s > 0.0 && *s < 400.0) {
            let _ = write!(style, "font-size:{sz}pt;");
        }

        let heading = level.filter(|l| (1..=6).contains(l) && self.inline_blocks == 0 && !self.para_text.trim().is_empty());
        let (open, close) = if self.inline_blocks > 0 {
            ("span class=\"docx-p\"".to_string(), "span")
        } else if let Some(l) = heading {
            (format!("h{l}"), ["", "h1", "h2", "h3", "h4", "h5", "h6"][l as usize])
        } else {
            ("p".to_string(), "p")
        };
        out.push('<');
        out.push_str(&open);
        if let Some(l) = heading {
            if l <= 4 {
                let slug = format!("docx-h{}", self.outline.len());
                let _ = write!(out, " id=\"{slug}\"");
                self.outline.push(HeadingItem {
                    level: l,
                    text: self.para_text.split_whitespace().collect::<Vec<_>>().join(" "),
                    slug,
                    line: 0,
                    index: self.outline.len(),
                });
            }
        }
        if !style.is_empty() {
            let _ = write!(out, " style=\"{}\"", esc(&style));
        }
        out.push('>');
        if inner.is_empty() {
            out.push_str("<br>");
        } else {
            out.push_str(&inner);
        }
        let _ = write!(out, "</{close}>");

        self.text.push_str(&self.para_text);
        self.text.push('\n');
        self.para_text = saved_text;
    }

    fn inline(&mut self, parent: &El, base: &RunProps, out: &mut String) {
        if self.depth > MAX_DEPTH {
            return;
        }
        self.depth += 1;
        for el in parent.els() {
            match el.name.as_str() {
                "r" => self.run(el, base, out),
                "hyperlink" => {
                    let href = if let Some(rel) = el.attr("id").and_then(|id| self.rels.get(id)) {
                        let t = rel.target.trim();
                        let lower = t.to_ascii_lowercase();
                        (rel.external && (lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")))
                            .then(|| t.to_string())
                    } else {
                        el.attr("anchor").map(|a| format!("#{}", anchor_id(a)))
                    };
                    match href {
                        Some(h) => {
                            let _ = write!(out, "<a class=\"docx-link\" href=\"{}\">", esc(&h));
                            self.inline(el, base, out);
                            out.push_str("</a>");
                        }
                        None => self.inline(el, base, out),
                    }
                }
                "ins" | "smartTag" | "customXml" | "fldSimple" | "dir" | "bdo" | "moveTo" => self.inline(el, base, out),
                "sdt" => {
                    if let Some(c) = el.child("sdtContent") {
                        self.inline(c, base, out);
                    }
                }
                "bookmarkStart" => self.bookmark(el, out),
                "oMath" | "oMathPara" => {
                    let mut t = String::new();
                    collect_math(el, &mut t);
                    out.push_str("<span class=\"docx-math\">");
                    esc_into(out, &t);
                    out.push_str("</span>");
                    self.para_text.push_str(&t);
                }
                _ => {}
            }
        }
        self.depth -= 1;
    }

    fn run(&mut self, r: &El, base: &RunProps, out: &mut String) {
        let rpr_el = r.child("rPr");
        let mut rp = base.clone();
        if let Some(id) = rpr_el.and_then(|x| x.val("rStyle")) {
            rp.merge(&self.styles.run(id));
        }
        rp.merge(&RunProps::from_el(rpr_el));
        if rp.hidden == Some(true) {
            return;
        }

        let mut body = String::new();
        for el in r.els() {
            match el.name.as_str() {
                "t" => {
                    let t = el.text();
                    let t = if rp.caps == Some(true) { t.to_uppercase() } else { t };
                    esc_into(&mut body, &t);
                    self.para_text.push_str(&t);
                }
                "tab" | "ptab" => {
                    body.push_str("<span class=\"docx-tab\"></span>");
                    self.para_text.push(' ');
                }
                "br" | "cr" => match el.attr("type") {
                    Some("page") => self.page_break = true,
                    Some("column") => {}
                    _ => {
                        body.push_str("<br>");
                        self.para_text.push(' ');
                    }
                },
                "noBreakHyphen" => body.push('\u{2011}'),
                "softHyphen" => body.push_str("&shy;"),
                "sym" => {
                    if let Some(c) = el.attr("char").and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32) {
                        esc_into(&mut body, &symbol_char(c).to_string());
                    }
                }
                "drawing" | "pict" | "object" => self.drawing(el, &mut body),
                "footnoteReference" | "endnoteReference" => {
                    if let Some(id) = el.attr("id") {
                        let kind = if el.name == "footnoteReference" { "fn" } else { "en" };
                        self.notes.push((kind, id.to_string()));
                        let n = self.notes.len();
                        let _ = write!(body, "<sup class=\"docx-noteref\"><a href=\"#docx-note-{n}\">{n}</a></sup>");
                    }
                }
                _ => {}
            }
        }
        if body.is_empty() {
            return;
        }

        let mut style = String::new();
        if rp.b == Some(true) {
            style.push_str("font-weight:bold;");
        }
        if rp.i == Some(true) {
            style.push_str("font-style:italic;");
        }
        match (rp.u == Some(true), rp.strike == Some(true)) {
            (true, true) => style.push_str("text-decoration:underline line-through;"),
            (true, false) => style.push_str("text-decoration:underline;"),
            (false, true) => style.push_str("text-decoration:line-through;"),
            _ => {}
        }
        if rp.small_caps == Some(true) {
            style.push_str("font-variant:small-caps;");
        }
        if let Some(c) = &rp.color {
            let _ = write!(style, "color:{c};");
        }
        if let Some(bg) = rp.highlight.as_ref().or(rp.shd.as_ref()) {
            let _ = write!(style, "background:{bg};");
        }
        if let Some(sz) = rp.sz.filter(|s| Some(*s) != self.styles.doc_rpr.sz && *s > 0.0 && *s < 400.0) {
            let _ = write!(style, "font-size:{sz}pt;");
        }
        if let Some(f) = rp.font.as_ref().filter(|f| Some(*f) != self.styles.doc_rpr.font.as_ref()) {
            let _ = write!(style, "font-family:'{f}',sans-serif;");
        }
        let (pre, post) = match rp.valign.as_deref() {
            Some("superscript") => ("<sup>", "</sup>"),
            Some("subscript") => ("<sub>", "</sub>"),
            _ => ("", ""),
        };
        out.push_str(pre);
        if style.is_empty() {
            out.push_str(&body);
        } else {
            let _ = write!(out, "<span style=\"{}\">{body}</span>", esc(&style));
        }
        out.push_str(post);
    }

    /// Images (DrawingML and VML) and text boxes.
    fn drawing(&mut self, el: &El, out: &mut String) {
        if let Some(tb) = el.find("txbxContent") {
            out.push_str("<span class=\"docx-textbox\">");
            self.inline_blocks += 1;
            self.blocks(tb, out);
            self.inline_blocks -= 1;
            out.push_str("</span>");
            return;
        }
        let rid = el
            .find("blip")
            .and_then(|b| b.attr("embed").or(b.attr("link")))
            .or_else(|| el.find("imagedata").and_then(|i| i.attr("id")));
        let Some(rel) = rid.and_then(|id| self.rels.get(id)).filter(|r| !r.external) else { return };
        let ext = rel.target.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
        if !IMAGE_EXTS.contains(&ext.as_str()) {
            out.push_str("<span class=\"docx-noimg\">[image]</span>");
            return;
        }
        let entry = rel.target.clone();
        let enc: Vec<String> = entry.split('/').map(|s| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()).collect();
        let size = el.find("extent").and_then(|e| {
            let cx = e.attr("cx")?.parse::<f64>().ok()?;
            let cy = e.attr("cy")?.parse::<f64>().ok()?;
            Some((cx / 9525.0, cy / 9525.0))
        });
        let alt = el.find("docPr").and_then(|d| d.attr("descr").or(d.attr("title"))).unwrap_or("");
        let _ = write!(out, "<img class=\"docx-img\" src=\"{}{}\" alt=\"{}\"", self.media_base, enc.join("/"), esc(alt));
        if let Some((w, h)) = size.filter(|(w, h)| *w > 0.0 && *h > 0.0) {
            let _ = write!(out, " width=\"{}\" height=\"{}\"", w.round() as i64, h.round() as i64);
        }
        out.push('>');
        self.media.insert(entry);
    }

    fn table(&mut self, tbl: &El, out: &mut String) {
        struct Cell<'e> {
            col: usize,
            span: usize,
            merge: Option<bool>, // Some(true) restart, Some(false) continue
            el: &'e El,
        }
        let rows_el: Vec<&El> = tbl.els().flat_map(|e| match e.name.as_str() {
            "tr" => vec![e],
            "sdt" => e.child("sdtContent").map(|c| c.children("tr").collect()).unwrap_or_default(),
            _ => vec![],
        }).collect();
        let mut rows: Vec<Vec<Cell>> = Vec::with_capacity(rows_el.len());
        for tr in &rows_el {
            let mut col = tr
                .child("trPr")
                .and_then(|p| p.val("gridBefore"))
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let mut cells = Vec::new();
            let tcs = tr.els().flat_map(|e| match e.name.as_str() {
                "tc" => vec![e],
                "sdt" => e.child("sdtContent").map(|c| c.children("tc").collect()).unwrap_or_default(),
                _ => vec![],
            });
            for tc in tcs {
                let pr = tc.child("tcPr");
                let span = pr.and_then(|p| p.val("gridSpan")).and_then(|v| v.parse::<usize>().ok()).unwrap_or(1).clamp(1, 1000);
                let merge = pr.and_then(|p| p.child("vMerge")).map(|m| m.attr("val") == Some("restart"));
                cells.push(Cell { col, span, merge, el: tc });
                col += span;
            }
            rows.push(cells);
        }

        let jc = tbl.child("tblPr").and_then(|p| p.val("jc"));
        let align = match jc {
            Some("center") => " style=\"margin-left:auto;margin-right:auto\"",
            Some("right" | "end") => " style=\"margin-left:auto\"",
            _ => "",
        };
        let _ = write!(out, "<table class=\"docx-table\"{align}><tbody>");
        for (ri, row) in rows.iter().enumerate() {
            out.push_str("<tr>");
            for cell in row {
                if cell.merge == Some(false) {
                    continue;
                }
                let mut rowspan = 1;
                if cell.merge == Some(true) {
                    for next in &rows[ri + 1..] {
                        match next.iter().find(|c| c.col == cell.col) {
                            Some(c) if c.merge == Some(false) => rowspan += 1,
                            _ => break,
                        }
                    }
                }
                let pr = cell.el.child("tcPr");
                let mut style = String::new();
                if let Some(fill) = pr.and_then(|p| p.child("shd")).and_then(|s| s.attr("fill")).and_then(hex_color) {
                    let _ = write!(style, "background:{fill};");
                }
                if let Some(w) = pr
                    .and_then(|p| p.child("tcW"))
                    .filter(|w| w.attr("type") == Some("dxa"))
                    .and_then(|w| w.attr("w"))
                    .and_then(|v| v.parse::<i64>().ok())
                    .filter(|w| *w > 0)
                {
                    let _ = write!(style, "width:{};", px(w));
                }
                if let Some(v) = pr.and_then(|p| p.val("vAlign")) {
                    let v = match v {
                        "center" => "middle",
                        "bottom" => "bottom",
                        _ => "top",
                    };
                    let _ = write!(style, "vertical-align:{v};");
                }
                out.push_str("<td");
                if cell.span > 1 {
                    let _ = write!(out, " colspan=\"{}\"", cell.span);
                }
                if rowspan > 1 {
                    let _ = write!(out, " rowspan=\"{rowspan}\"");
                }
                if !style.is_empty() {
                    let _ = write!(out, " style=\"{}\"", esc(&style));
                }
                out.push('>');
                self.blocks(cell.el, out);
                out.push_str("</td>");
            }
            out.push_str("</tr>");
        }
        out.push_str("</tbody></table>");
    }
}

fn collect_math(el: &El, out: &mut String) {
    for k in &el.kids {
        match k {
            Node::El(e) if e.name == "t" => out.push_str(&e.text()),
            Node::El(e) => collect_math(e, out),
            Node::Text(_) => {}
        }
    }
}

/// Paragraph-level page breaks the body loop must honour before rendering `p`.
fn breaks_before(styles: &Styles, p: &El) -> bool {
    let ppr = p.child("pPr");
    let style_id = ppr.and_then(|x| x.val("pStyle")).map(str::to_string).or_else(|| styles.default_para.clone());
    let (mut pp, _, _) = styles.para(style_id.as_deref());
    pp.merge(&ParaProps::from_el(ppr));
    pp.page_break_before == Some(true)
}

/// A paragraph carrying a section break ends its page (unless the section is continuous).
fn section_break_after(p: &El) -> bool {
    p.child("pPr")
        .and_then(|x| x.child("sectPr"))
        .is_some_and(|s| s.val("type") != Some("continuous"))
}

struct PageSetup {
    width: i64,
    margins: [i64; 4], // top right bottom left, twips
}

fn page_setup(sect: Option<&El>) -> PageSetup {
    let mut ps = PageSetup { width: 12240, margins: [1440, 1440, 1440, 1440] };
    let Some(s) = sect else { return ps };
    if let Some(w) = s.child("pgSz").and_then(|p| p.attr("w")).and_then(|v| v.parse::<i64>().ok()) {
        ps.width = w.clamp(2880, 40000);
    }
    if let Some(m) = s.child("pgMar") {
        let g = |k: &str| m.attr(k).and_then(|v| v.parse::<i64>().ok()).map(|v| v.clamp(0, 10000));
        ps.margins = [
            g("top").unwrap_or(1440),
            g("right").unwrap_or(1440),
            g("bottom").unwrap_or(1440),
            g("left").unwrap_or(1440),
        ];
    }
    ps
}

/// Render a header or footer part referenced from the final section.
fn header_footer(pkg: &mut Pkg, ctx: &mut Ctx, doc_rels: &Rels, sect: Option<&El>, kind: &str) -> String {
    let Some(sect) = sect else { return String::new() };
    let refs: Vec<&El> = sect.children(kind).collect();
    let pick = refs
        .iter()
        .find(|r| r.attr("type") == Some("default"))
        .or_else(|| refs.first())
        .and_then(|r| r.attr("id"))
        .and_then(|id| doc_rels.get(id));
    let Some(rel) = pick.filter(|r| !r.external) else { return String::new() };
    let part = rel.target.clone();
    let Some(root) = pkg.part(&part) else { return String::new() };
    let Some(body) = root.els().next() else { return String::new() };
    let saved_rels = std::mem::replace(&mut ctx.rels, pkg.rels(&part));
    let saved_text = std::mem::take(&mut ctx.text);
    let mut html = String::new();
    ctx.blocks(body, &mut html);
    ctx.rels = saved_rels;
    ctx.text = saved_text;
    ctx.page_break = false;
    html
}

/// Footnotes and endnotes in the order they were referenced.
fn notes_html(pkg: &mut Pkg, ctx: &mut Ctx) -> String {
    if ctx.notes.is_empty() {
        return String::new();
    }
    let mut parts: HashMap<&str, (HashMap<String, El>, Rels)> = HashMap::new();
    for (kind, file, tag) in [("fn", "word/footnotes.xml", "footnote"), ("en", "word/endnotes.xml", "endnote")] {
        if !ctx.notes.iter().any(|(k, _)| *k == kind) {
            continue;
        }
        let mut map = HashMap::new();
        let list = pkg.part(file).and_then(|root| {
            root.kids.into_iter().find_map(|n| match n {
                Node::El(e) => Some(e),
                Node::Text(_) => None,
            })
        });
        for n in list.map(|l| l.kids).unwrap_or_default() {
            if let Node::El(e) = n {
                if e.name == tag {
                    if let Some(id) = e.attr("id").map(str::to_string) {
                        map.insert(id, e);
                    }
                }
            }
        }
        parts.insert(kind, (map, pkg.rels(file)));
    }
    let notes = std::mem::take(&mut ctx.notes);
    let mut html = String::from("<section class=\"docx-notes\"><ol>");
    for (i, (kind, id)) in notes.iter().enumerate() {
        let _ = write!(html, "<li id=\"docx-note-{}\">", i + 1);
        if let Some((map, rels)) = parts.get(kind) {
            if let Some(el) = map.get(id) {
                let saved = std::mem::replace(&mut ctx.rels, rels.clone());
                ctx.blocks(el, &mut html);
                ctx.rels = saved;
            }
        }
        html.push_str("</li>");
    }
    html.push_str("</ol></section>");
    // References inside notes are not numbered again.
    ctx.notes.clear();
    ctx.page_break = false;
    html
}

/// Render a .docx to HTML, with an outline (h1–h4) and word stats.
/// `media_base` is the notefile URL prefix for this document's images, ending in `/`.
pub fn render(path: &Path, token: &str, notefile_base: &str) -> Result<Rendered, String> {
    let mut pkg = Pkg::open(path)?;
    let doc = pkg.part("word/document.xml").ok_or("This file has no Word document part (word/document.xml).")?;
    let styles = Styles::parse(pkg.part("word/styles.xml"));
    let numbering = Numbering::parse(pkg.part("word/numbering.xml"));
    let doc_rels = pkg.rels("word/document.xml");
    let body = doc
        .child("document")
        .and_then(|d| d.child("body"))
        .ok_or("The Word document has no body.")?;
    let final_sect = body.child("sectPr");

    let mut ctx = Ctx {
        styles: &styles,
        numbering,
        rels: doc_rels.clone(),
        media_base: format!("{notefile_base}__docx/{token}/"),
        media: HashSet::new(),
        outline: Vec::new(),
        text: String::new(),
        para_text: String::new(),
        page_break: false,
        inline_blocks: 0,
        notes: Vec::new(),
        depth: 0,
    };

    let header = header_footer(&mut pkg, &mut ctx, &doc_rels, final_sect, "headerReference");
    let footer = header_footer(&mut pkg, &mut ctx, &doc_rels, final_sect, "footerReference");

    let mut pages: Vec<String> = vec![String::new()];
    for el in body.els() {
        if el.name == "p" && breaks_before(&styles, el) && !pages.last().expect("page").is_empty() {
            pages.push(String::new());
        }
        let cur = pages.last_mut().expect("page");
        match el.name.as_str() {
            "p" => ctx.paragraph(el, cur),
            "tbl" => ctx.table(el, cur),
            "sdt" => {
                if let Some(c) = el.child("sdtContent") {
                    ctx.blocks(c, cur);
                }
            }
            "customXml" => ctx.blocks(el, cur),
            "bookmarkStart" => ctx.bookmark(el, cur),
            _ => continue,
        }
        let section = el.name == "p" && section_break_after(el);
        if std::mem::take(&mut ctx.page_break) || section {
            pages.push(String::new());
        }
    }
    while pages.len() > 1 && pages.last().is_some_and(|p| p.is_empty()) {
        pages.pop();
    }
    let notes = notes_html(&mut pkg, &mut ctx);
    if let Some(last) = pages.last_mut() {
        last.push_str(&notes);
    }

    let ps = page_setup(final_sect);
    let mut page_style = format!(
        "width:{};padding:{} {} {} {};",
        px(ps.width),
        px(ps.margins[0]),
        px(ps.margins[1]),
        px(ps.margins[2]),
        px(ps.margins[3])
    );
    let sz = styles.doc_rpr.sz.filter(|s| *s > 0.0 && *s < 400.0).unwrap_or(10.0);
    let _ = write!(page_style, "font-size:{sz}pt;");
    if let Some(f) = &styles.doc_rpr.font {
        let _ = write!(page_style, "font-family:'{f}',Carlito,Calibri,'Liberation Sans',sans-serif;");
    }
    if let Some(l) = styles.doc_ppr.line.filter(|l| (0.5..=5.0).contains(l)) {
        let _ = write!(page_style, "line-height:{:.2};", l * 1.15);
    }

    let mut html = String::from("<div class=\"docx-doc\">");
    for page in &pages {
        let _ = write!(html, "<article class=\"docx-page\" style=\"{}\">", esc(&page_style));
        if !header.is_empty() {
            let _ = write!(html, "<header class=\"docx-header\">{header}</header>");
        }
        html.push_str(page);
        if !footer.is_empty() {
            let _ = write!(html, "<footer class=\"docx-footer\">{footer}</footer>");
        }
        html.push_str("</article>");
    }
    html.push_str("</div>");

    let stats = word_stats(&ctx.text, false);
    Ok(Rendered {
        preview: DocxPreview { html, outline: ctx.outline, stats, token: token.to_string() },
        media: ctx.media,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing""#;

    fn build(parts: &[(&str, &str)], bin: &[(&str, &[u8])]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("notedeck_docx_tests");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(format!("t{}-{}.docx", std::process::id(), parts.len() * 31 + parts[0].1.len()));
        let f = File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        for (n, c) in parts {
            z.start_file(*n, opts).unwrap();
            z.write_all(c.as_bytes()).unwrap();
        }
        for (n, c) in bin {
            z.start_file(*n, opts).unwrap();
            z.write_all(c).unwrap();
        }
        z.finish().unwrap();
        p
    }

    fn doc(body: &str) -> String {
        format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document {W}><w:body>{body}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:body></w:document>"#)
    }

    const STYLES: &str = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
      <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri"/><w:sz w:val="22"/></w:rPr></w:rPrDefault></w:docDefaults>
      <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
      <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:rPr><w:b/><w:sz w:val="32"/></w:rPr></w:style>
      <w:style w:type="paragraph" w:styleId="Sub"><w:name w:val="Subhead"/><w:basedOn w:val="Heading1"/><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style>
      <w:style w:type="character" w:styleId="Strong"><w:name w:val="Strong"/><w:rPr><w:i/></w:rPr></w:style>
    </w:styles>"#;

    const NUMBERING: &str = r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
      <w:abstractNum w:abstractNumId="0">
        <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl>
        <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%1.%2)"/></w:lvl>
      </w:abstractNum>
      <w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="&#61623;"/></w:lvl></w:abstractNum>
      <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
      <w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num>
    </w:numbering>"#;

    fn li(num: u32, lvl: u32, text: &str) -> String {
        format!(r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{lvl}"/><w:numId w:val="{num}"/></w:numPr></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#)
    }

    #[test]
    fn list_letters_stay_short() {
        assert_eq!((letters(1).as_str(), letters(28).as_str(), letters(780).len()), ("A", "BB", 30));
        assert_eq!(format_num(u32::MAX, "lowerLetter"), u32::MAX.to_string());
    }

    #[test]
    fn deeply_nested_xml_is_refused() {
        let nested = |n: usize| format!("{}{}", "<a>".repeat(n), "</a>".repeat(n));
        assert!(parse_xml(&nested(400)).is_ok());
        assert!(parse_xml(&nested(200_000)).is_err());
        assert!(parse_xml(&"<a>".repeat(200_000)).is_err());
    }

    #[test]
    fn renders_headings_runs_lists_links_and_escapes() {
        let body = format!(
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Intro &amp; &lt;scope&gt;</w:t></w:r></w:p>
            <w:p><w:r><w:rPr><w:b/><w:color w:val="FF0000"/></w:rPr><w:t xml:space="preserve">Bold red </w:t></w:r><w:r><w:rPr><w:rStyle w:val="Strong"/><w:color w:val="red;x:expression(1)"/></w:rPr><w:t>styled</w:t></w:r><w:hyperlink r:id="rLink"><w:r><w:t>site</w:t></w:r></w:hyperlink><w:hyperlink r:id="rBad"><w:r><w:t>bad</w:t></w:r></w:hyperlink></w:p>
            {}{}{}{}
            <w:p><w:pPr><w:pStyle w:val="Sub"/></w:pPr><w:r><w:t>Deeper</w:t></w:r><w:r><w:br w:type="page"/></w:r></w:p>
            <w:p><w:r><w:t>Page two</w:t></w:r><w:r><w:footnoteReference w:id="2"/></w:r></w:p>"#,
            li(1, 0, "one"),
            li(1, 1, "sub"),
            li(1, 0, "two"),
            li(2, 0, "dot"),
        );
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="rLink" Type="hyperlink" Target="https://example.org/a?b=1&amp;c=2" TargetMode="External"/>
          <Relationship Id="rBad" Type="hyperlink" Target="javascript:alert(1)" TargetMode="External"/>
        </Relationships>"#;
        let footnotes = format!(r#"<w:footnotes {W}><w:footnote w:id="0" w:type="separator"><w:p/></w:footnote><w:footnote w:id="2"><w:p><w:r><w:footnoteRef/></w:r><w:r><w:t>A note</w:t></w:r></w:p></w:footnote></w:footnotes>"#);
        let p = build(
            &[
                ("word/document.xml", &doc(&body)),
                ("word/styles.xml", STYLES),
                ("word/numbering.xml", NUMBERING),
                ("word/_rels/document.xml.rels", rels),
                ("word/footnotes.xml", &footnotes),
            ],
            &[],
        );
        let r = render(&p, "docx-1", "notefile://localhost/").unwrap();
        let html = &r.preview.html;
        assert!(html.contains(r#"<h1 id="docx-h0" style="font-size:16pt;">"#), "{html}");
        assert!(html.contains("Intro &amp; &lt;scope&gt;"));
        assert!(!html.contains("<scope>"));
        assert!(html.contains("font-weight:bold;color:#ff0000;"), "{html}");
        assert!(html.contains("font-style:italic;"), "char style applies");
        assert!(!html.contains("expression"), "bad colours are dropped");
        assert!(html.contains(r#"href="https://example.org/a?b=1&amp;c=2""#), "{html}");
        assert!(!html.contains("javascript"));
        for m in ["1.", "1.a)", "2.", "•"] {
            assert!(html.contains(&format!("<span class=\"docx-marker\">{m}</span>")), "marker {m}: {html}");
        }
        assert_eq!(html.matches("<article class=\"docx-page\"").count(), 2, "page break splits pages");
        assert!(html.contains("<li id=\"docx-note-1\">"), "{html}");
        assert!(html.contains("A note"));
        let outline: Vec<(u8, &str)> = r.preview.outline.iter().map(|h| (h.level, h.text.as_str())).collect();
        assert_eq!(outline, [(1, "Intro & <scope>"), (2, "Deeper")]);
        assert!(html.contains(r#"id="docx-h1""#));
        assert!(r.preview.stats.words >= 12, "{:?}", r.preview.stats);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn tables_merge_cells_and_images_use_tokens() {
        let body = r#"<w:tbl><w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>wide</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:vMerge w:val="restart"/><w:shd w:fill="DDEEFF"/></w:tcPr><w:p><w:r><w:t>tall</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc></w:tr></w:tbl>
          <w:p><w:r><w:drawing><wp:inline><wp:extent cx="952500" cy="476250"/><wp:docPr id="1" name="Pic" descr="A &quot;cat&quot;"/><a:graphic><a:graphicData><a:blip r:embed="rImg"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>
          <w:p><w:r><w:drawing><a:blip r:embed="rEmf"/></w:drawing></w:r></w:p>"#;
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="rImg" Type="image" Target="media/my image.png"/>
          <Relationship Id="rEmf" Type="image" Target="../word/media/x.emf"/>
        </Relationships>"#;
        let p = build(
            &[("word/document.xml", &doc(body)), ("word/_rels/document.xml.rels", rels)],
            &[("word/media/my image.png", b"\x89PNG fake")],
        );
        let r = render(&p, "docx-7", "http://notefile.localhost/").unwrap();
        let html = &r.preview.html;
        assert!(html.contains(r#"<td colspan="2">"#), "{html}");
        assert!(html.contains(r#"<td rowspan="2" style="background:#ddeeff;">"#), "{html}");
        assert_eq!(html.matches("<td").count(), 4, "continued merge cell is skipped: {html}");
        assert!(html.contains(r#"src="http://notefile.localhost/__docx/docx-7/word/media/my%20image%2Epng""#), "{html}");
        assert!(html.contains(r#"width="100" height="50""#));
        assert!(html.contains(r#"alt="A &quot;cat&quot;""#));
        assert!(html.contains("docx-noimg"), "emf is not shown as <img>");
        assert_eq!(r.media.into_iter().collect::<Vec<_>>(), ["word/media/my image.png"]);
        assert_eq!(read_media(&p, "word/media/my image.png").as_deref(), Some(&b"\x89PNG fake"[..]));
        assert!(read_media(&p, "word/none.png").is_none());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn helpers() {
        assert_eq!(resolve_target("word", "media/a.png"), "word/media/a.png");
        assert_eq!(resolve_target("word", "../customXml/x.xml"), "customXml/x.xml");
        assert_eq!(resolve_target("word", "/word/media/b.png"), "word/media/b.png");
        assert_eq!(letters(28), "BB");
        assert_eq!(roman(1994), "MCMXCIV");
        assert_eq!(safe_font("Times New Roman").as_deref(), Some("Times New Roman"));
        assert!(safe_font("x';}body{").is_none());
        assert!(render(Path::new("/nonexistent.docx"), "t", "x/").is_err());
    }
}
