//! Reads the slides of an existing PowerPoint file and changes them: add, copy, move, delete and
//! edit. The XML is spliced, so what a change doesn't touch stays byte for byte the same, and the
//! other entries of the zip are copied as they are.

use std::collections::HashSet;
use std::rc::Rc;

use quick_xml::events::Event;
use serde::Serialize;

use super::*;

/// Most XML read from one file.
const MAX_XML: usize = 64 * 1024 * 1024;
/// Most bytes written into new and changed parts.
const MAX_NEW: usize = 200 * 1024 * 1024;
const MAX_NODES: usize = 500_000;
const MAX_DEPTH: usize = 200;
const MAX_ENTRIES: usize = 20_000;
const MAX_SLIDES: usize = 1000;
pub const MAX_CHANGES: usize = 100;
pub const MAX_MARKDOWN: usize = 200_000;
pub const MAX_TEXT: usize = 50_000;
const DAMAGED: &str = "The presentation is damaged or too complex to change.";

const CT: &str = "application/vnd.openxmlformats-officedocument.";
const NS_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
/// The built-in table style “Medium Style 2, Accent 1”: it takes the colours of the deck's theme.
const TABLE_STYLE: &str = "{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}";

pub enum Change {
    Add { markdown: String, position: Option<usize> },
    Delete { slide: usize },
    Move { slide: usize, to: usize },
    Duplicate { slide: usize },
    SetText { slide: usize, shape: String, text: String },
    SetNotes { slide: usize, text: String },
    /// `frame` is left, top, width and height in percent of the slide.
    AddImage { slide: usize, image: String, frame: [Option<f64>; 4], alt: Option<String> },
}

#[derive(Serialize)]
pub struct DeckInfo {
    pub layouts: Vec<String>,
    pub slides: Vec<SlideInfo>,
}

#[derive(Serialize)]
pub struct SlideInfo {
    pub slide: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    pub layout: String,
    pub shapes: Vec<ShapeInfo>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

#[derive(Serialize)]
pub struct ShapeInfo {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
}

// ------------------------------------------------------------------ XML with places

#[derive(Debug, Default)]
struct Node {
    /// With its prefix, as written.
    name: String,
    attrs: Vec<(String, String)>,
    start: usize,
    /// After the start tag, at the end tag, and after it. All the same for an empty element.
    open_end: usize,
    close_start: usize,
    end: usize,
    kids: Vec<Node>,
}

fn local(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |n| n.1)
}

impl Node {
    fn is(&self, name: &str) -> bool {
        local(&self.name) == name
    }
    /// An attribute without a prefix.
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|a| a.0 == name).map(|a| a.1.as_str())
    }
    /// A relationship attribute such as `r:id`: the one with a prefix.
    fn rel(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|a| !a.0.starts_with("xmlns") && a.0.split_once(':').is_some_and(|p| p.1 == name)).map(|a| a.1.as_str())
    }
    fn kid(&self, name: &str) -> Option<&Node> {
        self.kids.iter().find(|k| k.is(name))
    }
    fn path(&self, names: &[&str]) -> Option<&Node> {
        names.iter().try_fold(self, |n, name| n.kid(name))
    }
    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.kids.iter().filter(move |k| k.is(name))
    }
    fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a Node)) {
        f(self);
        self.kids.iter().for_each(|k| k.walk(f));
    }
    fn prefix(&self) -> &str {
        self.name.find(':').map_or("", |p| &self.name[..=p])
    }
    fn is_empty_tag(&self) -> bool {
        self.open_end == self.end
    }
}

/// The root element of `xml`.
fn tree(xml: &str) -> Result<Node, String> {
    let bom = if xml.starts_with('\u{feff}') { 3 } else { 0 };
    let mut reader = quick_xml::Reader::from_str(&xml[bom..]);
    let mut stack = vec![Node::default()];
    let mut nodes = 0;
    let mut at = bom;
    loop {
        let event = reader.read_event().map_err(|_| DAMAGED)?;
        let end = bom + reader.buffer_position() as usize;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                nodes += 1;
                if nodes > MAX_NODES || stack.len() > MAX_DEPTH {
                    return Err(DAMAGED.into());
                }
                let mut attrs = Vec::new();
                for a in e.attributes() {
                    let a = a.map_err(|_| DAMAGED)?;
                    let value = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|_| DAMAGED)?;
                    attrs.push((a.key.as_ref().to_string(), value.into_owned()));
                }
                let node = Node { name: e.name().as_ref().to_string(), attrs, start: at, open_end: end, close_start: end, end, kids: Vec::new() };
                if matches!(event, Event::Start(_)) {
                    stack.push(node);
                } else {
                    stack.last_mut().ok_or(DAMAGED)?.kids.push(node);
                }
            }
            Event::End(_) => {
                let mut node = stack.pop().ok_or(DAMAGED)?;
                (node.close_start, node.end) = (at, end);
                stack.last_mut().ok_or(DAMAGED)?.kids.push(node);
            }
            Event::Eof => break,
            _ => {}
        }
        at = end;
    }
    match (stack.pop(), stack.is_empty()) {
        (Some(mut doc), true) if doc.kids.len() == 1 => Ok(doc.kids.remove(0)),
        _ => Err(DAMAGED.into()),
    }
}

fn apply(xml: &str, mut splices: Splices) -> String {
    splices.sort_by_key(|s| (s.0.start, s.0.end));
    // What lies inside something that is replaced goes with it.
    let mut done = 0;
    splices.retain(|s| {
        let keep = s.0.start >= done;
        if keep {
            done = s.0.end;
        }
        keep
    });
    splice(xml, 0..xml.len(), &splices)
}

/// Put `content` at the end of what is in `node`.
fn append(xml: &str, node: &Node, content: &str) -> (Range<usize>, String) {
    if node.is_empty_tag() {
        let open = xml[node.start..node.end].trim_end_matches('>').trim_end_matches('/');
        (node.start..node.end, format!("{open}>{content}</{}>", node.name))
    } else {
        (node.close_start..node.close_start, content.into())
    }
}

/// The prefix, with its colon, that the root declares for a namespace.
fn prefix_of(root: &Node, uri: &str, default: &str) -> String {
    let found = root.attrs.iter().find_map(|(k, v)| {
        let p = k.strip_prefix("xmlns")?;
        (v == uri).then(|| if p.is_empty() { String::new() } else { format!("{}:", p.trim_start_matches(':')) })
    });
    found.unwrap_or_else(|| default.into())
}

/// Our own XML, written with `p:`, `a:` and `r:`, in the prefixes of the part it goes into.
fn in_prefixes(root: &Node, xml: &str) -> String {
    let (p, a, r) = (prefix_of(root, NS_P, "p:"), prefix_of(root, NS_A, "a:"), prefix_of(root, NS_R, "r:"));
    // What a user wrote is escaped, so these only match our own tags.
    let mut out = xml.replace("<p:", "<\u{1}").replace("</p:", "</\u{1}").replace("<a:", "<\u{2}").replace("</a:", "</\u{2}").replace(" r:embed=\"", &format!(" {r}embed=\"")).replace('\u{1}', &p).replace('\u{2}', &a);
    // A prefix the root doesn't declare is declared on the new element itself.
    let mut declare = String::new();
    for (prefix, uri, ours) in [(&p, NS_P, "p"), (&a, NS_A, "a"), (&r, NS_R, "r")] {
        if *prefix == format!("{ours}:") && !root.attrs.iter().any(|k| k.0 == format!("xmlns:{ours}")) {
            let _ = write!(declare, " xmlns:{ours}=\"{uri}\"");
        }
    }
    if let Some(at) = out.find([' ', '>', '/']) {
        out.insert_str(at, &declare);
    }
    out
}

fn relation_type(short: &str) -> String {
    format!("{NS_R}/{short}")
}

// ------------------------------------------------------------------ the package

#[derive(Clone, Debug)]
struct Relation {
    id: String,
    /// The whole type URI.
    kind: String,
    /// The part it leads to; the address for one outside the file.
    target: String,
    external: bool,
}

impl Relation {
    /// The last word of the type, such as `slide`.
    fn short(&self) -> &str {
        self.kind.rsplit('/').next().unwrap_or("")
    }
}

struct Deck<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    /// Names of the entries the file came with, in order.
    names: Vec<String>,
    index: HashMap<String, usize>,
    cache: HashMap<String, Rc<String>>,
    changed: HashMap<String, Vec<u8>>,
    /// New parts, in the order they were made.
    added: Vec<String>,
    deleted: HashSet<String>,
    read: usize,
    written: usize,
}

fn dir_of(part: &str) -> (&str, &str) {
    part.rsplit_once('/').unwrap_or(("", part))
}

fn rels_name(part: &str) -> String {
    let (dir, file) = dir_of(part);
    let slash = if dir.is_empty() { "" } else { "/" };
    format!("{dir}{slash}_rels/{file}.rels")
}

/// The part that a relationship of `source` with this target leads to.
fn resolve(source: &str, target: &str) -> String {
    let decoded = percent_encoding::percent_decode_str(target).decode_utf8_lossy();
    let mut parts: Vec<&str> = if decoded.starts_with('/') { vec![] } else { dir_of(source).0.split('/').filter(|s| !s.is_empty()).collect() };
    for seg in decoded.split('/') {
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

/// How `source` names the part `to`.
fn relative(source: &str, to: &str) -> String {
    let from: Vec<&str> = dir_of(source).0.split('/').filter(|s| !s.is_empty()).collect();
    let to_parts: Vec<&str> = to.split('/').collect();
    let same = from.iter().zip(&to_parts[..to_parts.len() - 1]).take_while(|(a, b)| a == b).count();
    format!("{}{}", "../".repeat(from.len() - same), to_parts[same..].join("/"))
}

impl<'a> Deck<'a> {
    fn open(bytes: &'a [u8]) -> Result<Self, String> {
        let bad = |e: zip::result::ZipError| format!("Not a valid .pptx file: {e}");
        let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(bad)?;
        if zip.len() > MAX_ENTRIES {
            return Err("The file has too many parts.".into());
        }
        let mut names = Vec::with_capacity(zip.len());
        let mut index = HashMap::new();
        for i in 0..zip.len() {
            let name = zip.by_index_raw(i).map_err(bad)?.name().map(|n| n.into_owned()).unwrap_or_default();
            index.insert(name.clone(), i);
            names.push(name);
        }
        let deck = Deck { zip, names, index, cache: HashMap::new(), changed: HashMap::new(), added: Vec::new(), deleted: HashSet::new(), read: 0, written: 0 };
        if !deck.has("ppt/presentation.xml") || !deck.has("[Content_Types].xml") {
            return Err("This is not a .pptx file: it has no presentation.".into());
        }
        Ok(deck)
    }

    fn has(&self, part: &str) -> bool {
        !self.deleted.contains(part) && (self.changed.contains_key(part) || self.index.contains_key(part))
    }

    fn bytes(&mut self, part: &str) -> Result<Vec<u8>, String> {
        if !self.has(part) {
            return Err(format!("The file is damaged: “{part}” is missing."));
        }
        if let Some(b) = self.changed.get(part) {
            return Ok(b.clone());
        }
        let cant = |e: String| format!("“{part}” in the file can't be read: {e}");
        let entry = self.zip.by_index(self.index[part]).map_err(|e| cant(e.to_string()))?;
        let mut data = Vec::new();
        entry.take((MAX_XML - self.read.min(MAX_XML)) as u64 + 1).read_to_end(&mut data).map_err(|e| cant(e.to_string()))?;
        self.read += data.len();
        if self.read > MAX_XML {
            return Err("The presentation is too large to change.".into());
        }
        Ok(data)
    }

    fn text(&mut self, part: &str) -> Result<Rc<String>, String> {
        if let Some(t) = self.cache.get(part).filter(|_| !self.deleted.contains(part)) {
            return Ok(t.clone());
        }
        let text = Rc::new(String::from_utf8(self.bytes(part)?).map_err(|_| format!("“{part}” in the file is not UTF-8 text."))?);
        self.cache.insert(part.into(), text.clone());
        Ok(text)
    }

    fn xml(&mut self, part: &str) -> Result<(Rc<String>, Node), String> {
        let text = self.text(part)?;
        let root = tree(&text)?;
        Ok((text, root))
    }

    fn set_bytes(&mut self, part: &str, data: Vec<u8>) -> Result<(), String> {
        self.written = self.written.saturating_add(data.len());
        if self.written > MAX_NEW {
            return Err("The changes would make the file too large.".into());
        }
        self.cache.remove(part);
        self.deleted.remove(part);
        if !self.index.contains_key(part) && !self.changed.contains_key(part) {
            self.added.push(part.into());
        }
        self.changed.insert(part.into(), data);
        Ok(())
    }

    fn set(&mut self, part: &str, text: String) -> Result<(), String> {
        self.set_bytes(part, text.into_bytes())
    }

    fn splice(&mut self, part: &str, splices: Splices) -> Result<(), String> {
        if splices.is_empty() {
            return Ok(());
        }
        let text = self.text(part)?;
        self.set(part, apply(&text, splices))
    }

    /// An unused part name like `ppt/slides/slide7.xml`.
    fn new_name(&self, stem: &str, ext: &str) -> String {
        let taken: HashSet<String> = self.names.iter().chain(&self.added).map(|n| n.to_ascii_lowercase()).collect();
        (1..).map(|n| format!("{stem}{n}.{ext}")).find(|n| !taken.contains(&n.to_ascii_lowercase())).expect("an unused number")
    }

    fn relations(&mut self, part: &str) -> Result<Vec<Relation>, String> {
        let name = rels_name(part);
        if !self.has(&name) {
            return Ok(Vec::new());
        }
        let (_, root) = self.xml(&name)?;
        Ok(root
            .all("Relationship")
            .filter_map(|r| {
                let external = r.attr("TargetMode") == Some("External");
                let target = r.attr("Target")?;
                Some(Relation { id: r.attr("Id")?.into(), kind: r.attr("Type")?.into(), target: if external { target.into() } else { resolve(part, target) }, external })
            })
            .collect())
    }

    /// The first part that `part` has a relationship of this kind to.
    fn related(&mut self, part: &str, kind: &str) -> Result<Option<String>, String> {
        Ok(self.relations(part)?.into_iter().find(|r| !r.external && r.short() == kind && self.has(&r.target)).map(|r| r.target))
    }

    fn target(&mut self, part: &str, id: &str) -> Result<Option<String>, String> {
        Ok(self.relations(part)?.into_iter().find(|r| !r.external && r.id == id).map(|r| r.target))
    }

    /// Add a relationship of `part` and give its id.
    fn relate(&mut self, part: &str, kind: &str, target: &str, external: bool) -> Result<String, String> {
        let name = rels_name(part);
        if !self.has(&name) {
            self.set(&name, format!("{XML_HEAD}<Relationships xmlns=\"{NS_REL}\"/>"))?;
        }
        let used: HashSet<String> = self.relations(part)?.into_iter().map(|r| r.id).collect();
        let id = (1..).map(|n| format!("rId{n}")).find(|i| !used.contains(i)).expect("an unused id");
        let (text, root) = self.xml(&name)?;
        let to = if external { target.to_string() } else { relative(part, target) };
        let mode = if external { " TargetMode=\"External\"" } else { "" };
        let new = format!("<{}Relationship Id=\"{id}\" Type=\"{}\" Target=\"{}\"{mode}/>", root.prefix(), xml(kind), xml(&to));
        self.splice(&name, vec![append(&text, &root, &new)])?;
        Ok(id)
    }

    fn unrelate(&mut self, part: &str, ids: &[String]) -> Result<(), String> {
        let name = rels_name(part);
        let (_, root) = self.xml(&name)?;
        let gone = root.all("Relationship").filter(|r| r.attr("Id").is_some_and(|i| ids.iter().any(|x| x == i))).map(|r| (r.start..r.end, String::new())).collect();
        self.splice(&name, gone)
    }

    fn content_type(&mut self, part: &str) -> Result<Option<String>, String> {
        let (_, root) = self.xml("[Content_Types].xml")?;
        let full = format!("/{part}");
        let ext = part.rsplit('.').next().unwrap_or("");
        let over = root.all("Override").find(|o| o.attr("PartName").is_some_and(|n| n.eq_ignore_ascii_case(&full)));
        let default = root.all("Default").find(|d| d.attr("Extension").is_some_and(|e| e.eq_ignore_ascii_case(ext)));
        Ok(over.or(default).and_then(|n| n.attr("ContentType")).map(String::from))
    }

    fn set_type(&mut self, part: &str, kind: &str) -> Result<(), String> {
        let (text, root) = self.xml("[Content_Types].xml")?;
        let full = format!("/{part}");
        let new = format!("<{}Override PartName=\"{}\" ContentType=\"{}\"/>", root.prefix(), xml(&full), xml(kind));
        let old = root.all("Override").find(|o| o.attr("PartName").is_some_and(|n| n.eq_ignore_ascii_case(&full)));
        let change = old.map_or_else(|| append(&text, &root, &new), |o| (o.start..o.end, new.clone()));
        self.splice("[Content_Types].xml", vec![change])
    }

    fn default_type(&mut self, ext: &str) -> Result<(), String> {
        let (text, root) = self.xml("[Content_Types].xml")?;
        if root.all("Default").any(|d| d.attr("Extension").is_some_and(|e| e.eq_ignore_ascii_case(ext))) {
            return Ok(());
        }
        let new = format!("<{}Default Extension=\"{ext}\" ContentType=\"image/{ext}\"/>", root.prefix());
        self.splice("[Content_Types].xml", vec![append(&text, &root, &new)])
    }

    fn new_part(&mut self, part: &str, kind: &str, text: String) -> Result<(), String> {
        self.set(part, text)?;
        self.set_type(part, kind)
    }

    /// Take a part and its relationships out of the file.
    fn delete(&mut self, part: &str) -> Result<(), String> {
        for name in [part.to_string(), rels_name(part)] {
            if self.has(&name) {
                self.changed.remove(&name);
                self.cache.remove(&name);
                self.added.retain(|a| a != &name);
                self.deleted.insert(name);
            }
        }
        let (_, root) = self.xml("[Content_Types].xml")?;
        // LibreOffice gives relationship parts an override of their own.
        let full = [format!("/{part}"), format!("/{}", rels_name(part))];
        let gone = root.all("Override").filter(|o| o.attr("PartName").is_some_and(|n| full.iter().any(|f| n.eq_ignore_ascii_case(f)))).map(|o| (o.start..o.end, String::new())).collect();
        self.splice("[Content_Types].xml", gone)
    }

    fn parts(&self) -> Vec<String> {
        self.names.iter().chain(&self.added).filter(|n| !self.deleted.contains(*n)).cloned().collect()
    }

    /// Every relationship inside the file, as (source part, relationship).
    fn all_relations(&mut self) -> Result<Vec<(String, Relation)>, String> {
        let mut out = Vec::new();
        for name in self.parts() {
            let Some((dir, file)) = name.strip_suffix(".rels").and_then(|n| n.rsplit_once("_rels/")) else { continue };
            let source = format!("{dir}{file}");
            out.extend(self.relations(&source)?.into_iter().filter(|r| !r.external).map(|r| (source.clone(), r)));
            if out.len() > 100_000 {
                return Err(DAMAGED.into());
            }
        }
        Ok(out)
    }

    /// The parts that something leads to.
    fn used(&mut self) -> Result<HashSet<String>, String> {
        Ok(self.all_relations()?.into_iter().map(|r| r.1.target).collect())
    }

    /// Take out the elements of `part` that use one of these relationships.
    fn drop_uses(&mut self, part: &str, ids: &[String]) -> Result<(), String> {
        fn visit(n: &Node, ids: &[String], out: &mut Splices) -> bool {
            let uses = n.attrs.iter().any(|a| a.0.split_once(':').is_some_and(|p| p.0 != "xmlns" && matches!(p.1, "id" | "embed" | "link" | "pict")) && ids.contains(&a.1));
            if uses {
                out.push((n.start..n.end, String::new()));
                return true;
            }
            let before = out.len();
            let removed = n.kids.iter().filter(|k| visit(k, ids, out)).count();
            // An extension, or a list of them, that held nothing else goes too.
            if removed > 0 && removed == n.kids.len() && (n.is("ext") || n.is("extLst")) {
                out.truncate(before);
                out.push((n.start..n.end, String::new()));
                return true;
            }
            false
        }
        if !self.has(part) || !part.ends_with(".xml") {
            return Ok(());
        }
        let (_, root) = self.xml(part)?;
        let mut gone = Splices::new();
        visit(&root, ids, &mut gone);
        self.splice(part, gone)
    }

    // -------------------------------------------------------------- slides

    /// The slides in the order they are shown: number and part.
    fn slides(&mut self) -> Result<Vec<(u32, String)>, String> {
        let (_, root) = self.xml("ppt/presentation.xml")?;
        let rels = self.relations("ppt/presentation.xml")?;
        let mut out = Vec::new();
        for s in root.kid("sldIdLst").into_iter().flat_map(|l| l.all("sldId")) {
            let part = s.rel("id").and_then(|id| rels.iter().find(|r| r.id == id && !r.external));
            let (Some(id), Some(part)) = (s.attr("id").and_then(|i| i.parse().ok()), part) else { return Err(DAMAGED.into()) };
            out.push((id, part.target.clone()));
            if out.len() > MAX_SLIDES {
                return Err(format!("The presentation has more than {MAX_SLIDES} slides."));
            }
        }
        Ok(out)
    }

    fn slide(&mut self, n: usize) -> Result<(u32, String), String> {
        let list = self.slides()?;
        n.checked_sub(1).and_then(|i| list.get(i)).cloned().ok_or_else(|| format!("There is no slide {n}: there are {} slides.", list.len()))
    }

    /// Width and height of a slide in EMU.
    fn size(&mut self) -> Result<(f64, f64), String> {
        let (_, root) = self.xml("ppt/presentation.xml")?;
        let of = |k: &str, d: f64| root.kid("sldSz").and_then(|s| s.attr(k)).and_then(|v| v.parse::<f64>().ok()).filter(|v| (1000.0..=5.0e8).contains(v)).unwrap_or(d);
        Ok((of("cx", 9_144_000.0), of("cy", 6_858_000.0)))
    }

    /// Put these (number, relationship id) entries into the slide list, in this order. Those
    /// without an id are there already and keep their text.
    fn write_order(&mut self, order: &[(u32, Option<String>)]) -> Result<(), String> {
        let (text, root) = self.xml("ppt/presentation.xml")?;
        let p = root.prefix();
        let r = prefix_of(&root, NS_R, "r:");
        let old: HashMap<u32, &str> = root.kid("sldIdLst").into_iter().flat_map(|l| l.all("sldId")).filter_map(|s| Some((s.attr("id")?.parse().ok()?, &text[s.start..s.end]))).collect();
        let items: String = order
            .iter()
            .map(|(id, rid)| match rid {
                Some(rid) => format!("<{p}sldId id=\"{id}\" {r}id=\"{rid}\"/>"),
                None => old.get(id).copied().unwrap_or_default().to_string(),
            })
            .collect();
        let change = match root.kid("sldIdLst") {
            Some(l) if l.is_empty_tag() => (l.start..l.end, format!("<{0}>{items}</{0}>", l.name)),
            Some(l) => (l.open_end..l.close_start, items),
            None => return Err(DAMAGED.into()),
        };
        self.splice("ppt/presentation.xml", vec![change])
    }

    fn order(&mut self) -> Result<Vec<(u32, Option<String>)>, String> {
        Ok(self.slides()?.iter().map(|s| (s.0, None)).collect())
    }

    /// Keep sections in step with the slide list. A slide that was added or `moved` goes into the
    /// section of the one before it.
    fn sync_sections(&mut self, moved: Option<u32>) -> Result<(), String> {
        let order: Vec<u32> = self.slides()?.iter().map(|s| s.0).collect();
        let (_, root) = self.xml("ppt/presentation.xml")?;
        let mut lists = Vec::new();
        root.walk(&mut |n| {
            if n.is("sectionLst") {
                lists.extend(n.all("section").filter_map(|s| Some((s.kid("sldIdLst")?, s.prefix()))));
            }
        });
        if lists.is_empty() {
            return Ok(());
        }
        let mut of: HashMap<u32, usize> = HashMap::new();
        for (i, (l, _)) in lists.iter().enumerate() {
            of.extend(l.all("sldId").filter_map(|s| Some((s.attr("id")?.parse().ok()?, i))));
        }
        if let Some(id) = moved {
            of.remove(&id);
            let at = order.iter().position(|o| *o == id).ok_or(DAMAGED)?;
            let near = order[..at].iter().rev().find_map(|o| of.get(o)).or_else(|| order[at + 1..].iter().find_map(|o| of.get(o)));
            let section = near.copied().unwrap_or(0);
            of.insert(id, section);
        }
        let mut changes = Splices::new();
        for (i, (l, p)) in lists.iter().enumerate() {
            let now: Vec<u32> = order.iter().copied().filter(|o| of.get(o) == Some(&i)).collect();
            let was: Vec<u32> = l.all("sldId").filter_map(|s| s.attr("id")?.parse().ok()).collect();
            if now != was {
                let items: String = now.iter().map(|id| format!("<{p}sldId id=\"{id}\"/>")).collect();
                changes.push((l.start..l.end, format!("<{0}>{items}</{0}>", l.name)));
            }
        }
        self.splice("ppt/presentation.xml", changes)
    }

    /// Enter new slide parts so that the first of them is slide number `at` + 1.
    fn insert(&mut self, at: usize, parts: &[String]) -> Result<(), String> {
        let list = self.slides()?;
        if list.len() + parts.len() > MAX_SLIDES {
            return Err(format!("A presentation can have up to {MAX_SLIDES} slides here."));
        }
        let mut next = list.iter().map(|s| s.0).max().unwrap_or(0).max(255);
        let mut order = self.order()?;
        let mut new = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            next = next.checked_add(1).filter(|n| *n < 0x8000_0000).ok_or("The presentation has no slide numbers left.")?;
            let rid = self.relate("ppt/presentation.xml", &relation_type("slide"), part, false)?;
            order.insert(at + i, (next, Some(rid)));
            new.push(next);
        }
        self.write_order(&order)?;
        new.into_iter().try_for_each(|id| self.sync_sections(Some(id)))
    }

    fn move_slide(&mut self, from: usize, to: usize) -> Result<(), String> {
        let (id, _) = self.slide(from)?;
        let mut order = self.order()?;
        if to == 0 || to > order.len() {
            return Err(format!("“to” has to be between 1 and {}.", order.len()));
        }
        let item = order.remove(from - 1);
        order.insert(to - 1, item);
        self.write_order(&order)?;
        self.sync_sections(Some(id))
    }

    fn delete_slide(&mut self, n: usize) -> Result<(), String> {
        let (_, part) = self.slide(n)?;
        let mut order = self.order()?;
        if order.len() == 1 {
            return Err("A presentation needs at least one slide: this is the only one.".into());
        }
        order.remove(n - 1);
        // Another entry of the list may show the same part.
        if self.slides()?.iter().filter(|s| s.1 == part).count() > 1 {
            return Err(DAMAGED.into());
        }
        let mut targets: HashSet<String> = [part.clone()].into();
        targets.extend(self.related(&part, "notesSlide")?);
        // What only these parts used goes with them.
        let mut candidates = Vec::new();
        for p in &targets {
            candidates.extend(self.relations(p)?);
        }
        let mut referrers: HashMap<String, Vec<String>> = HashMap::new();
        for (source, r) in self.all_relations()? {
            if targets.contains(&r.target) && !targets.contains(&source) {
                referrers.entry(source).or_default().push(r.id);
            }
        }
        self.write_order(&order)?;
        self.sync_sections(None)?;
        for p in &targets {
            self.delete(p)?;
        }
        for (source, ids) in referrers {
            self.drop_uses(&source, &ids)?;
            self.unrelate(&source, &ids)?;
        }
        // A round per level: a chart, then its workbook.
        for _ in 0..20 {
            candidates.retain(|r| !r.external && self.has(&r.target) && !matches!(r.short(), "slide" | "slideLayout" | "slideMaster" | "theme" | "notesMaster" | "notesSlide" | "commentAuthors" | "authors"));
            if candidates.is_empty() {
                break;
            }
            let used = self.used()?;
            let (kept, mut gone): (Vec<Relation>, Vec<Relation>) = std::mem::take(&mut candidates).into_iter().partition(|r| used.contains(&r.target));
            candidates = kept;
            if gone.is_empty() {
                break;
            }
            gone.sort_by(|a, b| a.target.cmp(&b.target));
            gone.dedup_by(|a, b| a.target == b.target);
            for r in gone {
                candidates.extend(self.relations(&r.target)?);
                self.delete(&r.target)?;
            }
        }
        Ok(())
    }

    /// Copy a part with what belongs to it alone. `copies` maps old names to new ones.
    fn copy_part(&mut self, part: &str, copies: &mut HashMap<String, String>) -> Result<String, String> {
        if let Some(new) = copies.get(part) {
            return Ok(new.clone());
        }
        if copies.len() > 100 {
            return Err("This slide has too many parts to copy.".into());
        }
        let (stem, ext) = part.rsplit_once('.').unwrap_or((part, "bin"));
        let new = self.new_name(stem.trim_end_matches(|c: char| c.is_ascii_digit()), ext);
        let data = self.bytes(part)?;
        self.set_bytes(&new, data)?;
        if let Some(kind) = self.content_type(part)? {
            if self.content_type(&new)?.as_ref() != Some(&kind) {
                self.set_type(&new, &kind)?;
            }
        }
        copies.insert(part.into(), new.clone());
        let relations = self.relations(part)?;
        if relations.is_empty() {
            return Ok(new);
        }
        let (text, root) = self.xml(&rels_name(part))?;
        let mut changes = Splices::new();
        let mut comments = Vec::new();
        for node in root.all("Relationship") {
            let Some(r) = relations.iter().find(|r| Some(r.id.as_str()) == node.attr("Id")) else { continue };
            if r.short().to_ascii_lowercase().contains("comment") {
                comments.push(r.id.clone());
                changes.push((node.start..node.end, String::new()));
                continue;
            }
            let shared = matches!(r.short(), "slide" | "slideLayout" | "slideMaster" | "notesMaster" | "theme" | "image" | "media" | "audio" | "video" | "hyperlink" | "font");
            if r.external || shared || !self.has(&r.target) {
                continue;
            }
            let target = self.copy_part(&r.target, copies)?;
            let new_rel = format!("<{} Id=\"{}\" Type=\"{}\" Target=\"{}\"/>", node.name, xml(&r.id), xml(&r.kind), xml(&relative(&new, &target)));
            changes.push((node.start..node.end, new_rel));
        }
        self.set(&rels_name(&new), apply(&text, changes))?;
        if !comments.is_empty() {
            self.drop_uses(&new, &comments)?;
        }
        Ok(new)
    }

    fn duplicate(&mut self, n: usize) -> Result<(), String> {
        let (_, part) = self.slide(n)?;
        let mut copies = HashMap::new();
        let new = self.copy_part(&part, &mut copies)?;
        // The notes slide leads back to its slide: to the copy, not the original.
        if let Some(notes) = self.related(&new, "notesSlide")? {
            let back = self.relations(&notes)?.into_iter().find(|r| r.short() == "slide");
            if let Some(back) = back {
                let (_, root) = self.xml(&rels_name(&notes))?;
                let changed = root
                    .all("Relationship")
                    .find(|r| r.attr("Id") == Some(&back.id))
                    .map(|r| (r.start..r.end, format!("<{} Id=\"{}\" Type=\"{}\" Target=\"{}\"/>", r.name, xml(&back.id), xml(&back.kind), xml(&relative(&notes, &new)))));
                self.splice(&rels_name(&notes), changed.into_iter().collect())?;
            }
        }
        // Two slides must not share the number that tracks a slide's history.
        let (text, root) = self.xml(&new)?;
        let mut changes = Splices::new();
        root.walk(&mut |node| {
            if let Some(old) = node.attr("val").filter(|_| node.is("creationId")) {
                let val = uuid::Uuid::new_v4().as_fields().0;
                changes.push((node.start..node.open_end, text[node.start..node.open_end].replacen(&format!("val=\"{old}\""), &format!("val=\"{val}\""), 1)));
            }
        });
        self.splice(&new, changes)?;
        self.insert(n, &[new])
    }

    // -------------------------------------------------------------- shapes and text

    fn set_text(&mut self, part: &str, shape: &str, text: &str) -> Result<(), String> {
        let (source, root) = self.xml(part)?;
        let tree = root.path(&["cSld", "spTree"]).ok_or(DAMAGED)?;
        let mut found = Vec::new();
        shapes(tree, true, &mut found);
        let ids = shape_ids(&found);
        let fallback = format!("{shape}#fallback");
        let hits: Vec<&Node> = found.iter().zip(&ids).filter(|(_, id)| id.as_str() == shape || **id == fallback).map(|s| *s.0).collect();
        if hits.is_empty() {
            return Err(format!("There is no shape “{shape}” on this slide. read_slides lists the ids."));
        }
        let mut changes = Splices::new();
        for sp in hits {
            if !sp.is("sp") {
                return Err(format!("Shape “{shape}” is of the kind “{}”, which has no text to set here. Text in tables can be changed with edit_document.", shape_kind(sp)));
            }
            changes.push(text_change(&source, &root, sp, text));
        }
        self.splice(part, changes)
    }

    fn set_notes(&mut self, n: usize, text: &str) -> Result<(), String> {
        let (_, part) = self.slide(n)?;
        if let Some(notes) = self.related(&part, "notesSlide")? {
            let (source, root) = self.xml(&notes)?;
            let tree = root.path(&["cSld", "spTree"]).ok_or(DAMAGED)?;
            let change = match notes_body(tree) {
                Some(sp) => text_change(&source, &root, sp, text),
                None if text.is_empty() => return Ok(()),
                None => add_shape(&source, &root, tree, &notes_shape(next_id(tree), "1", text)),
            };
            return self.splice(&notes, vec![change]);
        }
        if text.is_empty() {
            return Ok(());
        }
        let master = self.notes_master()?;
        let (_, root) = self.xml(&master)?;
        let idx = root.path(&["cSld", "spTree"]).and_then(notes_body).and_then(ph_of).and_then(|p| p.attr("idx")).unwrap_or("1").to_string();
        let notes = self.new_name("ppt/notesSlides/notesSlide", "xml");
        let ns = format!("xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\"");
        let image = "<p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Slide Image 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\" noRot=\"1\" noChangeAspect=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"sldImg\"/></p:nvPr></p:nvSpPr><p:spPr/></p:sp>";
        let body = notes_shape(3, &idx, text);
        let slide = format!("{XML_HEAD}<p:notes {ns}><p:cSld><p:spTree>{EMPTY_GROUP}{image}{body}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:notes>");
        self.new_part(&notes, &format!("{CT}presentationml.notesSlide+xml"), slide)?;
        self.relate(&notes, &relation_type("notesMaster"), &master, false)?;
        self.relate(&notes, &relation_type("slide"), &part, false)?;
        self.relate(&part, &relation_type("notesSlide"), &notes, false)?;
        Ok(())
    }

    /// The notes master, made with a theme of its own if the deck has none.
    fn notes_master(&mut self) -> Result<String, String> {
        if let Some(m) = self.related("ppt/presentation.xml", "notesMaster")? {
            return Ok(m);
        }
        let theme = self.new_name("ppt/theme/theme", "xml");
        let old = match self.related("ppt/presentation.xml", "slideMaster")? {
            Some(m) => self.related(&m, "theme")?,
            None => None,
        };
        let data = match old {
            Some(t) => Some(self.text(&t)?.to_string()),
            None => None,
        };
        // Pictures that the deck's theme uses would need relationships of their own.
        let data = data.filter(|d| !d.contains(":embed=")).unwrap_or_else(pptx_theme);
        self.new_part(&theme, &format!("{CT}theme+xml"), data)?;
        let master = self.new_name("ppt/notesMasters/notesMaster", "xml");
        let ns = format!("xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\"");
        let image = "<p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Slide Image Placeholder 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\" noRot=\"1\" noChangeAspect=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"sldImg\" idx=\"2\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"685800\" y=\"1143000\"/><a:ext cx=\"5486400\" cy=\"3086100\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr></p:sp>";
        let body = placeholder(3, "Notes Placeholder 2", "type=\"body\" sz=\"quarter\" idx=\"1\"", [54.0, 346.0, 432.0, 284.0], "<a:bodyPr/><a:lstStyle/>", "Notes");
        let map = "bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" hlink=\"hlink\" folHlink=\"folHlink\"";
        let text = format!("{XML_HEAD}<p:notesMaster {ns}><p:cSld><p:spTree>{EMPTY_GROUP}{image}{body}</p:spTree></p:cSld><p:clrMap {map}/><p:notesStyle><a:lvl1pPr><a:defRPr sz=\"1200\"><a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mn-lt\"/></a:defRPr></a:lvl1pPr></p:notesStyle></p:notesMaster>");
        self.new_part(&master, &format!("{CT}presentationml.notesMaster+xml"), text)?;
        self.relate(&master, &relation_type("theme"), &theme, false)?;
        let rid = self.relate("ppt/presentation.xml", &relation_type("notesMaster"), &master, false)?;
        let (_, root) = self.xml("ppt/presentation.xml")?;
        let p = root.prefix();
        let r = prefix_of(&root, NS_R, "r:");
        let list = format!("<{p}notesMasterIdLst><{p}notesMasterId {r}id=\"{rid}\"/></{p}notesMasterIdLst>");
        let change = match (root.kid("notesMasterIdLst"), root.kid("sldMasterIdLst")) {
            (Some(l), _) => (l.start..l.end, list),
            (None, Some(m)) => (m.end..m.end, list),
            _ => return Err(DAMAGED.into()),
        };
        self.splice("ppt/presentation.xml", vec![change])?;
        Ok(master)
    }

    // -------------------------------------------------------------- new content

    /// All layouts, master by master.
    fn layouts(&mut self) -> Result<Vec<Layout>, String> {
        let (_, root) = self.xml("ppt/presentation.xml")?;
        let mut out: Vec<Layout> = Vec::new();
        for m in root.kid("sldMasterIdLst").into_iter().flat_map(|l| l.all("sldMasterId")).take(50) {
            let Some(id) = m.rel("id") else { continue };
            let Some(master) = self.target("ppt/presentation.xml", id)? else { continue };
            let (_, mroot) = self.xml(&master)?;
            for l in mroot.kid("sldLayoutIdLst").into_iter().flat_map(|l| l.all("sldLayoutId")) {
                let Some(id) = l.rel("id") else { continue };
                let Some(part) = self.target(&master, id)? else { continue };
                if !self.has(&part) || out.len() >= 500 {
                    continue;
                }
                let (_, lroot) = self.xml(&part)?;
                let c = lroot.kid("cSld");
                let mut found = Vec::new();
                if let Some(tree) = c.and_then(|c| c.kid("spTree")) {
                    shapes(tree, false, &mut found);
                }
                out.push(Layout {
                    name: c.and_then(|c| c.attr("name")).unwrap_or("").to_string(),
                    kind: lroot.attr("type").unwrap_or("").to_string(),
                    master: master.clone(),
                    placeholders: found.into_iter().filter_map(|s| ph_of(s).map(|ph| Placeholder { kind: ph.attr("type").map(String::from), idx: ph.attr("idx").map(String::from), frame: frame_of(s) })).collect(),
                    part,
                });
            }
        }
        Ok(out)
    }

    /// Where the text of a new slide goes, in EMU.
    fn body_area(&mut self, layout: &Layout) -> Result<[f64; 4], String> {
        let (w, h) = self.size()?;
        let mut frame = layout.body().and_then(|p| p.frame);
        if frame.is_none() {
            let (_, root) = self.xml(&layout.master)?;
            let mut found = Vec::new();
            if let Some(tree) = root.path(&["cSld", "spTree"]) {
                shapes(tree, false, &mut found);
            }
            frame = found.into_iter().find(|s| ph_of(s).is_some_and(|p| matches!(p.attr("type"), Some("body" | "obj")))).and_then(frame_of);
        }
        let inside = |f: &[f64; 4]| f[0] >= 0.0 && f[1] >= 0.0 && f[2] >= w * 0.3 && f[3] >= h * 0.3 && f[0] + f[2] <= w * 1.001 && f[1] + f[3] <= h * 1.001;
        Ok(frame.filter(inside).unwrap_or([w * 0.05, h * 0.23, w * 0.9, h * 0.7]))
    }

    fn add_slides(&mut self, markdown: &str, position: Option<usize>, images: Images) -> Result<(), String> {
        let list = self.slides()?;
        let at = match position {
            None => list.len(),
            Some(p) if p >= 1 && p <= list.len() + 1 => p - 1,
            Some(p) => return Err(format!("There is no position {p}: give 1 to {}.", list.len() + 1)),
        };
        let doc = parse(markdown)?;
        if !matches!(doc.blocks.first(), Some(Block::Heading(1 | 2, _))) {
            return Err("The Markdown has to start with a # or ## heading: each one starts a slide.".into());
        }
        let layouts = self.layouts()?;
        // Prefer the master of the slide before.
        let near = match list.get(at.saturating_sub(1)) {
            Some(s) => self.related(&s.1, "slideLayout")?,
            None => None,
        };
        let master = near.and_then(|n| layouts.iter().find(|l| l.part == n)).map(|l| l.master.clone());
        let mut ordered: Vec<&Layout> = layouts.iter().collect();
        ordered.sort_by_key(|l| Some(&l.master) != master.as_ref());
        let pick = |kind: &str, name: &str, fits: &dyn Fn(&Layout) -> bool| {
            ordered.iter().find(|l| l.kind == kind).or_else(|| ordered.iter().find(|l| l.name.eq_ignore_ascii_case(name))).or_else(|| ordered.iter().find(|l| fits(l))).copied()
        };
        let content = pick("obj", "Title and Content", &|l| l.has(&["title", "ctrTitle"]) && l.body().is_some())
            .or_else(|| ordered.first().copied())
            .ok_or("The presentation has no slide layouts.")?;
        let cover = pick("title", "Title Slide", &|l| l.has(&["ctrTitle"]) && l.has(&["subTitle"])).unwrap_or(content);
        let only = pick("titleOnly", "Title Only", &|l| l.has(&["title"]) && l.body().is_none()).unwrap_or(content);

        // The generator lays out in points in any area. Its text sizes suit slides of 720 to 960
        // points: on smaller and larger ones everything is scaled.
        let area = self.body_area(content)?;
        let width = self.size()?.0 / EMU_PER_PT;
        let scale = if width < 720.0 { width / 720.0 } else { (width / 960.0).max(1.0) };
        let frame = area.map(|v| v / EMU_PER_PT / scale);
        let mut pics = Pictures::new(images, &["png", "jpeg", "gif", "bmp"]);
        let made = slides("", &doc, &mut pics, frame, at == 0);
        if list.len() + made.len() > MAX_SLIDES {
            return Err(format!("A presentation can have up to {MAX_SLIDES} slides here."));
        }
        let mut media = Vec::new();
        for p in &pics.list {
            let name = self.new_name("ppt/media/image", p.ext);
            self.default_type(p.ext)?;
            self.set_bytes(&name, p.bytes.clone())?;
            media.push(name);
        }
        let table_style = self.table_style()?;
        let mut parts = Vec::new();
        for s in &made {
            let layout = if s.title_slide { cover } else if s.pieces.iter().any(|p| matches!(p.2, Piece::Line(_))) { content } else { only };
            let mut rels = Rels::default();
            rels.add("slideLayout", "layout", false);
            let mut x = slide_xml(s, &pics, &mut rels, frame);
            if (scale - 1.0).abs() > 0.001 {
                x = scaled(&x, scale);
            }
            x = use_table_style(&x, &table_style);
            if x.contains("<a:tbl>") {
                self.need_table_styles(&table_style)?;
            }
            if !self.has_title_style(&layout.master)? {
                x = size_title(&x);
            }
            x = use_placeholders(&x, layout);
            let part = self.new_name("ppt/slides/slide", "xml");
            self.new_part(&part, &format!("{CT}presentationml.slide+xml"), x)?;
            // The same ids as `rels` gave out: they count from 1 in this order.
            for (kind, target, external) in &rels.list {
                let target = match kind.as_str() {
                    "slideLayout" => layout.part.clone(),
                    "image" => {
                        let n: usize = target.rsplit_once("image").and_then(|t| t.1.split('.').next()?.parse().ok()).ok_or(DAMAGED)?;
                        media[n - 1].clone()
                    }
                    _ => target.clone(),
                };
                self.relate(&part, &relation_type(kind), &target, *external)?;
            }
            parts.push(part);
        }
        self.insert(at, &parts)
    }

    fn table_style(&mut self) -> Result<String, String> {
        let def = match self.related("ppt/presentation.xml", "tableStyles")? {
            Some(p) => self.xml(&p)?.1.attr("def").map(String::from),
            None => None,
        };
        // “No Style, No Grid” as the default would give a table without any lines.
        Ok(def.filter(|d| d.len() == 38 && d.starts_with('{') && d != "{2D5ABB26-0587-4C30-8999-92F81FD0307C}" && d.bytes().all(|b| b.is_ascii_hexdigit() || b"{-}".contains(&b))).unwrap_or_else(|| TABLE_STYLE.into()))
    }

    /// PowerPoint knows its built-in styles by their ids, LibreOffice only with this part.
    fn need_table_styles(&mut self, style: &str) -> Result<(), String> {
        if self.related("ppt/presentation.xml", "tableStyles")?.is_some() {
            return Ok(());
        }
        let part = self.new_name("ppt/tableStyles", "xml");
        self.new_part(&part, &format!("{CT}presentationml.tableStyles+xml"), format!("{XML_HEAD}<a:tblStyleLst xmlns:a=\"{NS_A}\" def=\"{style}\"/>"))?;
        self.relate("ppt/presentation.xml", &relation_type("tableStyles"), &part, false)?;
        Ok(())
    }

    /// LibreOffice writes masters without text styles, and formats every run instead.
    fn has_title_style(&mut self, master: &str) -> Result<bool, String> {
        Ok(self.xml(master)?.1.path(&["txStyles", "titleStyle"]).is_some())
    }

    fn add_image(&mut self, n: usize, src: &str, wanted: [Option<f64>; 4], alt: Option<&str>, images: Images) -> Result<(), String> {
        let (_, part) = self.slide(n)?;
        if wanted.iter().flatten().any(|v| !(0.0..=100.0).contains(v)) {
            return Err("x, y, width and height are percent of the slide, from 0 to 100.".into());
        }
        let mut pics = Pictures::new(images, &["png", "jpeg", "gif", "bmp"]);
        let at = pics.get(src).ok_or_else(|| format!("“{src}” can't be put in: it has to be a PNG, JPEG, GIF or BMP image of up to 20 MB in an open library, named by its path from the presentation's folder (or from the top, starting with /)."))?;
        let pic = &pics.list[at];
        let (sw, sh) = self.size()?;
        let [x, y, w, h] = wanted;
        let (x, y, w, h) = (x.map(|v| v * sw / 100.0), y.map(|v| v * sh / 100.0), w.map(|v| v * sw / 100.0), h.map(|v| v * sh / 100.0));
        let aspect = pic.h as f64 / pic.w as f64;
        let (w, h) = match (w, h) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w * aspect),
            (None, Some(h)) => (h / aspect, h),
            (None, None) => {
                let room = (x.map_or(sw * 0.9, |x| sw - x), y.map_or(sh * 0.8, |y| sh - y));
                fit_size(pic, EMU_PER_PX, room.0, room.1)
            }
        };
        let (x, y) = (x.unwrap_or((sw - w) / 2.0), y.unwrap_or((sh - h) / 2.0));
        if !(w >= 1.0 && h >= 1.0 && x >= -1.0 && y >= -1.0 && x + w <= sw * 1.001 && y + h <= sh * 1.001) {
            return Err("The image would not lie inside the slide. Give a smaller width or height, or another place.".into());
        }
        let media = self.new_name("ppt/media/image", pic.ext);
        self.default_type(pic.ext)?;
        self.set_bytes(&media, pic.bytes.clone())?;
        let rid = self.relate(&part, &relation_type("image"), &media, false)?;
        let (source, root) = self.xml(&part)?;
        let tree = root.path(&["cSld", "spTree"]).ok_or(DAMAGED)?;
        let id = next_id(tree);
        let pos = |v: f64| v.round().max(0.0) as i64;
        let shape = format!(
            "<p:pic><p:nvPicPr><p:cNvPr id=\"{id}\" name=\"Picture {id}\" descr=\"{}\"/><p:cNvPicPr><a:picLocks noChangeAspect=\"1\"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed=\"{rid}\"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x=\"{}\" y=\"{}\"/><a:ext cx=\"{}\" cy=\"{}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr></p:pic>",
            xml(&clean(alt.unwrap_or(""))),
            pos(x),
            pos(y),
            pos(w).max(1),
            pos(h).max(1)
        );
        let change = add_shape(&source, &root, tree, &shape);
        self.splice(&part, vec![change])
    }

    // -------------------------------------------------------------- saving

    fn titles(&mut self) -> Result<Vec<String>, String> {
        let mut titles = Vec::new();
        for (_, part) in self.slides()? {
            let (text, root) = self.xml(&part)?;
            titles.push(title_of(&text, &root));
        }
        Ok(titles)
    }

    /// Keep the counts and the list of titles in docProps/app.xml right.
    fn update_app(&mut self, before: usize) -> Result<(), String> {
        const APP: &str = "docProps/app.xml";
        if !self.has(APP) {
            return Ok(());
        }
        let list = self.slides()?;
        let (mut notes, mut hidden) = (0, 0);
        for (_, part) in &list {
            notes += usize::from(self.related(part, "notesSlide")?.is_some());
            let (_, root) = self.xml(part)?;
            hidden += usize::from(matches!(root.attr("show"), Some("0" | "false")));
        }
        let titles = self.titles()?;
        let (text, root) = self.xml(APP)?;
        let mut changes = Splices::new();
        for (name, count) in [("Slides", list.len()), ("Notes", notes), ("HiddenSlides", hidden)] {
            if let Some(n) = root.kid(name).filter(|n| !n.is_empty_tag()) {
                changes.push((n.open_end..n.close_start, count.to_string()));
            }
        }
        // PowerPoint also lists the slide titles, as the last group of “TitlesOfParts”.
        if let (Some(heading), Some(parts)) = (root.path(&["HeadingPairs", "vector"]), root.path(&["TitlesOfParts", "vector"])) {
            let variants: Vec<&Node> = heading.all("variant").collect();
            let inner = |n: &Node| n.kids.first().map_or("", |k| &text[k.open_end..k.close_start]);
            let last = variants.chunks_exact(2).last().filter(|p| inner(p[0]) == "Slide Titles" && inner(p[1]).parse() == Ok(before));
            let items = &parts.kids;
            if let (Some(pair), true) = (last, items.len() >= before && before > 0) {
                if let Some(count) = pair[1].kids.first() {
                    changes.push((count.open_end..count.close_start, list.len().to_string()));
                }
                let start = items[items.len() - before].start;
                let prefix = items[0].prefix();
                let new: String = titles.iter().map(|t| format!("<{prefix}lpstr>{}</{prefix}lpstr>", xml(t))).collect();
                changes.push((start..parts.close_start, new));
                let size = items.len() - before + list.len();
                let tag = &text[parts.start..parts.open_end];
                changes.push((parts.start..parts.open_end, tag.replacen(&format!("size=\"{}\"", items.len()), &format!("size=\"{size}\""), 1)));
            }
        }
        self.splice(APP, changes)
    }

    fn save(mut self, capacity: usize) -> Result<Vec<u8>, String> {
        let bad = |e: zip::result::ZipError| format!("The file could not be put together: {e}");
        let mut out = ZipWriter::new(Cursor::new(Vec::with_capacity(capacity)));
        let _ = out.set_raw_comment(self.zip.comment().into());
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (i, name) in self.names.iter().enumerate() {
            if self.deleted.contains(name) {
                continue;
            }
            let file = self.zip.by_index_raw(i).map_err(bad)?;
            match self.changed.get(name) {
                None => out.raw_copy_file(file).map_err(bad)?,
                Some(data) => {
                    let opts = file.last_modified().map_or(opts, |t| opts.last_modified_time(t));
                    drop(file);
                    out.start_file(name.as_str(), opts).map_err(bad)?;
                    out.write_all(data).map_err(|e| e.to_string())?;
                }
            }
        }
        for name in &self.added {
            out.start_file(name.as_str(), opts).map_err(bad)?;
            out.write_all(self.changed.get(name).map_or(&[][..], Vec::as_slice)).map_err(|e| e.to_string())?;
        }
        Ok(out.finish().map_err(bad)?.into_inner())
    }
}

struct Placeholder {
    kind: Option<String>,
    idx: Option<String>,
    frame: Option<[f64; 4]>,
}

struct Layout {
    part: String,
    name: String,
    kind: String,
    master: String,
    placeholders: Vec<Placeholder>,
}

impl Layout {
    fn find(&self, kinds: &[&str]) -> Option<&Placeholder> {
        self.placeholders.iter().find(|p| p.kind.as_deref().is_some_and(|k| kinds.contains(&k)))
    }
    fn has(&self, kinds: &[&str]) -> bool {
        self.find(kinds).is_some()
    }
    /// The content placeholder.
    fn body(&self) -> Option<&Placeholder> {
        self.placeholders.iter().find(|p| matches!(p.kind.as_deref(), None | Some("obj" | "body")) && p.idx.is_some())
    }
}

/// The shapes of a tree, those in groups too. With `fallback`, also the second form that
/// `AlternateContent` keeps for old programs.
fn shapes<'a>(tree: &'a Node, fallback: bool, out: &mut Vec<&'a Node>) {
    for n in &tree.kids {
        match local(&n.name) {
            "sp" | "pic" | "graphicFrame" | "cxnSp" => out.push(n),
            "grpSp" => shapes(n, fallback, out),
            "AlternateContent" => {
                let choice = n.kid("Choice");
                if let Some(c) = choice.or_else(|| n.kid("Fallback")) {
                    shapes(c, fallback, out);
                }
                if let (true, Some(_), Some(f)) = (fallback, choice, n.kid("Fallback")) {
                    shapes(f, fallback, out);
                }
            }
            _ => {}
        }
    }
}

/// `nvSpPr`, `nvPicPr` and the like.
fn non_visual(shape: &Node) -> Option<&Node> {
    shape.kids.iter().find(|k| local(&k.name).starts_with("nv"))
}

fn ph_of(shape: &Node) -> Option<&Node> {
    non_visual(shape)?.path(&["nvPr", "ph"])
}

fn shape_name<'a>(shape: &'a Node, attr: &str) -> &'a str {
    non_visual(shape).and_then(|n| n.kid("cNvPr")).and_then(|c| c.attr(attr)).unwrap_or("")
}

/// The ids of shapes as clients see them. A second one with the same number gets `#2`, or
/// `#fallback` when it is the old form of the first.
fn shape_ids(shapes: &[&Node]) -> Vec<String> {
    let mut seen: HashMap<&str, (usize, &str)> = HashMap::new();
    shapes
        .iter()
        .map(|s| {
            let (id, name) = (shape_name(s, "id"), shape_name(s, "name"));
            let entry = seen.entry(id).or_insert((0, name));
            entry.0 += 1;
            match entry.0 {
                1 => id.to_string(),
                _ if entry.1 == name => format!("{id}#fallback"),
                n => format!("{id}#{n}"),
            }
        })
        .collect()
}

fn shape_kind(s: &Node) -> &'static str {
    match local(&s.name) {
        "pic" => "image",
        "graphicFrame" if s.path(&["graphic", "graphicData", "tbl"]).is_some() => "table",
        "sp" if ph_of(s).is_some_and(|p| matches!(p.attr("type"), Some("title" | "ctrTitle"))) => "title",
        "sp" if s.kid("txBody").is_some() => "text",
        _ => "other",
    }
}

fn frame_of(shape: &Node) -> Option<[f64; 4]> {
    let x = shape.path(&["spPr", "xfrm"]).or_else(|| shape.kid("xfrm"))?;
    let num = |n: &str, a: &str| x.kid(n)?.attr(a)?.parse::<f64>().ok().filter(|v| v.abs() <= 1.0e9);
    Some([num("off", "x")?, num("off", "y")?, num("ext", "cx")?, num("ext", "cy")?])
}

/// The text of a `txBody`: one line per paragraph and line break.
fn body_text(xml: &str, body: &Node) -> String {
    let mut lines = Vec::new();
    for p in body.all("p") {
        let mut line = String::new();
        for r in &p.kids {
            match local(&r.name) {
                "r" | "fld" => {
                    if let Some(t) = r.kid("t") {
                        let raw = &xml[t.open_end..t.close_start];
                        line.push_str(&quick_xml::escape::unescape(raw).map(|t| t.into_owned()).unwrap_or_else(|_| raw.into()));
                    }
                }
                "br" => line.push('\n'),
                _ => {}
            }
        }
        lines.push(line);
    }
    lines.join("\n").trim_end_matches('\n').to_string()
}

fn shape_text(xml: &str, s: &Node) -> String {
    if let Some(table) = s.path(&["graphic", "graphicData", "tbl"]) {
        let rows: Vec<String> = table.all("tr").map(|r| r.all("tc").map(|c| c.kid("txBody").map_or(String::new(), |b| body_text(xml, b).replace(['\n', '\t'], " "))).collect::<Vec<_>>().join("\t")).collect();
        return rows.join("\n");
    }
    s.kid("txBody").map_or(String::new(), |b| body_text(xml, b))
}

fn title_of(xml: &str, root: &Node) -> String {
    let mut found = Vec::new();
    if let Some(tree) = root.path(&["cSld", "spTree"]) {
        shapes(tree, false, &mut found);
    }
    found.into_iter().find(|s| shape_kind(s) == "title").map_or(String::new(), |s| clean(&shape_text(xml, s)))
}

fn notes_body(tree: &Node) -> Option<&Node> {
    let mut found = Vec::new();
    shapes(tree, false, &mut found);
    found.into_iter().find(|s| s.is("sp") && ph_of(s).is_some_and(|p| p.attr("type") == Some("body")))
}

fn notes_shape(id: u64, idx: &str, text: &str) -> String {
    let paras: String = text.split('\n').map(|l| format!("<a:p><a:r><a:rPr lang=\"en-US\"/><a:t>{}</a:t></a:r></a:p>", xml(l))).collect();
    format!("<p:sp><p:nvSpPr><p:cNvPr id=\"{id}\" name=\"Notes Placeholder {id}\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"body\" idx=\"{}\"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>{paras}</p:txBody></p:sp>", xml(idx))
}

/// An id that no shape of the tree has.
fn next_id(tree: &Node) -> u64 {
    let mut ids = HashSet::new();
    tree.walk(&mut |n| {
        if n.is("cNvPr") {
            ids.extend(n.attr("id").and_then(|i| i.parse::<u64>().ok()));
        }
    });
    match ids.iter().max() {
        None => 2,
        Some(m) if *m < i32::MAX as u64 => m + 1,
        _ => (2..).find(|i| !ids.contains(i)).unwrap_or(2),
    }
}

/// Put a shape on top of the others: at the end of the tree, before its extensions.
fn add_shape(source: &str, root: &Node, tree: &Node, shape: &str) -> (Range<usize>, String) {
    let shape = in_prefixes(root, shape);
    match tree.kid("extLst") {
        Some(e) => (e.start..e.start, shape),
        None => append(source, tree, &shape),
    }
}

/// New paragraphs for the shape `sp`, one per line, formatted like its first paragraph and run.
fn text_change(source: &str, root: &Node, sp: &Node, text: &str) -> (Range<usize>, String) {
    let body = sp.kid("txBody");
    let first = body.and_then(|b| b.kid("p"));
    let a = first.map_or_else(|| prefix_of(root, NS_A, "a:"), |p| p.prefix().to_string());
    // Where the root doesn't declare DrawingML and no paragraph shows its prefix, declare it.
    let declare = if first.is_none() && !root.attrs.iter().any(|k| k.1 == NS_A) { format!(" xmlns:a=\"{NS_A}\"") } else { String::new() };
    let ppr = first.and_then(|p| p.kid("pPr")).map_or("", |n| &source[n.start..n.end]);
    let run = body.into_iter().flat_map(|b| b.all("p")).flat_map(|p| p.kids.iter()).find(|k| k.is("r") || k.is("fld"));
    let props = run.and_then(|r| r.kid("rPr")).or_else(|| first.and_then(|p| p.kid("endParaRPr")));
    // The same properties under another name, without links: not all of the new text is one.
    let rpr = |name: &str| {
        let Some(n) = props else { return String::new() };
        let mut cuts: Splices = n.kids.iter().filter(|k| k.is("hlinkClick") || k.is("hlinkMouseOver")).map(|k| (k.start - n.start..k.end - n.start, String::new())).collect();
        cuts.push((1..1 + n.name.len(), format!("{a}{name}")));
        if !n.is_empty_tag() {
            cuts.push((n.close_start - n.start..n.end - n.start, format!("</{a}{name}>")));
        }
        apply(&source[n.start..n.end], cuts)
    };
    let paragraphs: String = text
        .split('\n')
        .map(|line| match line.is_empty() {
            true => format!("<{a}p{declare}>{ppr}{}</{a}p>", rpr("endParaRPr")),
            false => format!("<{a}p{declare}>{ppr}<{a}r>{}<{a}t>{}</{a}t></{a}r></{a}p>", rpr("rPr"), xml(line)),
        })
        .collect();
    match body {
        Some(b) => {
            let all: Vec<&Node> = b.all("p").collect();
            match (all.first(), all.last()) {
                (Some(x), Some(y)) => (x.start..y.end, paragraphs),
                _ => append(source, b, &paragraphs),
            }
        }
        None => {
            let p = sp.prefix();
            let ns = if root.attrs.iter().any(|k| k.1 == NS_A) { String::new() } else { format!(" xmlns:a=\"{NS_A}\"") };
            let body = format!("<{p}txBody{ns}><{a}bodyPr/><{a}lstStyle/>{paragraphs}</{p}txBody>");
            match sp.kid("extLst") {
                Some(e) => (e.start..e.start, body),
                None => append(source, sp, &body),
            }
        }
    }
}

/// A size for a title that would otherwise be as small as any text. The title comes first.
fn size_title(x: &str) -> String {
    let (title, rest) = x.split_at(x.find("</p:sp>").unwrap_or(0));
    if title.contains(" sz=\"") {
        return x.to_string();
    }
    title.replace("<a:rPr", "<a:rPr sz=\"3200\"") + rest
}

/// Scale positions, font sizes and spacing of a generated slide.
fn scaled(xml: &str, scale: f64) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        let Some(end) = tag_end(rest, lt) else { break };
        out.push_str(&rest[..lt]);
        let mut tag = rest[lt..end].to_string();
        let attrs: &[&str] = match tag[1..].split([' ', '/', '>']).next().unwrap_or("") {
            "a:off" | "a:ext" => &["x", "y", "cx", "cy"],
            "a:gridCol" => &["w"],
            "a:tr" => &["h"],
            "a:pPr" => &["marL", "indent"],
            "a:spcPts" => &["val"],
            "a:rPr" | "a:endParaRPr" => &["sz"],
            _ => &[],
        };
        for a in attrs {
            let key = format!(" {a}=\"");
            let Some(at) = tag.find(&key).map(|i| i + key.len()) else { continue };
            let len = tag[at..].find('"').unwrap_or(0);
            if let Ok(v) = tag[at..at + len].parse::<f64>() {
                tag.replace_range(at..at + len, &((v * scale).round() as i64).to_string());
            }
        }
        out.push_str(&tag);
        rest = &rest[end..];
    }
    out + rest
}

/// Tables of added slides take the deck's table style, not fixed light colours.
fn use_table_style(xml: &str, style: &str) -> String {
    let mut out = xml.replace("<a:tblPr firstRow=\"1\"/>", &format!("<a:tblPr firstRow=\"1\" bandRow=\"1\"><a:tableStyleId>{style}</a:tableStyleId></a:tblPr>"));
    for side in ["lnL", "lnR", "lnT", "lnB"] {
        out = out.replace(&format!("<a:{side} w=\"9525\"><a:solidFill><a:srgbClr val=\"BFBFBF\"/></a:solidFill></a:{side}>"), "");
    }
    // Only cells have their fill right before the end of their properties.
    out.replace("<a:solidFill><a:srgbClr val=\"E7ECF5\"/></a:solidFill></a:tcPr>", "</a:tcPr>").replace("<a:noFill/></a:tcPr>", "</a:tcPr>")
}

/// Point the placeholders of a generated slide at those of the deck's layout.
fn use_placeholders(x: &str, layout: &Layout) -> String {
    let ph = |found: Option<&Placeholder>, fallback: &str| match found {
        Some(p) => {
            let kind = p.kind.as_ref().map(|k| format!(" type=\"{}\"", xml(k))).unwrap_or_default();
            let idx = p.idx.as_ref().map(|k| format!(" idx=\"{}\"", xml(k))).unwrap_or_default();
            format!("<p:ph{kind}{idx}/>")
        }
        None => fallback.to_string(),
    };
    let title = layout.find(&["title", "ctrTitle"]);
    let mut out = x.to_string();
    for generated in ["<p:ph type=\"title\"/>", "<p:ph type=\"ctrTitle\"/>"] {
        out = out.replace(generated, &ph(title, generated));
    }
    let sub = "<p:ph type=\"subTitle\" idx=\"1\"/>";
    out = out.replace(sub, &ph(layout.find(&["subTitle"]).or_else(|| layout.body()), sub));
    out.replace("<p:ph idx=\"1\"/>", &ph(layout.body(), "<p:ph idx=\"1\"/>"))
}

// ------------------------------------------------------------------ entry points

/// The slides of a deck, up to `count` of them from number `from`, and how many there are.
pub fn read(bytes: &[u8], from: usize, count: usize) -> Result<(DeckInfo, usize), String> {
    let mut deck = Deck::open(bytes)?;
    let list = deck.slides()?;
    let layouts = deck.layouts()?;
    let mut slides = Vec::new();
    for (n, (_, part)) in list.iter().enumerate().skip(from.saturating_sub(1)).take(count) {
        let (text, root) = deck.xml(part)?;
        let mut found = Vec::new();
        if let Some(tree) = root.path(&["cSld", "spTree"]) {
            shapes(tree, false, &mut found);
        }
        let ids = shape_ids(&found);
        let infos = found.iter().zip(ids).map(|(s, id)| ShapeInfo { id, name: shape_name(s, "name").to_string(), kind: shape_kind(s), text: shape_text(&text, s) }).collect();
        let layout = deck.related(part, "slideLayout")?;
        let layout = layout.and_then(|l| layouts.iter().find(|x| x.part == l)).map_or(String::new(), |l| l.name.clone());
        let mut notes = String::new();
        if let Some(p) = deck.related(part, "notesSlide")? {
            let (text, root) = deck.xml(&p)?;
            notes = root.path(&["cSld", "spTree"]).and_then(notes_body).map_or(String::new(), |s| shape_text(&text, s));
        }
        slides.push(SlideInfo { slide: n + 1, title: title_of(&text, &root), hidden: matches!(root.attr("show"), Some("0" | "false")), layout, shapes: infos, notes });
    }
    let mut names: Vec<String> = Vec::new();
    for l in layouts {
        if !l.name.is_empty() && !names.contains(&l.name) {
            names.push(l.name);
        }
    }
    Ok((DeckInfo { layouts: names, slides }, list.len()))
}

/// Make the changes one after another. Returns the new file and its number of slides.
pub fn edit(bytes: &[u8], changes: &[Change], images: Images) -> Result<(Vec<u8>, usize), String> {
    if changes.is_empty() || changes.len() > MAX_CHANGES {
        return Err(format!("Give between 1 and {MAX_CHANGES} changes."));
    }
    let mut deck = Deck::open(bytes)?;
    let (_, root) = deck.xml("ppt/presentation.xml")?;
    if root.attrs.iter().any(|a| a.1.starts_with("http://purl.oclc.org/ooxml/")) {
        return Err("This file is “Strict Open XML”, which can't be changed here. The user can save it as a normal .pptx.".into());
    }
    let before = deck.slides()?.len();
    for (i, change) in changes.iter().enumerate() {
        let (name, done) = match change {
            Change::Add { markdown, position } => ("add", match markdown.len() <= MAX_MARKDOWN {
                true => deck.add_slides(markdown, *position, images),
                false => Err("The Markdown is too long.".into()),
            }),
            Change::Delete { slide } => ("delete", deck.delete_slide(*slide)),
            Change::Move { slide, to } => ("move", deck.move_slide(*slide, *to)),
            Change::Duplicate { slide } => ("duplicate", deck.duplicate(*slide)),
            Change::SetText { slide, shape, text } => ("set_text", match text.len() <= MAX_TEXT {
                true => deck.slide(*slide).and_then(|s| deck.set_text(&s.1, shape, &text.replace("\r\n", "\n"))),
                false => Err("The text is too long.".into()),
            }),
            Change::SetNotes { slide, text } => ("set_notes", match text.len() <= MAX_TEXT {
                true => deck.set_notes(*slide, &text.replace("\r\n", "\n")),
                false => Err("The text is too long.".into()),
            }),
            Change::AddImage { slide, image, frame, alt } => ("add_image", deck.add_image(*slide, image, *frame, alt.as_deref(), images)),
        };
        done.map_err(|e| format!("Change {} ({name}): {e} Nothing was changed.", i + 1))?;
    }
    deck.update_app(before)?;
    let count = deck.slides()?.len();
    Ok((deck.save(bytes.len())?, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend(400u32.to_be_bytes());
        b.extend(200u32.to_be_bytes());
        b.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    fn images(src: &str) -> Option<Vec<u8>> {
        (src == "p.png").then(png)
    }

    fn entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
        (0..zip.len())
            .map(|i| {
                let mut f = zip.by_index(i).unwrap();
                let mut v = Vec::new();
                f.read_to_end(&mut v).unwrap();
                (f.name().unwrap().into_owned(), v)
            })
            .collect()
    }

    fn part(bytes: &[u8], name: &str) -> String {
        String::from_utf8(entries(bytes).into_iter().find(|e| e.0 == name).unwrap_or_else(|| panic!("no {name}")).1).unwrap()
    }

    fn has(bytes: &[u8], name: &str) -> bool {
        entries(bytes).iter().any(|e| e.0 == name)
    }

    /// XML that parses, a type for every part, no override without one, every relationship and
    /// every use of one leading somewhere, unique ids.
    fn check(bytes: &[u8]) {
        let mut deck = Deck::open(bytes).unwrap();
        let parts = deck.parts();
        let (_, types) = deck.xml("[Content_Types].xml").unwrap();
        for o in types.all("Override") {
            assert!(parts.contains(&o.attr("PartName").unwrap()[1..].to_string()), "override without part: {o:?}");
        }
        for name in &parts {
            assert!(deck.content_type(name).unwrap().is_some(), "{name} has no type");
            if !(name.ends_with(".xml") || name.ends_with(".rels")) {
                continue;
            }
            let (_, root) = deck.xml(name).unwrap_or_else(|e| panic!("{name}: {e}"));
            if name.ends_with(".rels") {
                let mut ids = HashSet::new();
                for r in root.all("Relationship") {
                    assert!(ids.insert(r.attr("Id").unwrap().to_string()), "{name}: id twice");
                }
                continue;
            }
            let rels = deck.relations(name).unwrap();
            for r in &rels {
                assert!(r.external || parts.contains(&r.target), "{name}: {} is missing", r.target);
            }
            let mut used = Vec::new();
            let mut shape_ids = Vec::new();
            root.walk(&mut |n| {
                used.extend(["id", "embed", "link"].iter().filter_map(|a| n.rel(a)).filter(|v| v.starts_with("rId")).map(String::from));
                if n.is("cNvPr") {
                    shape_ids.push(n.attr("id").unwrap().to_string());
                }
            });
            for id in used {
                assert!(rels.iter().any(|r| r.id == id), "{name}: {id} has no relationship");
            }
            assert_eq!(shape_ids.len(), shape_ids.iter().collect::<HashSet<_>>().len(), "{name}: shape ids");
        }
        let list = deck.slides().unwrap();
        assert_eq!(list.len(), list.iter().map(|s| s.0).collect::<HashSet<_>>().len());
        assert!(list.iter().all(|s| s.0 >= 256));
    }

    fn made(markdown: &str) -> Vec<u8> {
        pptx("T", markdown, &images).unwrap()
    }

    fn run(bytes: &[u8], changes: &[Change]) -> Vec<u8> {
        let (out, _) = edit(bytes, changes, &images).unwrap();
        check(&out);
        out
    }

    fn titles(bytes: &[u8]) -> Vec<String> {
        read(bytes, 1, 100).unwrap().0.slides.into_iter().map(|s| s.title).collect()
    }

    const THREE: &str = "# One\n\n## Two\n\n- point\n\n## Three\n\ntext\n";

    fn add(markdown: &str, position: Option<usize>) -> Change {
        Change::Add { markdown: markdown.into(), position }
    }

    /// A copy of `bytes` with some parts rewritten or added.
    fn patched(bytes: &[u8], parts: &[(&str, &dyn Fn(&str) -> String)]) -> Vec<u8> {
        let mut all = entries(bytes);
        for (name, change) in parts {
            match all.iter_mut().find(|e| e.0 == *name) {
                Some(e) => e.1 = change(std::str::from_utf8(&e.1).unwrap()).into_bytes(),
                None => all.push((name.to_string(), change("").into_bytes())),
            }
        }
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in all {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(&data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn typed(part: &str, kind: &str) -> String {
        format!("<Override PartName=\"/{part}\" ContentType=\"{kind}\"/></Types>")
    }

    #[test]
    fn every_change_keeps_the_package_whole() {
        let file = made(THREE);
        check(&file);
        let out = run(&file, &[
            add("## New\n\n- a\n  - b\n\n![x](p.png)\n\n| c | d |\n|--|--|\n| 1 | [l](https://example.org) |\n", Some(2)),
            Change::Duplicate { slide: 2 },
            Change::SetNotes { slide: 3, text: "note".into() },
            Change::Duplicate { slide: 3 },
            Change::Move { slide: 1, to: 6 },
            Change::AddImage { slide: 1, image: "p.png".into(), frame: [None; 4], alt: Some("a \"picture\" r:embed=\"".into()) },
            Change::Delete { slide: 2 },
        ]);
        assert_eq!(titles(&out), ["New", "New", "Two", "Three", "One"]);
        let info = read(&out, 1, 10).unwrap().0;
        assert_eq!(info.slides[1].notes, "note");
        assert_eq!(info.slides[0].layout, "Title and Content");
        assert!(part(&out, "ppt/presentation.xml").contains("notesMasterIdLst"));
        // Both notes slides lead back to their own slide.
        let mut deck = Deck::open(&out).unwrap();
        for (_, slide) in deck.slides().unwrap() {
            if let Some(notes) = deck.related(&slide, "notesSlide").unwrap() {
                assert_eq!(deck.related(&notes, "slide").unwrap(), Some(slide));
            }
        }
        // Added after the start: a heading with a short text is not a title slide.
        let out = run(&file, &[add("# Part two\n\nshort", None), add("# Cover\n\nby me", Some(1))]);
        let info = read(&out, 1, 10).unwrap().0;
        assert_eq!(info.slides[0].layout, "Title Slide");
        assert_eq!(info.slides[4].layout, "Title and Content");
    }

    #[test]
    fn what_is_not_changed_stays_byte_for_byte() {
        let file = made(THREE);
        let raw = |b: &[u8]| {
            let mut zip = ZipArchive::new(Cursor::new(b.to_vec())).unwrap();
            (0..zip.len())
                .map(|i| {
                    let mut f = zip.by_index_raw(i).unwrap();
                    let mut v = Vec::new();
                    f.read_to_end(&mut v).unwrap();
                    (f.name().unwrap().into_owned(), v)
                })
                .collect::<Vec<_>>()
        };
        let out = run(&file, &[Change::SetText { slide: 2, shape: "2".into(), text: "Zwei".into() }]);
        for (a, b) in raw(&file).iter().zip(&raw(&out)) {
            assert_eq!(a.0, b.0);
            assert_eq!(a.1 == b.1, a.0 != "ppt/slides/slide2.xml", "{}", a.0);
        }
        assert_eq!(part(&out, "ppt/slides/slide2.xml"), part(&file, "ppt/slides/slide2.xml").replace(">Two<", ">Zwei<"));
    }

    #[test]
    fn set_text_keeps_the_first_formatting() {
        let body = "<p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:pPr lvl=\"1\"/><a:r><a:rPr b=\"1\"><a:hlinkClick r:id=\"rId9\"/><a:latin typeface=\"X\"/></a:rPr><a:t>old</a:t></a:r><a:r><a:rPr i=\"1\"/><a:t>more</a:t></a:r></a:p><a:p><a:r><a:t>gone</a:t></a:r></a:p></p:txBody>";
        let file = patched(&made("## T\n"), &[("ppt/slides/slide1.xml", &|x| x.replace("</p:spTree>", &format!("<p:sp><p:nvSpPr><p:cNvPr id=\"9\" name=\"b\"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/>{body}</p:sp><p:sp><p:nvSpPr><p:cNvPr id=\"10\" name=\"empty\"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/></p:sp></p:spTree>")))]);
        let set = |shape: &str, text: &str| Change::SetText { slide: 1, shape: shape.into(), text: text.into() };
        let (out, _) = edit(&file, &[set("9", "a\n\nb"), set("10", "filled")], &images).unwrap();
        let x = part(&out, "ppt/slides/slide1.xml");
        let p = "<a:p><a:pPr lvl=\"1\"/>";
        let rpr = "<a:rPr b=\"1\"><a:latin typeface=\"X\"/></a:rPr>";
        assert!(x.contains(&format!("<a:lstStyle/>{p}<a:r>{rpr}<a:t>a</a:t></a:r></a:p>{p}<a:endParaRPr b=\"1\"><a:latin typeface=\"X\"/></a:endParaRPr></a:p>{p}<a:r>{rpr}<a:t>b</a:t></a:r></a:p></p:txBody>")), "{x}");
        assert!(x.contains("<a:t>filled</a:t>"));
        tree(&x).unwrap();
    }

    #[test]
    fn other_prefixes_sections_shows_and_links() {
        const SECTIONS: &str = "<p:custShowLst><p:custShow name=\"s\" id=\"0\"><p:sldLst><p:sld r:id=\"rId3\"/><p:sld r:id=\"rId4\"/></p:sldLst></p:custShow></p:custShowLst><p:extLst><p:ext uri=\"{521415D9-36F7-43E2-AB2F-B90AF26B5E84}\"><p14:sectionLst xmlns:p14=\"http://schemas.microsoft.com/office/powerpoint/2010/main\"><p14:section name=\"A\" id=\"{1}\"><p14:sldIdLst><p14:sldId id=\"256\"/><p14:sldId id=\"257\"/></p14:sldIdLst></p14:section><p14:section name=\"B\" id=\"{2}\"><p14:sldIdLst><p14:sldId id=\"258\"/></p14:sldIdLst></p14:section></p14:sectionLst></p:ext></p:extLst></p:presentation>";
        let file = patched(&made(THREE), &[
            ("ppt/presentation.xml", &|x| x.replace("</p:presentation>", SECTIONS)),
            // Slide 1 jumps to slide 2.
            ("ppt/slides/slide1.xml", &|x| x.replacen("<a:r><a:rPr/>", "<a:r><a:rPr><a:hlinkClick r:id=\"rId7\" action=\"ppaction://hlinksldjump\"/></a:rPr>", 1)),
            ("ppt/slides/_rels/slide1.xml.rels", &|x| x.replace("</Relationships>", &format!("<Relationship Id=\"rId7\" Type=\"{NS_R}/slide\" Target=\"slide2.xml\"/></Relationships>"))),
        ]);
        let out = run(&file, &[Change::Delete { slide: 2 }]);
        let pres = part(&out, "ppt/presentation.xml");
        assert!(!pres.contains("id=\"257\"") && !pres.contains("<p:sld r:id=\"rId3\"/>") && pres.contains("<p:sld r:id=\"rId4\"/>"), "{pres}");
        assert!(!part(&out, "ppt/slides/slide1.xml").contains("hlinkClick"));
        let out = run(&file, &[Change::Move { slide: 3, to: 2 }, add("## x", Some(4)), Change::Duplicate { slide: 1 }]);
        let pres = part(&out, "ppt/presentation.xml");
        let sections: Vec<Vec<&str>> = pres.split("</p14:section>").take(2).map(|s| s.split("<p14:sldId id=\"").skip(1).map(|i| &i[..3]).collect()).collect();
        assert_eq!(sections, [vec!["256", "260", "258", "257", "259"], vec![]], "{pres}");

        // Every part with other prefixes.
        let renamed: Vec<(String, Vec<u8>)> = entries(&made(THREE))
            .into_iter()
            .map(|(n, d)| {
                let d = match n.starts_with("ppt/") && n.ends_with(".xml") {
                    true => String::from_utf8(d).unwrap().replace("<p:", "<q:").replace("</p:", "</q:").replace("xmlns:p=", "xmlns:q=").replace("<a:", "<d:").replace("</a:", "</d:").replace("xmlns:a=", "xmlns:d=").replace("r:id=", "s:id=").replace("xmlns:r=", "xmlns:s=").into_bytes(),
                    false => d,
                };
                (n, d)
            })
            .collect();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (n, d) in renamed {
            zip.start_file(n, SimpleFileOptions::default()).unwrap();
            zip.write_all(&d).unwrap();
        }
        let file = zip.finish().unwrap().into_inner();
        let out = run(&file, &[
            Change::SetText { slide: 2, shape: "2".into(), text: "Deux".into() },
            Change::AddImage { slide: 2, image: "p.png".into(), frame: [Some(10.0), Some(10.0), Some(20.0), None], alt: None },
            Change::SetNotes { slide: 2, text: "n".into() },
            Change::SetNotes { slide: 2, text: "m".into() },
            add("## Quatre", None),
            Change::Delete { slide: 1 },
        ]);
        assert_eq!(titles(&out), ["Deux", "Three", "Quatre"]);
        let x = part(&out, "ppt/slides/slide2.xml");
        assert!(x.contains("<q:pic>") && x.contains("<d:blip s:embed=\""), "{x}");
        assert_eq!(read(&out, 1, 1).unwrap().0.slides[0].notes, "m");
    }

    #[test]
    fn a_copy_gets_its_own_chart_and_no_comments() {
        let rel = |id: &str, kind: &str, target: &str| format!("<Relationship Id=\"{id}\" Type=\"{NS_R}/{kind}\" Target=\"{target}\"/></Relationships>");
        let chart = "application/vnd.openxmlformats-officedocument.drawingml.chart+xml";
        let file = patched(&made(THREE), &[
            ("ppt/slides/slide2.xml", &|x| x.replace("</p:spTree>", &format!("<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id=\"8\" name=\"Chart\"/></p:nvGraphicFramePr><a:graphic><a:graphicData><c:chart xmlns:c=\"c\" r:id=\"rId8\"/></a:graphicData></a:graphic></p:graphicFrame></p:spTree>")).replace("</p:sld>", "<p:extLst><p:ext uri=\"u\"><p188:commentRel xmlns:p188=\"m\" r:id=\"rId9\"/></p:ext></p:extLst></p:sld>")),
            ("ppt/slides/_rels/slide2.xml.rels", &|x| x.replace("</Relationships>", &rel("rId8", "chart", "../charts/chart1.xml")).replace("</Relationships>", &rel("rId9", "comments", "../comments/comment1.xml"))),
            ("ppt/charts/chart1.xml", &|_| "<c/>".into()),
            ("ppt/charts/_rels/chart1.xml.rels", &|_| format!("<Relationships xmlns=\"{NS_REL}\">{}", rel("rId1", "package", "../embeddings/book1.xlsx"))),
            ("ppt/embeddings/book1.xlsx", &|_| "book".into()),
            ("ppt/comments/comment1.xml", &|_| "<c/>".into()),
            ("[Content_Types].xml", &|x| x.replace("</Types>", &typed("ppt/charts/chart1.xml", chart)).replace("</Types>", &typed("ppt/comments/comment1.xml", "c/c")).replace("</Types>", "<Default Extension=\"xlsx\" ContentType=\"x/x\"/></Types>")),
        ]);
        check(&file);
        let out = run(&file, &[Change::Duplicate { slide: 2 }]);
        assert!(has(&out, "ppt/charts/chart2.xml") && has(&out, "ppt/embeddings/book2.xlsx") && !has(&out, "ppt/comments/comment2.xml"));
        assert!(part(&out, "ppt/charts/_rels/chart2.xml.rels").contains("../embeddings/book2.xlsx"));
        assert!(part(&out, "[Content_Types].xml").contains("/ppt/charts/chart2.xml"));
        let copy = part(&out, "ppt/slides/slide4.xml");
        assert!(!copy.contains("commentRel") && !copy.contains("extLst"), "{copy}");
        // Deleting one leaves the other's chart; deleting both takes all of it.
        let out = run(&out, &[Change::Delete { slide: 2 }]);
        assert!(!has(&out, "ppt/charts/chart1.xml") && !has(&out, "ppt/embeddings/book1.xlsx") && !has(&out, "ppt/comments/comment1.xml") && has(&out, "ppt/charts/chart2.xml"));
        // An override for the relationships part, as LibreOffice writes it, goes too.
        let own = patched(&made(THREE), &[("[Content_Types].xml", &|x| x.replace("</Types>", &typed("ppt/slides/_rels/slide1.xml.rels", "r/r")))]);
        assert!(!part(&run(&own, &[Change::Delete { slide: 1 }]), "[Content_Types].xml").contains("slide1.xml"));
        // An image that another slide uses stays.
        let with = run(&made("## A\n\n![x](p.png)\n"), &[Change::Duplicate { slide: 1 }, Change::Delete { slide: 1 }]);
        assert!(has(&with, "ppt/media/image1.png"));
        let without = run(&with, &[add("## B", None), Change::Delete { slide: 1 }]);
        assert!(!has(&without, "ppt/media/image1.png"));
    }

    #[test]
    fn app_properties_follow() {
        let app = "<Properties xmlns:vt=\"v\"><Slides>3</Slides><Notes>0</Notes><HeadingPairs><vt:vector size=\"4\" baseType=\"variant\"><vt:variant><vt:lpstr>Theme</vt:lpstr></vt:variant><vt:variant><vt:i4>1</vt:i4></vt:variant><vt:variant><vt:lpstr>Slide Titles</vt:lpstr></vt:variant><vt:variant><vt:i4>3</vt:i4></vt:variant></vt:vector></HeadingPairs><TitlesOfParts><vt:vector size=\"4\" baseType=\"lpstr\"><vt:lpstr>Office</vt:lpstr><vt:lpstr>One</vt:lpstr><vt:lpstr>Two</vt:lpstr><vt:lpstr>Three</vt:lpstr></vt:vector></TitlesOfParts></Properties>";
        let file = patched(&made(THREE), &[("docProps/app.xml", &|_| app.into())]);
        let out = run(&file, &[Change::Delete { slide: 1 }, Change::SetNotes { slide: 1, text: "x".into() }]);
        let x = part(&out, "docProps/app.xml");
        assert!(x.contains("<Slides>2</Slides><Notes>1</Notes>") && x.contains("<vt:i4>2</vt:i4></vt:variant></vt:vector>"), "{x}");
        assert!(x.contains("<vt:vector size=\"3\" baseType=\"lpstr\"><vt:lpstr>Office</vt:lpstr><vt:lpstr>Two</vt:lpstr><vt:lpstr>Three</vt:lpstr></vt:vector>"), "{x}");
    }

    #[test]
    fn slides_fit_their_deck() {
        // 4:3, as the slide size and the layouts say.
        let narrow = |x: &str| x.replace("cx=\"12192000\" cy=\"6858000\"", "cx=\"9144000\" cy=\"6858000\"").replace("cx=\"10972800\"", "cx=\"7924800\"");
        for file in [made(THREE), patched(&made(THREE), &[("ppt/presentation.xml", &narrow), ("ppt/slideLayouts/slideLayout2.xml", &narrow)])] {
            let long = format!("## Long\n\n{}\n\n| a | b | c |\n|--|--|--|\n{}\n![x](p.png)\n", "- a line that goes on for a while, to fill the slide\n".repeat(30), "| 1 | 2 | 3 |\n".repeat(30));
            let out = run(&file, &[add(&long, None)]);
            let mut deck = Deck::open(&out).unwrap();
            let (w, h) = deck.size().unwrap();
            let list = deck.slides().unwrap();
            assert!(list.len() > 4);
            // The first three were there before, made for 16:9.
            for (_, p) in list.into_iter().skip(3) {
                deck.xml(&p).unwrap().1.walk(&mut |n| {
                    if let (true, Some(off), Some(ext)) = (n.is("xfrm"), n.kid("off"), n.kid("ext")) {
                        let v = |e: &Node, a: &str| e.attr(a).unwrap().parse::<f64>().unwrap();
                        assert!(v(off, "x") + v(ext, "cx") <= w + 2.0 && v(off, "y") + v(ext, "cy") <= h + 2.0, "{n:?}");
                    }
                });
            }
        }
    }

    #[test]
    fn a_deck_without_styles_gets_what_new_slides_need() {
        let file = patched(&made(THREE), &[
            ("ppt/slideMasters/slideMaster1.xml", &|x| format!("{}</p:sldMaster>", x.split("<p:txStyles>").next().unwrap())),
            ("ppt/_rels/presentation.xml.rels", &|x| x.replace("/tableStyles\"", "/other\"")),
        ]);
        let out = run(&file, &[add("## T\n\n| a |\n|--|\n| 1 |\n", None)]);
        assert!(part(&out, "ppt/slides/slide4.xml").contains("<a:rPr sz=\"3200\"/><a:t>T</a:t>") || part(&out, "ppt/slides/slide4.xml").contains("<a:rPr sz=\"3200\"></a:rPr><a:t>T</a:t>"));
        assert!(part(&out, "ppt/tableStyles1.xml").contains(TABLE_STYLE));
        // With the master's own styles the title has no size of its own.
        let out = run(&made(THREE), &[add("## T", None)]);
        assert!(!part(&out, "ppt/slides/slide4.xml").split("</p:sp>").next().unwrap().contains(" sz="));
    }

    #[test]
    fn hostile_and_damaged_files_are_refused() {
        let file = made(THREE);
        let slide = "ppt/slides/slide1.xml";
        let deep = |_: &str| format!("{}{}", "<a>".repeat(100_000), "</a>".repeat(100_000));
        for broken in [
            patched(&file, &[(slide, &deep)]),
            patched(&file, &[(slide, &|_| "<p:sld".into())]),
            patched(&file, &[(slide, &|_| "<a></b>".into())]),
            patched(&file, &[(slide, &|_| String::new())]),
            patched(&file, &[(slide, &|_| " ".repeat(MAX_XML + 1))]),
            patched(&file, &[("ppt/presentation.xml", &|x| x.replace("r:id=\"rId2\"", "r:id=\"rId99\""))]),
        ] {
            assert!(read(&broken, 1, 10).is_err());
            assert!(edit(&broken, &[Change::Duplicate { slide: 1 }], &images).is_err());
        }
        assert!(read(b"nonsense", 1, 10).is_err());
        assert!(edit(&docx("T", "x", &images).unwrap(), &[Change::Delete { slide: 1 }], &images).is_err());
        // Relationships that lead in a circle, or to nothing.
        let ring = |to: &str| format!("<Relationships><Relationship Id=\"rId1\" Type=\"x/chart\" Target=\"{to}\"/></Relationships>");
        let file = patched(&file, &[
            (slide, &|x| x.into()),
            ("ppt/slides/_rels/slide1.xml.rels", &|x| x.replace("</Relationships>", "<Relationship Id=\"rId5\" Type=\"x/chart\" Target=\"../charts/chart1.xml\"/><Relationship Id=\"rId6\" Type=\"x/image\" Target=\"../../../../nowhere\"/></Relationships>")),
            ("ppt/charts/chart1.xml", &|_| "<c/>".into()),
            ("ppt/charts/_rels/chart1.xml.rels", &|_| ring("chart2.xml")),
            ("ppt/charts/chart2.xml", &|_| "<c/>".into()),
            ("ppt/charts/_rels/chart2.xml.rels", &|_| ring("chart1.xml")),
        ]);
        assert!(edit(&file, &[Change::Duplicate { slide: 1 }], &images).is_ok());
        assert!(edit(&file, &[Change::Delete { slide: 1 }], &images).is_ok());
    }
}
