//! Edits an existing .docx by the parts of its body: paragraphs, tables and content controls.
//!
//! Nothing is written anew: every change is a splice of the XML, and the other entries of the zip
//! are copied as they are. New content is made by the writer of `office_write` and then fitted to
//! the document: its namespace prefixes, its styles, its numbering, and ids it doesn't use yet.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::*;

const MAX_FILE: usize = 50 * 1024 * 1024;
const MAX_PART: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;
const MAX_NODES: usize = 2_000_000;
const MAX_DEPTH: usize = 256;
const MAX_CHANGES: usize = 100;
const MAX_MARKDOWN: usize = 200_000;
const MAX_ALL_MARKDOWN: usize = 1_000_000;
const MAX_PICTURE_BYTES: usize = 60 * 1024 * 1024;
const MAX_CELL_TEXT: usize = 20_000;
const MAX_CELL_LINES: usize = 200;
const MAX_ROWS: usize = 5_000;

const BAD: &str = "The file is damaged: its XML can't be read.";
const NS_W_STRICT: &str = "http://purl.oclc.org/ooxml/wordprocessingml/main";
const NS_R_STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships";
const NS_WP: &str = "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing";
const NS_WP_STRICT: &str = "http://purl.oclc.org/ooxml/drawingml/wordprocessingDrawing";
const NS_A_STRICT: &str = "http://purl.oclc.org/ooxml/drawingml/main";
const NS_PIC_STRICT: &str = "http://purl.oclc.org/ooxml/drawingml/picture";
const NS_RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const NS_TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const TYPE_STYLES: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml";
const TYPE_NUMBERING: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml";

// ------------------------------------------------------------------ XML with places

struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    start: usize,
    /// After the start tag.
    open: usize,
    /// Start of the end tag; `end` for an empty element.
    close: usize,
    end: usize,
    /// The node after the last one inside: nodes are in document order.
    after: usize,
}

/// The elements of a part with their places in it. Node 0 is the root element.
struct Tree {
    nodes: Vec<Node>,
    /// Of the main namespace of the part, with its colon.
    prefix: String,
}

impl Tree {
    fn new(xml: &str, uris: &[&str], default: &str) -> Result<Tree, String> {
        use quick_xml::events::Event;
        let skip = if xml.starts_with('\u{feff}') { 3 } else { 0 };
        let mut reader = quick_xml::Reader::from_str(&xml[skip..]);
        reader.config_mut().check_end_names = true;
        let mut nodes: Vec<Node> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        loop {
            let start = skip + reader.buffer_position() as usize;
            let event = reader.read_event().map_err(|_| BAD)?;
            let end = skip + reader.buffer_position() as usize;
            let (tag, empty) = match &event {
                Event::Start(e) => (e, false),
                Event::Empty(e) => (e, true),
                Event::End(_) => {
                    let at = stack.pop().ok_or(BAD)?;
                    let after = nodes.len();
                    let n = &mut nodes[at];
                    (n.close, n.end, n.after) = (start, end, after);
                    continue;
                }
                Event::DocType(_) => return Err("The file has a document type declaration, which Word files don't have.".into()),
                Event::Eof => break,
                _ => continue,
            };
            if nodes.len() >= MAX_NODES || stack.len() >= MAX_DEPTH {
                return Err("The document is too complex to edit.".into());
            }
            if stack.is_empty() && !nodes.is_empty() {
                return Err(BAD.into());
            }
            let mut attrs = Vec::new();
            for a in tag.attributes() {
                let a = a.map_err(|_| BAD)?;
                let value = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|_| BAD)?;
                attrs.push((a.key.as_ref().to_string(), value.into_owned()));
            }
            let at = nodes.len();
            nodes.push(Node { name: tag.name().as_ref().to_string(), attrs, start, open: end, close: end, end, after: at + 1 });
            if !empty {
                stack.push(at);
            }
        }
        if !stack.is_empty() || nodes.is_empty() {
            return Err(BAD.into());
        }
        Ok(Tree { nodes, prefix: ns_prefix(xml, uris, default) })
    }

    fn word(xml: &str) -> Result<Tree, String> {
        Tree::new(xml, &[NS_W, NS_W_STRICT], "w:")
    }

    /// The name of node `i` without the main prefix; empty for another namespace.
    fn local(&self, i: usize) -> &str {
        self.nodes[i].name.strip_prefix(self.prefix.as_str()).filter(|n| !n.contains(':')).unwrap_or("")
    }

    fn any_local(&self, i: usize) -> &str {
        self.nodes[i].name.rsplit(':').next().unwrap_or("")
    }

    fn attr(&self, i: usize, local: &str) -> Option<&str> {
        self.nodes[i].attrs.iter().find(|(k, _)| !k.starts_with("xmlns") && k.rsplit(':').next() == Some(local)).map(|a| a.1.as_str())
    }

    fn children(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let mut at = i + 1;
        std::iter::from_fn(move || {
            (at < self.nodes[i].after).then(|| {
                let c = at;
                at = self.nodes[c].after;
                c
            })
        })
    }

    fn child(&self, i: usize, local: &str) -> Option<usize> {
        self.children(i).find(|c| self.local(*c) == local)
    }

    fn path(&self, i: usize, names: &[&str]) -> Option<usize> {
        names.iter().try_fold(i, |i, n| self.child(i, n))
    }

    fn val(&self, i: usize, names: &[&str]) -> Option<&str> {
        self.attr(self.path(i, names)?, "val")
    }

    /// Node `i` and everything inside it.
    fn all(&self, i: usize) -> Range<usize> {
        i..self.nodes[i].after
    }

    fn find(&self, i: usize, local: &str) -> Option<usize> {
        self.all(i).find(|n| self.local(*n) == local)
    }

    fn xml<'a>(&self, xml: &'a str, i: usize) -> &'a str {
        &xml[self.nodes[i].start..self.nodes[i].end]
    }

    /// The splice that puts `content` at the end of node `i`.
    fn append(&self, xml: &str, i: usize, content: &str) -> (Range<usize>, String) {
        let n = &self.nodes[i];
        if n.open == n.end && xml[n.start..n.end].ends_with("/>") {
            (n.end - 2..n.end, format!(">{content}</{}>", n.name))
        } else {
            (n.close..n.close, content.to_string())
        }
    }

    /// Node `i` as it is, without the elements that `drop` names.
    fn without(&self, xml: &str, i: usize, drop: &dyn Fn(&str) -> bool) -> String {
        let mut cuts = Splices::new();
        let mut at = i + 1;
        while at < self.nodes[i].after {
            if drop(self.local(at)) {
                cuts.push((self.nodes[at].start..self.nodes[at].end, String::new()));
                at = self.nodes[at].after;
            } else {
                at += 1;
            }
        }
        splice(xml, self.nodes[i].start..self.nodes[i].end, &cuts)
    }
}

fn tracked(local: &str) -> bool {
    matches!(local, "ins" | "del" | "moveFrom" | "moveTo" | "moveFromRangeStart" | "moveFromRangeEnd" | "moveToRangeStart" | "moveToRangeEnd" | "cellIns" | "cellDel" | "cellMerge")
        || local.ends_with("Change")
}

// ------------------------------------------------------------------ styles and numbering

struct StyleInfo {
    id: String,
    name: String,
    kind: String,
    default: bool,
    based_on: Option<String>,
    outline: Option<u8>,
    num: Option<(String, Option<usize>)>,
}

#[derive(Default)]
struct Styles {
    list: Vec<StyleInfo>,
    by_id: HashMap<String, usize>,
}

impl Styles {
    fn read(xml: Option<&str>) -> Result<Styles, String> {
        let mut out = Styles::default();
        let Some(xml) = xml else { return Ok(out) };
        let t = Tree::word(xml)?;
        for s in t.children(0).filter(|c| t.local(*c) == "style") {
            let Some(id) = t.attr(s, "styleId") else { continue };
            let num = t.path(s, &["pPr", "numPr"]).and_then(|n| Some((t.val(n, &["numId"])?.to_string(), t.val(n, &["ilvl"]).and_then(|l| l.parse().ok()))));
            out.by_id.entry(id.to_string()).or_insert(out.list.len());
            out.list.push(StyleInfo {
                id: id.to_string(),
                name: t.val(s, &["name"]).unwrap_or(id).to_ascii_lowercase(),
                kind: t.attr(s, "type").unwrap_or("paragraph").to_string(),
                default: matches!(t.attr(s, "default"), Some("1" | "true" | "on")),
                based_on: t.val(s, &["basedOn"]).map(str::to_string),
                outline: t.val(s, &["pPr", "outlineLvl"]).and_then(|v| v.parse().ok()),
                num,
            });
        }
        Ok(out)
    }

    fn get(&self, id: &str) -> Option<&StyleInfo> {
        self.by_id.get(id).map(|i| &self.list[*i])
    }

    /// The style and what it is based on.
    fn chain<'a>(&'a self, id: &str) -> impl Iterator<Item = &'a StyleInfo> {
        std::iter::successors(self.get(id), |s| s.based_on.as_deref().and_then(|b| self.get(b))).take(16)
    }

    fn default_of(&self, kind: &str) -> Option<&StyleInfo> {
        self.list.iter().find(|s| s.default && s.kind == kind)
    }

    /// The id of the document's style for what the writer calls `ours`.
    fn find(&self, ours: &str, kind: &str, names: &[String]) -> Option<String> {
        // Names of built-in styles are the same in every language, their ids are not.
        names
            .iter()
            .find_map(|n| self.list.iter().find(|s| s.kind == kind && s.name == *n))
            .or_else(|| self.get(ours).filter(|s| s.kind == kind))
            .map(|s| s.id.clone())
    }
}

/// What the writer's style ids stand for: kind and names.
fn role(ours: &str) -> (&'static str, Vec<String>) {
    let (kind, names): (&str, &[&str]) = match ours {
        "Quote" => ("paragraph", &["quote"]),
        "ListParagraph" => ("paragraph", &["list paragraph"]),
        "Code" => ("paragraph", &["code", "html preformatted", "preformatted text"]),
        "CodeChar" => ("character", &["code char", "html code", "source text"]),
        "Hyperlink" => ("character", &["hyperlink", "internet link"]),
        "TableGrid" => ("table", &["table grid"]),
        _ => ("paragraph", &[]),
    };
    let mut names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    if let Some(level) = ours.strip_prefix("Heading") {
        names.push(format!("heading {level}"));
    }
    (kind, names)
}

#[derive(Default)]
struct Numbering {
    /// numId to abstractNumId.
    nums: BTreeMap<String, String>,
    /// abstractNumId to the format of each level.
    formats: HashMap<String, BTreeMap<usize, String>>,
}

impl Numbering {
    fn read(xml: Option<&str>) -> Result<Numbering, String> {
        let mut out = Numbering::default();
        let Some(xml) = xml else { return Ok(out) };
        let t = Tree::word(xml)?;
        for c in t.children(0) {
            match t.local(c) {
                "abstractNum" => {
                    let Some(id) = t.attr(c, "abstractNumId") else { continue };
                    let levels = t.children(c).filter(|l| t.local(*l) == "lvl").filter_map(|l| Some((t.attr(l, "ilvl")?.parse().ok()?, t.val(l, &["numFmt"])?.to_string()))).collect();
                    out.formats.insert(id.to_string(), levels);
                }
                "num" => {
                    if let (Some(id), Some(a)) = (t.attr(c, "numId"), t.val(c, &["abstractNumId"])) {
                        out.nums.insert(id.to_string(), a.to_string());
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// Some(true) for a numbered list, Some(false) for bullets.
    fn ordered(&self, num: &str, level: usize) -> Option<bool> {
        match self.formats.get(self.nums.get(num)?)?.get(&level)?.as_str() {
            "bullet" => Some(false),
            "none" => None,
            _ => Some(true),
        }
    }

    fn fits(&self, abstract_id: &str, ordered: bool, levels: usize) -> bool {
        self.formats.get(abstract_id).is_some_and(|f| {
            (0..levels).all(|l| f.contains_key(&l)) && f.get(&0).is_some_and(|f| f == if ordered { "decimal" } else { "bullet" })
        })
    }
}

// ------------------------------------------------------------------ the package

struct PackagePart {
    name: String,
    xml: Option<String>,
    changed: bool,
}

struct Docfile<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    names: Vec<String>,
    doc: PackagePart,
    rels: PackagePart,
    styles: PackagePart,
    numbering: PackagePart,
    types: PackagePart,
    media: Vec<(String, Vec<u8>)>,
    /// Highest id of a drawing in use.
    max_drawing: u64,
}

fn bad_zip(e: zip::result::ZipError) -> String {
    format!("Not a valid .docx file: {e}")
}

fn read_entry(zip: &mut ZipArchive<Cursor<&[u8]>>, names: &[String], name: &str) -> Result<Option<String>, String> {
    let Some(i) = names.iter().position(|n| n == name) else { return Ok(None) };
    let mut data = Vec::new();
    zip.by_index(i).map_err(bad_zip)?.take(MAX_PART as u64 + 1).read_to_end(&mut data).map_err(|e| format!("“{name}” in the file can't be read: {e}"))?;
    if data.len() > MAX_PART {
        return Err("The file is too large to edit.".into());
    }
    String::from_utf8(data).map(Some).map_err(|_| format!("“{name}” in the file is not UTF-8 text."))
}

/// The part that `target` of a relationship in `dir` means.
fn resolve(dir: &str, target: &str) -> String {
    let mut out: Vec<&str> = if target.starts_with('/') { vec![] } else { dir.split('/').filter(|s| !s.is_empty()).collect() };
    for p in target.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    out.join("/")
}

/// (last part of the type, target) of each relationship inside the package.
fn relationships(xml: &str) -> Result<Vec<(String, String)>, String> {
    let t = Tree::new(xml, &[NS_RELS], "")?;
    Ok(t.children(0)
        .filter(|c| t.attr(*c, "TargetMode") != Some("External"))
        .filter_map(|c| Some((t.attr(c, "Type")?.rsplit('/').next()?.to_string(), t.attr(c, "Target")?.to_string())))
        .collect())
}

impl<'a> Docfile<'a> {
    fn open(bytes: &'a [u8]) -> Result<Self, String> {
        if bytes.len() > MAX_FILE {
            return Err("The file is larger than 50 MB, too large to edit here.".into());
        }
        let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(bad_zip)?;
        if zip.len() > MAX_ENTRIES {
            return Err("The file has too many parts to edit.".into());
        }
        let mut names = Vec::with_capacity(zip.len());
        for i in 0..zip.len() {
            names.push(zip.by_index_raw(i).map_err(bad_zip)?.name().map(|n| n.into_owned()).unwrap_or_default());
        }
        let main = match read_entry(&mut zip, &names, "_rels/.rels")? {
            Some(x) => relationships(&x)?.into_iter().find(|r| r.0 == "officeDocument").map(|r| resolve("", &r.1)),
            None => None,
        };
        let main = main.unwrap_or_else(|| "word/document.xml".into());
        let (dir, file) = main.rsplit_once('/').unwrap_or(("", &main));
        let at = |name: &str| if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
        let rels_name = at(&format!("_rels/{file}.rels"));
        let doc = read_entry(&mut zip, &names, &main)?.ok_or("This is not a .docx file: it has no document part.")?;
        let rels = read_entry(&mut zip, &names, &rels_name)?;
        let list = rels.as_deref().map(relationships).transpose()?.unwrap_or_default();
        let linked = |kind: &str, fallback: &str| list.iter().find(|r| r.0 == kind).map_or_else(|| at(fallback), |r| resolve(dir, &r.1));
        let (styles, numbering) = (linked("styles", "styles.xml"), linked("numbering", "numbering.xml"));
        let types = read_entry(&mut zip, &names, "[Content_Types].xml")?.ok_or("This is not a .docx file: it has no list of content types.")?;
        let mut part = |name: String| -> Result<PackagePart, String> { Ok(PackagePart { xml: read_entry(&mut zip, &names, &name)?, name, changed: false }) };
        let styles = part(styles)?;
        let numbering = part(numbering)?;
        Ok(Docfile {
            doc: PackagePart { name: main.clone(), xml: Some(doc), changed: false },
            rels: PackagePart { name: rels_name, xml: rels, changed: false },
            types: PackagePart { name: "[Content_Types].xml".into(), xml: Some(types), changed: false },
            styles,
            numbering,
            zip,
            names,
            media: Vec::new(),
            max_drawing: 0,
        })
    }

    fn document(&self) -> &str {
        self.doc.xml.as_deref().unwrap_or_default()
    }

    fn dir(&self) -> &str {
        self.doc.name.rsplit_once('/').map_or("", |d| d.0)
    }

    /// The highest id of a drawing anywhere, so that new ones get their own.
    fn drawing_ids(&mut self) -> Result<(), String> {
        let others: Vec<String> = self
            .names
            .iter()
            .filter(|n| n.ends_with(".xml") && **n != self.doc.name && ["header", "footer", "footnotes", "endnotes"].iter().any(|k| n.rsplit('/').next().is_some_and(|f| f.starts_with(k))))
            .take(64)
            .cloned()
            .collect();
        let mut max = 0;
        let mut scan = |xml: &str| {
            for tag in ["docPr ", "cNvPr "] {
                for (at, _) in xml.match_indices(tag) {
                    let rest = &xml[at..at + xml[at..].find('>').unwrap_or(0)];
                    let id = rest.split(" id=\"").nth(1).and_then(|r| r.split('"').next()).and_then(|v| v.parse::<u64>().ok());
                    max = max.max(id.unwrap_or(0));
                }
            }
        };
        scan(self.document());
        for name in others {
            if let Some(x) = read_entry(&mut self.zip, &self.names, &name)? {
                scan(&x);
            }
        }
        self.max_drawing = max;
        Ok(())
    }

    /// Add a relationship of the document and return its id.
    fn relate(&mut self, kind: &str, target: &str, external: bool, strict: bool) -> Result<String, String> {
        let part = self.rels.xml.get_or_insert_with(|| format!("{XML_HEAD}<Relationships xmlns=\"{NS_RELS}\"></Relationships>"));
        let t = Tree::new(part, &[NS_RELS], "")?;
        let used: HashSet<&str> = t.children(0).filter_map(|c| t.attr(c, "Id")).collect();
        let id = (1..).map(|n| format!("rId{n}")).find(|id| !used.contains(id.as_str())).unwrap_or_default();
        let base = if strict { NS_R_STRICT } else { NS_R };
        let mode = if external { " TargetMode=\"External\"" } else { "" };
        let p = &t.prefix;
        let new = format!("<{p}Relationship Id=\"{id}\" Type=\"{base}/{kind}\" Target=\"{}\"{mode}/>", super::xml(target));
        let (range, with) = t.append(part, 0, &new);
        part.replace_range(range, &with);
        self.rels.changed = true;
        Ok(id)
    }

    /// Give a new part (`key` "PartName"), or all files with an extension ("Extension"), their type.
    fn content_type(&mut self, key: &str, value: &str, content_type: &str) -> Result<(), String> {
        let part = self.types.xml.as_mut().ok_or(BAD)?;
        let t = Tree::new(part, &[NS_TYPES], "")?;
        if t.children(0).any(|c| t.attr(c, key).is_some_and(|v| v.eq_ignore_ascii_case(value))) {
            return Ok(());
        }
        let element = if key == "Extension" { "Default" } else { "Override" };
        let new = format!("<{}{element} {key}=\"{}\" ContentType=\"{content_type}\"/>", t.prefix, super::xml(value));
        let (range, with) = t.append(part, 0, &new);
        part.replace_range(range, &with);
        self.types.changed = true;
        Ok(())
    }

    /// Put a picture into the package and return its relationship id.
    fn picture(&mut self, ext: &str, bytes: Vec<u8>, strict: bool) -> Result<String, String> {
        let dir = self.dir();
        let prefix = if dir.is_empty() { "media/image".to_string() } else { format!("{dir}/media/image") };
        let lower = prefix.to_ascii_lowercase();
        // Whatever the extension: `image1.png` next to `image1.jpeg` would confuse some readers.
        let taken: HashSet<String> = self
            .names
            .iter()
            .map(String::as_str)
            .chain(self.media.iter().map(|m| m.0.as_str()))
            .filter_map(|n| n.to_ascii_lowercase().strip_prefix(&lower).map(|r| r.split('.').next().unwrap_or("").to_string()))
            .collect();
        let n = (1..).find(|n: &usize| !taken.contains(&n.to_string())).unwrap_or(1);
        self.media.push((format!("{prefix}{n}.{ext}"), bytes));
        self.content_type("Extension", ext, &format!("image/{ext}"))?;
        self.relate("image", &format!("media/image{n}.{ext}"), false, strict)
    }

    /// Make sure that styles.xml or numbering.xml is there, with an empty root if it is new.
    fn need_part(&mut self, numbering: bool, strict: bool) -> Result<(), String> {
        let part = if numbering { &self.numbering } else { &self.styles };
        if part.xml.is_some() {
            return Ok(());
        }
        let name = part.name.clone();
        let (kind, ty) = if numbering { ("numbering", TYPE_NUMBERING) } else { ("styles", TYPE_STYLES) };
        let ns = if strict { NS_W_STRICT } else { NS_W };
        let empty = format!("{XML_HEAD}<w:{kind} xmlns:w=\"{ns}\"></w:{kind}>");
        let related = self.rels.xml.as_deref().map(relationships).transpose()?.unwrap_or_default().iter().any(|r| r.0 == kind);
        if !related {
            let target = name.strip_prefix(&format!("{}/", self.dir())).map_or_else(|| format!("/{name}"), str::to_string);
            self.relate(kind, &target, false, strict)?;
        }
        self.content_type("PartName", &format!("/{name}"), ty)?;
        let part = if numbering { &mut self.numbering } else { &mut self.styles };
        (part.xml, part.changed) = (Some(empty), true);
        Ok(())
    }

    fn save(mut self, size: usize) -> Result<Vec<u8>, String> {
        let mut changed: HashMap<String, Vec<u8>> = HashMap::new();
        for p in [self.doc, self.rels, self.styles, self.numbering, self.types] {
            if let (true, Some(xml)) = (p.changed, p.xml) {
                if xml.len() > MAX_PART {
                    return Err("The document would become too large.".into());
                }
                changed.insert(p.name, xml.into_bytes());
            }
        }
        let options = || SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut out = ZipWriter::new(Cursor::new(Vec::with_capacity(size)));
        let _ = out.set_raw_comment(self.zip.comment().into());
        for i in 0..self.zip.len() {
            let file = self.zip.by_index_raw(i).map_err(bad_zip)?;
            match changed.remove(&self.names[i]) {
                None => out.raw_copy_file(file).map_err(bad_zip)?,
                Some(data) => {
                    let mut opts = options();
                    if let Some(t) = file.last_modified() {
                        opts = opts.last_modified_time(t);
                    }
                    out.start_file(self.names[i].as_str(), opts).map_err(bad_zip)?;
                    out.write_all(&data).map_err(|e| e.to_string())?;
                }
            }
        }
        let mut new: Vec<(String, Vec<u8>)> = changed.into_iter().collect();
        new.sort();
        for (name, data) in new.into_iter().chain(self.media) {
            out.start_file(name, options()).map_err(bad_zip)?;
            out.write_all(&data).map_err(|e| e.to_string())?;
        }
        Ok(out.finish().map_err(bad_zip)?.into_inner())
    }
}

// ------------------------------------------------------------------ the body

/// The parts of the body, as a client numbers them.
struct Body {
    t: Tree,
    body: usize,
    blocks: Vec<usize>,
}

impl Body {
    fn new(xml: &str) -> Result<Body, String> {
        let t = Tree::word(xml)?;
        let body = t.child(0, "body").ok_or("This is not a Word document: it has no body.")?;
        // Marks between paragraphs are not parts.
        let blocks = t
            .children(body)
            .filter(|c| {
                let l = t.local(*c);
                !matches!(l, "sectPr" | "bookmarkStart" | "bookmarkEnd" | "proofErr" | "permStart" | "permEnd") && !l.contains("Range")
            })
            .collect();
        Ok(Body { t, body, blocks })
    }

    /// Where content goes that is to stand before part `at`.
    fn place(&self, at: usize) -> usize {
        if let Some(b) = self.blocks.get(at) {
            return self.t.nodes[*b].start;
        }
        let last = self.t.children(self.body).filter(|c| self.t.local(*c) == "sectPr").last();
        last.map_or(self.t.nodes[self.body].close, |s| self.t.nodes[s].start)
    }

    fn is_table(&self, at: usize) -> bool {
        self.blocks.get(at).is_some_and(|b| self.t.local(*b) == "tbl")
    }

    /// Refuse to take away or move `range` of the XML when that would break something.
    fn check(&self, range: &Range<usize>, what: &str) -> Result<(), String> {
        let t = &self.t;
        let inside = |i: usize| range.contains(&t.nodes[i].start);
        // For each bookmark, comment and permission: whether it has marks inside and outside.
        let mut pairs: HashMap<(&str, &str), (bool, bool)> = HashMap::new();
        let mut fields: Vec<usize> = Vec::new();
        let mut i = 1;
        while i < t.nodes.len() {
            if t.any_local(i) == "Fallback" {
                i = t.nodes[i].after;
                continue;
            }
            let l = t.local(i);
            if inside(i) && tracked(l) {
                return Err(format!("{what} has tracked changes. The user has to accept or reject them in Word first."));
            }
            if inside(i) && l == "sectPr" {
                return Err(format!("{what} holds a section break, which sets the layout of the pages before it. Leave that paragraph where it is."));
            }
            let kind = match l {
                "bookmarkStart" | "bookmarkEnd" => Some("bookmark"),
                "commentRangeStart" | "commentRangeEnd" | "commentReference" => Some("comment"),
                "permStart" | "permEnd" => Some("permission range"),
                _ => None,
            };
            if let (Some(kind), Some(id)) = (kind, t.attr(i, "id")) {
                let p = pairs.entry((kind, id)).or_default();
                if inside(i) {
                    p.0 = true;
                } else {
                    p.1 = true;
                }
            }
            if l == "fldChar" {
                match t.attr(i, "fldCharType") {
                    Some("begin") => fields.push(i),
                    Some("end") => {
                        if fields.pop().is_some_and(|b| inside(b) != inside(i)) {
                            return Err(format!("{what} holds one end of a field (such as a table of contents) that goes on in other parts. Take all of its parts, or none."));
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        if let Some(((kind, _), _)) = pairs.iter().find(|p| *p.1 == (true, true)) {
            return Err(format!("{what} holds one end of a {kind} that goes on in other parts. Take all of its parts, or none."));
        }
        Ok(())
    }

    fn keeps_a_paragraph(&self) -> bool {
        let t = &self.t;
        let mut i = self.body + 1;
        while i < t.nodes[self.body].after {
            match t.local(i) {
                "p" => return true,
                "tbl" => i = t.nodes[i].after,
                _ => i += 1,
            }
        }
        false
    }
}

// ------------------------------------------------------------------ reading

/// A part of the body as a client sees it.
#[derive(Serialize, Default)]
pub struct Block {
    pub number: usize,
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<Vec<Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The text of node `i`, a line for each paragraph.
fn text_in(t: &Tree, xml: &str, i: usize) -> String {
    let mut out = String::new();
    let mut paragraphs = 0;
    let mut n = i;
    while n < t.nodes[i].after {
        let node = &t.nodes[n];
        if t.any_local(n) == "Fallback" || matches!(t.local(n), "del" | "moveFrom" | "pPr" | "rPr") {
            n = node.after;
            continue;
        }
        match t.local(n) {
            "p" => {
                if paragraphs > 0 {
                    out.push('\n');
                }
                paragraphs += 1;
            }
            "tab" => out.push('\t'),
            "br" | "cr" => out.push('\n'),
            "noBreakHyphen" => out.push('\u{2011}'),
            l if l == "t" || l.is_empty() && node.name == "m:t" => {
                let raw = &xml[node.open..node.close];
                match quick_xml::escape::unescape(raw) {
                    Ok(s) => out.push_str(&s),
                    Err(_) => out.push_str(raw),
                }
            }
            _ => {}
        }
        n += 1;
    }
    out
}

/// Numbering of a paragraph (list and level): its own, or that of its style.
fn numbering_of(t: &Tree, p: usize, styles: &Styles) -> Option<(String, usize)> {
    let own = t.path(p, &["pPr", "numPr"]);
    let style = t.val(p, &["pPr", "pStyle"]).or_else(|| styles.default_of("paragraph").map(|s| s.id.as_str()));
    let from_style = style.and_then(|s| styles.chain(s).find_map(|s| s.num.clone()));
    let num = own.and_then(|n| t.val(n, &["numId"])).map(str::to_string).or_else(|| from_style.as_ref().map(|s| s.0.clone()))?;
    let level = own.and_then(|n| t.val(n, &["ilvl"])).and_then(|l| l.parse().ok()).or(from_style.and_then(|s| s.1)).unwrap_or(0);
    (num != "0").then_some((num, level.min(8)))
}

fn heading_level(t: &Tree, p: usize, styles: &Styles) -> Option<usize> {
    let style = t.val(p, &["pPr", "pStyle"]);
    let own = t.val(p, &["pPr", "outlineLvl"]).and_then(|v| v.parse::<u8>().ok());
    let level = own.or_else(|| styles.chain(style?).find_map(|s| s.outline.or_else(|| s.name.strip_prefix("heading ")?.parse::<u8>().ok()?.checked_sub(1))))?;
    (level < 9).then_some(usize::from(level) + 1)
}

/// The rows of a table, each as (its outermost element in the table, the row, its cells).
fn table_rows(t: &Tree, tbl: usize) -> Vec<(usize, usize, Vec<usize>)> {
    // Rows and cells can be wrapped in content controls.
    fn unwrap(t: &Tree, i: usize, name: &str, out: &mut Vec<usize>) {
        for c in t.children(i) {
            match t.local(c) {
                l if l == name => out.push(c),
                "sdt" | "sdtContent" | "customXml" => unwrap(t, c, name, out),
                _ => {}
            }
        }
    }
    let mut rows = Vec::new();
    for top in t.children(tbl) {
        let mut found = Vec::new();
        match t.local(top) {
            "tr" => found.push(top),
            "sdt" | "customXml" => unwrap(t, top, "tr", &mut found),
            _ => {}
        }
        for tr in found {
            let mut cells = Vec::new();
            unwrap(t, tr, "tc", &mut cells);
            rows.push((top, tr, cells));
        }
    }
    rows
}

pub fn read(bytes: &[u8]) -> Result<Vec<Block>, String> {
    let file = Docfile::open(bytes)?;
    let xml = file.document();
    let body = Body::new(xml)?;
    let styles = Styles::read(file.styles.xml.as_deref())?;
    let t = &body.t;
    let style_name = |id: &str| styles.get(id).map_or(id, |s| s.name.as_str()).to_string();
    let out = body.blocks.iter().enumerate().map(|(number, &b)| {
        let mut block = Block { number, kind: "other", ..Default::default() };
        let mut notes: Vec<&str> = Vec::new();
        if t.all(b).any(|i| tracked(t.local(i))) {
            notes.push("has tracked changes");
        }
        if t.all(b).any(|i| t.local(i) == "sectPr") {
            notes.push("holds a section break");
        }
        match t.local(b) {
            "p" => {
                let text = text_in(t, xml, b);
                block.style = t.val(b, &["pPr", "pStyle"]).map(style_name);
                let picture = t.all(b).any(|i| matches!(t.local(i), "drawing" | "pict" | "object"));
                if let Some(level) = heading_level(t, b, &styles) {
                    (block.kind, block.level) = ("heading", Some(level));
                } else if let Some((_, level)) = numbering_of(t, b, &styles) {
                    (block.kind, block.level) = ("list item", Some(level));
                } else if picture && text.trim().is_empty() {
                    block.kind = "image";
                } else {
                    block.kind = "paragraph";
                }
                if picture && block.kind != "image" {
                    notes.push("has an image");
                }
                block.text = Some(text);
            }
            "tbl" => {
                block.kind = "table";
                block.style = t.val(b, &["tblPr", "tblStyle"]).map(style_name);
                block.rows = Some(table_rows(t, b).iter().map(|r| r.2.iter().map(|c| text_in(t, xml, *c)).collect()).collect());
            }
            l => {
                if l == "sdt" {
                    notes.push("content control");
                }
                block.text = Some(text_in(t, xml, b));
            }
        }
        if !notes.is_empty() {
            block.note = Some(notes.join(", "));
        }
        block
    });
    Ok(out.collect())
}

// ------------------------------------------------------------------ fitting new content

/// The prefixes of the namespaces that new content uses.
struct Names {
    w: String,
    /// For attributes: they can't use a default namespace.
    wa: String,
    r: String,
    wp: String,
    strict: bool,
}

/// The document's prefixes, declaring on the root what is missing.
fn namespaces(xml: &mut String) -> Result<Names, String> {
    let t = Tree::word(xml)?;
    let root = &t.nodes[0];
    let strict = root.attrs.iter().any(|a| a.0.starts_with("xmlns") && a.1 == NS_W_STRICT);
    let mut add = String::new();
    let mut declare = |want: &str, uris: [&str; 2]| -> String {
        let found = root.attrs.iter().find_map(|(k, v)| k.strip_prefix("xmlns:").filter(|_| uris.contains(&v.as_str())));
        if let Some(p) = found {
            return format!("{p}:");
        }
        let used = |p: &str| root.attrs.iter().any(|a| a.0 == format!("xmlns:{p}"));
        let p = std::iter::once(want.to_string()).chain((1..).map(|n| format!("{want}{n}"))).find(|p| !used(p)).unwrap_or_default();
        add.push_str(&format!(" xmlns:{p}=\"{}\"", uris[usize::from(strict)]));
        format!("{p}:")
    };
    let wa = if t.prefix.is_empty() { declare("w", [NS_W, NS_W_STRICT]) } else { t.prefix.clone() };
    let r = declare("r", [NS_R, NS_R_STRICT]);
    let wp = declare("wp", [NS_WP, NS_WP_STRICT]);
    let names = Names { w: t.prefix.clone(), wa, r, wp, strict };
    if !add.is_empty() {
        let at = root.open - if xml[..root.open].ends_with("/>") { 2 } else { 1 };
        xml.insert_str(at, &add);
    }
    Ok(names)
}

/// `namespaces` for styles.xml and numbering.xml, which only need the Word prefix.
fn namespaces_of_part(xml: &mut String) -> Result<Names, String> {
    let t = Tree::word(xml)?;
    let root = &t.nodes[0];
    let strict = root.attrs.iter().any(|a| a.1 == NS_W_STRICT);
    let mut wa = t.prefix.clone();
    if wa.is_empty() {
        wa = "w:".into();
        if !root.attrs.iter().any(|a| a.0 == "xmlns:w") {
            let at = root.open - if xml[..root.open].ends_with("/>") { 2 } else { 1 };
            xml.insert_str(at, &format!(" xmlns:w=\"{}\"", if strict { NS_W_STRICT } else { NS_W }));
        }
    }
    Ok(Names { w: t.prefix, wa, r: "r:".into(), wp: "wp:".into(), strict })
}

/// XML of the writer (prefixes `w:`, `r:`, `wp:`) with the document's prefixes. `value` may change
/// an attribute, given the element's and the attribute's name without prefix.
fn adapt(fragment: &str, names: &Names, value: &dyn Fn(&str, &str, &str) -> Option<String>) -> String {
    let rename = |name: &str, attribute: bool| match name.split_once(':') {
        Some(("w", n)) => format!("{}{n}", if attribute { &names.wa } else { &names.w }),
        Some(("r", n)) => format!("{}{n}", names.r),
        Some(("wp", n)) => format!("{}{n}", names.wp),
        _ => name.to_string(),
    };
    let mut out = String::with_capacity(fragment.len());
    let mut at = 0;
    while let Some(p) = fragment[at..].find('<') {
        let start = at + p;
        out.push_str(&fragment[at..start]);
        let end = tag_end(fragment, start).unwrap_or(fragment.len());
        let tag = &fragment[start + 1..end - 1];
        let body = tag.trim_start_matches('/').trim_end_matches('/');
        let (element, mut rest) = body.split_once(' ').unwrap_or((body, ""));
        out.push('<');
        if tag.starts_with('/') {
            out.push('/');
        }
        out.push_str(&rename(element, false));
        let element = element.rsplit(':').next().unwrap_or(element);
        while let Some((key, after)) = rest.split_once("=\"") {
            let (old, after) = after.split_once('"').unwrap_or((after, ""));
            let key = key.trim();
            let local = key.rsplit(':').next().unwrap_or(key);
            let new = value(element, local, old).unwrap_or_else(|| match (names.strict, old) {
                (true, NS_A) => NS_A_STRICT.into(),
                (true, NS_PIC) => NS_PIC_STRICT.into(),
                _ => old.to_string(),
            });
            let _ = write!(out, " {}=\"{new}\"", rename(key, true));
            rest = after;
        }
        if tag.ends_with('/') {
            out.push('/');
        }
        out.push('>');
        at = end;
    }
    out.push_str(&fragment[at..]);
    out
}

/// A list next to the new content, which a new list of the same kind goes on with.
struct Neighbour {
    num: String,
    style: Option<String>,
    ordered: bool,
}

/// The styles and numbering of the document that new content refers to, adding what is missing.
struct Fit<'f, 'b> {
    file: &'f mut Docfile<'b>,
    strict: bool,
}

impl Fit<'_, '_> {
    fn style(&mut self, ours: &str) -> Result<String, String> {
        let styles = Styles::read(self.file.styles.xml.as_deref())?;
        let (kind, names) = role(ours);
        if let Some(id) = styles.find(ours, kind, &names) {
            return Ok(id);
        }
        // A document without "Table Grid" may still have a style of its own for tables.
        if ours == "TableGrid" {
            let body = Body::new(self.file.document())?;
            let used = body.blocks.iter().find_map(|b| body.t.val(*b, &["tblPr", "tblStyle"]));
            if let Some(used) = used.filter(|u| styles.get(u).is_some_and(|s| s.kind == "table")) {
                return Ok(used.to_string());
            }
        }
        let id = std::iter::once(ours.to_string()).chain((1..).map(|n| format!("{ours}{n}"))).find(|id| !styles.by_id.contains_key(id)).unwrap_or_default();
        let source = docx_styles();
        let t = Tree::word(&source)?;
        let found = t.children(0).find(|s| t.attr(*s, "styleId") == Some(ours)).ok_or("A style could not be made.")?;
        let mut new = t.xml(&source, found).replace(&format!("w:styleId=\"{ours}\""), &format!("w:styleId=\"{}\"", super::xml(&id)));
        // What it builds on is called differently here, or isn't there.
        for (tag, base, kind) in [("basedOn", "Normal", "paragraph"), ("next", "Normal", "paragraph"), ("basedOn", "TableNormal", "table")] {
            let old = format!("<w:{tag} w:val=\"{base}\"/>");
            let with = styles.default_of(kind).map_or(String::new(), |d| format!("<w:{tag} w:val=\"{}\"/>", super::xml(&d.id)));
            new = new.replace(&old, &with);
        }
        self.file.need_part(false, self.strict)?;
        let part = self.file.styles.xml.as_mut().ok_or(BAD)?;
        let names = namespaces_of_part(part)?;
        let t = Tree::word(part)?;
        let (range, with) = t.append(part, 0, &adapt(&new, &names, &|_, _, _| None));
        part.replace_range(range, &with);
        self.file.styles.changed = true;
        Ok(id)
    }

    /// An abstract numbering for a new list of this kind with `levels` levels: the look of one of the
    /// document's, or a new one. A numbered list gets one that no other text uses, because lists that
    /// share one count on from each other.
    fn abstract_num(&mut self, ordered: bool, levels: usize) -> Result<String, String> {
        let numbering = Numbering::read(self.file.numbering.xml.as_deref())?;
        let id = (1..).map(|n: u32| n.to_string()).find(|n| !numbering.formats.contains_key(n)).unwrap_or_default();
        if let Some(a) = numbering.nums.values().find(|a| numbering.fits(a, ordered, levels)) {
            if !ordered {
                return Ok(a.clone());
            }
            let copy = self.copy_of(a, &id)?;
            self.add_numbering(&copy, true)?;
            return Ok(id);
        }
        let source = docx_numbering(&[]);
        let t = Tree::word(&source)?;
        let ours = (if ordered { NUMBERS } else { BULLETS }).to_string();
        let found = t.children(0).find(|c| t.local(*c) == "abstractNum" && t.attr(*c, "abstractNumId") == Some(&ours)).ok_or("A list style could not be made.")?;
        let new = t.xml(&source, found).replacen(&format!("w:abstractNumId=\"{ours}\""), &format!("w:abstractNumId=\"{id}\""), 1);
        let new = self.fitted_numbering(&new)?;
        self.add_numbering(&new, true)?;
        Ok(id)
    }

    /// Abstract numbering `of` under the number `id`, without what ties it to other lists and styles.
    fn copy_of(&self, of: &str, id: &str) -> Result<String, String> {
        let part = self.file.numbering.xml.as_deref().ok_or(BAD)?;
        let t = Tree::word(part)?;
        let found = t.children(0).find(|c| t.local(*c) == "abstractNum" && t.attr(*c, "abstractNumId") == Some(of)).ok_or(BAD)?;
        let mut copy = t.without(part, found, &|l| matches!(l, "nsid" | "tmpl" | "pStyle" | "styleLink" | "numStyleLink"));
        let name = copy.find("abstractNumId=").ok_or(BAD)? + "abstractNumId=".len();
        let quote = copy[name..].chars().next().ok_or(BAD)?;
        let end = name + 1 + copy[name + 1..].find(quote).ok_or(BAD)?;
        copy.replace_range(name + 1..end, id);
        Ok(copy)
    }

    /// XML of the writer with the prefix of numbering.xml.
    fn fitted_numbering(&mut self, new: &str) -> Result<String, String> {
        self.file.need_part(true, self.strict)?;
        let part = self.file.numbering.xml.as_mut().ok_or(BAD)?;
        let names = namespaces_of_part(part)?;
        Ok(adapt(new, &names, &|_, _, _| None))
    }

    fn add_numbering(&mut self, new: &str, is_abstract: bool) -> Result<(), String> {
        let part = self.file.numbering.xml.as_mut().ok_or(BAD)?;
        let t = Tree::word(part)?;
        // The schema wants every abstractNum before the first num.
        let before = t.children(0).find(|c| t.local(*c) == "numIdMacAtCleanup" || is_abstract && t.local(*c) == "num");
        match before {
            Some(b) => part.insert_str(t.nodes[b].start, new),
            None => {
                let (range, with) = t.append(part, 0, new);
                part.replace_range(range, &with);
            }
        }
        self.file.numbering.changed = true;
        Ok(())
    }

    fn num(&mut self, abstract_id: &str, restart: Option<(i32, usize)>) -> Result<String, String> {
        let numbering = Numbering::read(self.file.numbering.xml.as_deref())?;
        let id = (1..).map(|n: u32| n.to_string()).find(|n| !numbering.nums.contains_key(n)).unwrap_or_default();
        let restart = restart.map_or(String::new(), |(level, start)| format!("<w:lvlOverride w:ilvl=\"{level}\"><w:startOverride w:val=\"{start}\"/></w:lvlOverride>"));
        let new = format!("<w:num w:numId=\"{id}\"><w:abstractNumId w:val=\"{}\"/>{restart}</w:num>", super::xml(abstract_id));
        let new = self.fitted_numbering(&new)?;
        self.add_numbering(&new, false)?;
        Ok(id)
    }

    /// The document's list of bullets: one that is in use, that of "List Bullet", or any.
    fn bullets(&mut self, levels: usize) -> Result<(String, Option<String>), String> {
        let numbering = Numbering::read(self.file.numbering.xml.as_deref())?;
        let styles = Styles::read(self.file.styles.xml.as_deref())?;
        let fits = |num: &str| numbering.nums.get(num).is_some_and(|a| numbering.fits(a, false, levels));
        let body = Body::new(self.file.document())?;
        for b in body.blocks.iter().filter(|b| body.t.local(**b) == "p") {
            if let Some((num, _)) = numbering_of(&body.t, *b, &styles).filter(|n| fits(&n.0)) {
                return Ok((num, body.t.val(*b, &["pPr", "pStyle"]).map(str::to_string)));
            }
        }
        if let Some(s) = styles.list.iter().find(|s| s.name == "list bullet" && s.num.as_ref().is_some_and(|n| fits(&n.0))) {
            return Ok((s.num.clone().map(|n| n.0).unwrap_or_default(), Some(s.id.clone())));
        }
        if let Some(num) = numbering.nums.keys().find(|n| fits(n)) {
            return Ok((num.clone(), None));
        }
        let a = self.abstract_num(false, levels)?;
        Ok((self.num(&a, None)?, None))
    }
}

/// New content for the body.
struct Fragment {
    xml: String,
    starts_with_table: bool,
    ends_with_table: bool,
}

fn writer<'a>(images: Images<'a>, exts: &'static [&'static str], drawings: usize) -> Docx<'a> {
    Docx { body: String::new(), rels: Rels::default(), pics: Pictures::new(images, exts), lists: Vec::new(), drawings, noted: BTreeSet::new(), notes: 0 }
}

/// What `markdown` becomes in this document.
fn render(file: &mut Docfile, markdown: &str, images: Images, names: &Names, width: i32, near: Option<Neighbour>) -> Result<Fragment, String> {
    let doc = parse(markdown)?;
    if !doc.notes.is_empty() {
        return Err("Footnotes can't be added to an existing document. Write the text in the paragraph instead.".into());
    }
    if doc.blocks.is_empty() {
        return Err("The Markdown is empty. To take parts away, use delete.".into());
    }
    if file.max_drawing > 2_000_000_000 {
        return Err("The ids of the images in this document are too high to add more content.".into());
    }
    let mut d = writer(images, &["png", "jpeg", "gif", "bmp"], file.max_drawing as usize);
    // Which of the writer's numbered lists a neighbouring list takes the place of.
    let mut join = None;
    let (mut starts_with_table, mut ends_with_table) = (false, false);
    let last = doc.blocks.len() - 1;
    for (i, b) in doc.blocks.iter().enumerate() {
        let first_list = d.lists.len();
        d.block(b, Place::default());
        let table = matches!(b, super::Block::Table { aligns, .. } if aligns.len() <= 60);
        if table {
            // The writer's spacer; whether one is needed is decided where the content goes.
            if let Some(at) = d.body.rfind("</w:tbl>") {
                d.body.truncate(at + "</w:tbl>".len());
            }
        }
        starts_with_table |= i == 0 && table;
        ends_with_table = i == last && table;
        if matches!(b, super::Block::List { ordered: true, .. }) && join.is_none() && (i == 0 || i == last) && near.as_ref().is_some_and(|n| n.ordered) {
            join = Some(first_list);
        }
    }
    file.max_drawing = d.drawings as u64;

    let mut fit = Fit { file, strict: names.strict };
    let mut styles = HashMap::new();
    for ours in ["Heading1", "Heading2", "Heading3", "Heading4", "Heading5", "Heading6", "Quote", "ListParagraph", "Code", "CodeChar", "Hyperlink", "TableGrid"] {
        if d.body.contains(&format!("Style w:val=\"{ours}\"")) {
            styles.insert(ours, fit.style(ours)?);
        }
    }
    let levels = (0..9).rev().find(|l| d.body.contains(&format!("<w:ilvl w:val=\"{l}\"/>"))).map_or(1, |l| l + 1);
    let mut nums: HashMap<String, String> = HashMap::new();
    let mut list_style = None;
    if d.body.contains("<w:numId w:val=\"1\"/>") {
        let (num, style) = match near.as_ref().filter(|n| !n.ordered) {
            Some(n) => (n.num.clone(), n.style.clone()),
            None => fit.bullets(levels)?,
        };
        nums.insert("1".into(), num);
        list_style = style;
    }
    let mut abstract_id: Option<String> = None;
    for (i, (level, start)) in d.lists.iter().enumerate() {
        let num = match near.as_ref().filter(|_| join == Some(i)) {
            Some(n) => {
                list_style = list_style.or_else(|| n.style.clone());
                n.num.clone()
            }
            None => {
                let a = match &abstract_id {
                    Some(a) => a,
                    None => abstract_id.insert(fit.abstract_num(true, levels)?),
                };
                fit.num(a, Some((*level, *start)))?
            }
        };
        nums.insert((i + 2).to_string(), num);
    }

    // The indent of list items comes from the document's numbering.
    let mut body = std::mem::take(&mut d.body);
    for level in 0..9 {
        let left = Place { lists: level + 1, quotes: 0 }.indent();
        body = body.replace(&format!("</w:numPr><w:ind w:left=\"{left}\" w:hanging=\"360\"/>"), "</w:numPr>");
    }
    if let Some(style) = &list_style {
        let ours = "<w:pStyle w:val=\"ListParagraph\"/><w:numPr>";
        body = body.replace(ours, &format!("<w:pStyle w:val=\"{}\"/><w:numPr>", super::xml(style)));
    }

    let mut ids: HashMap<String, String> = HashMap::new();
    for (i, (kind, target, external)) in d.rels.list.iter().enumerate() {
        let id = if kind == "image" {
            let number: usize = target.trim_start_matches("media/image").split('.').next().and_then(|n| n.parse().ok()).ok_or(BAD)?;
            let p = d.pics.list.get(number.wrapping_sub(1)).ok_or(BAD)?;
            file.picture(p.ext, p.bytes.clone(), names.strict)?
        } else {
            file.relate(kind, target, *external, names.strict)?
        };
        ids.insert(format!("rId{}", i + 1), id);
    }
    let xml = adapt(&body, names, &|element, attribute, old| match (element, attribute) {
        ("pStyle" | "rStyle" | "tblStyle", "val") => styles.get(old).map(|s| super::xml(s)),
        ("numId", "val") => nums.get(old).map(|s| super::xml(s)),
        ("hyperlink", "id") | ("blip", "embed") => ids.get(old).cloned(),
        // Tables were laid out for an A4 page.
        ("tblW" | "gridCol" | "tcW", "w") => old.parse::<i64>().ok().map(|w| (w * i64::from(width) / i64::from(DOCX_WIDTH)).to_string()),
        _ => None,
    });
    Ok(Fragment { xml, starts_with_table, ends_with_table })
}

/// Width of the text in twips, from the last section.
fn text_width(body: &Body) -> i32 {
    let t = &body.t;
    let number = |i: Option<usize>, name: &str| i.and_then(|i| t.attr(i, name)).and_then(|v| v.parse::<i64>().ok());
    let sect = t.child(body.body, "sectPr");
    let page = sect.and_then(|s| t.child(s, "pgSz"));
    let margins = sect.and_then(|s| t.child(s, "pgMar"));
    let side = |a, b| number(margins, a).or_else(|| number(margins, b)).unwrap_or(1440).clamp(0, 30_000);
    match number(page, "w") {
        Some(w) => (w.clamp(0, 60_000) - side("left", "start") - side("right", "end")).clamp(1440, 31_680) as i32,
        None => DOCX_WIDTH,
    }
}

// ------------------------------------------------------------------ cells and rows

/// The paragraphs for the text of a cell, formatted like `like`, a paragraph that was there.
fn cell_paragraphs(file: &mut Docfile, names: &Names, text: &str, t: &Tree, xml: &str, like: Option<usize>, images: Images) -> Result<String, String> {
    if text.chars().count() > MAX_CELL_TEXT || text.lines().count() > MAX_CELL_LINES {
        return Err("The text for a cell is too long.".into());
    }
    let w = &names.w;
    let ppr = like.and_then(|p| t.child(p, "pPr")).map_or(String::new(), |p| t.without(xml, p, &|l| tracked(l) || l == "sectPr"));
    let rpr = like.and_then(|p| t.find(p, "r")).and_then(|r| t.child(r, "rPr")).map(|r| t.without(xml, r, &tracked));
    let mut out = String::new();
    let lines: Vec<&str> = if text.is_empty() { vec![""] } else { text.lines().collect() };
    for line in lines {
        // A cell holds text: what Markdown would make a list or heading stays as it is written.
        let doc = parse(line)?;
        let inl = match (&doc.blocks[..], doc.notes.is_empty()) {
            ([super::Block::Para(inl)], true) => inl.clone(),
            ([], true) => vec![],
            _ => vec![plain(clean(line))],
        };
        let mut d = writer(images, &[], 0);
        let mut runs = String::new();
        d.runs(&inl, &mut runs);
        let mut styles = HashMap::new();
        let mut fit = Fit { file: &mut *file, strict: names.strict };
        for ours in ["CodeChar", "Hyperlink"] {
            if runs.contains(&format!("Style w:val=\"{ours}\"")) {
                styles.insert(ours, fit.style(ours)?);
            }
        }
        let mut ids = HashMap::new();
        for (i, (kind, target, external)) in d.rels.list.iter().enumerate() {
            ids.insert(format!("rId{}", i + 1), file.relate(kind, target, *external, names.strict)?);
        }
        let mut runs = adapt(&runs, names, &|element, attribute, old| match (element, attribute) {
            ("rStyle", "val") => styles.get(old).map(|s| super::xml(s)),
            ("hyperlink", "id") => ids.get(old).cloned(),
            _ => None,
        });
        // Plain text takes over the font of what was there.
        if let Some(rpr) = &rpr {
            runs = runs.replace(&format!("<{w}r><{w}t "), &format!("<{w}r>{rpr}<{w}t "));
        }
        let _ = write!(out, "<{w}p>{ppr}{runs}</{w}p>");
    }
    Ok(out)
}

fn vmerge(t: &Tree, tc: usize) -> Option<&str> {
    t.path(tc, &["tcPr", "vMerge"]).map(|m| t.attr(m, "val").unwrap_or("continue"))
}

/// The grid column at which each cell of a row starts.
fn columns(t: &Tree, tr: usize, cells: &[usize]) -> Vec<usize> {
    let number = |v: Option<&str>| v.and_then(|v| v.parse::<usize>().ok()).unwrap_or(0).min(1000);
    let mut at = number(t.val(tr, &["trPr", "gridBefore"]));
    cells
        .iter()
        .map(|c| {
            let here = at;
            at += number(t.val(*c, &["tcPr", "gridSpan"])).max(1);
            here
        })
        .collect()
}

/// `tcPr` with `merge` at its place in it.
fn with_vmerge(tcpr: &str, w: &str, merge: &str) -> String {
    if !tcpr.get(1..).is_some_and(|r| r.contains('<')) {
        return format!("<{w}tcPr>{merge}</{w}tcPr>");
    }
    // It comes after the width and the column span.
    let after = ["cnfStyle", "tcW", "gridSpan", "hMerge"];
    let mut at = tag_end(tcpr, 0).unwrap_or(0);
    while let Some(name) = after.iter().find(|n| tcpr[at..].strip_prefix(&format!("<{w}{n}")).is_some_and(|r| r.starts_with([' ', '/', '>']))) {
        let end = tag_end(tcpr, at).unwrap_or(tcpr.len());
        at = if tcpr[..end].ends_with("/>") { end } else { element_end(tcpr, end, &format!("{w}{name}")).unwrap_or(end) };
    }
    format!("{}{merge}{}", &tcpr[..at], &tcpr[at..])
}

// ------------------------------------------------------------------ the changes

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Insert,
    Replace,
    Delete,
    Move,
    SetCell,
    InsertRow,
    DeleteRow,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub action: Action,
    pub index: usize,
    /// Last part of a range, with it.
    pub end: Option<usize>,
    pub to: Option<usize>,
    pub markdown: Option<String>,
    pub row: Option<usize>,
    pub column: Option<usize>,
    pub text: Option<String>,
    pub cells: Option<Vec<String>>,
}

fn apply(file: &mut Docfile, c: &Change, images: Images, names: &Names) -> Result<(), String> {
    let xml = file.document().to_string();
    let body = Body::new(&xml)?;
    let t = &body.t;
    let count = body.blocks.len();
    let number = |i: usize| -> Result<usize, String> {
        match count {
            _ if i < count => Ok(i),
            0 => Err("The document has no parts: insert some at index 0.".into()),
            _ => Err(format!("There is no part {i}: the document has parts 0 to {}.", count - 1)),
        }
    };
    let w = &names.w;
    let spacer = format!("<{w}p/>");
    let range = || -> Result<(usize, usize), String> {
        let first = number(c.index)?;
        let last = number(c.end.unwrap_or(c.index))?;
        if last < first {
            return Err("`end` is before `index`.".into());
        }
        Ok((first, last))
    };
    let span = |first: usize, last: usize| t.nodes[body.blocks[first]].start..t.nodes[body.blocks[last]].end;
    let what = |first: usize, last: usize| if first == last { format!("Part {first}") } else { format!("Parts {first} to {last}") };
    let styles = Styles::read(file.styles.xml.as_deref())?;
    let numbering = Numbering::read(file.numbering.xml.as_deref())?;
    let neighbour = |at: usize| -> Option<Neighbour> {
        let p = *body.blocks.get(at)?;
        if t.local(p) != "p" || heading_level(t, p, &styles).is_some() {
            return None;
        }
        let (num, level) = numbering_of(t, p, &styles)?;
        Some(Neighbour { ordered: numbering.ordered(&num, level)?, style: t.val(p, &["pPr", "pStyle"]).map(str::to_string), num })
    };
    let markdown = || c.markdown.as_deref().ok_or("`markdown` is missing.");
    // Two tables that touch become one in Word, and a body should not end with one.
    let left_behind = |first: usize, last: usize| {
        let needed = first.checked_sub(1).is_some_and(|b| body.is_table(b)) && (last + 1 == count || body.is_table(last + 1));
        if needed { spacer.clone() } else { String::new() }
    };
    // `f` between the part `before` and the part `next`, with the empty paragraphs that tables need.
    let fitted = |f: &Fragment, before: Option<usize>, next: usize| {
        let mut out = String::new();
        if f.starts_with_table && before.is_some_and(|b| body.is_table(b)) {
            out.push_str(&spacer);
        }
        out.push_str(&f.xml);
        if f.ends_with_table && (next >= count || body.is_table(next)) {
            out.push_str(&spacer);
        }
        out
    };

    let mut splices = Splices::new();
    match c.action {
        Action::Insert => {
            if c.index > count {
                return Err(format!("`index` can be 0 to {count}, where {count} is the end."));
            }
            let before = c.index.checked_sub(1);
            let near = before.and_then(neighbour).or_else(|| neighbour(c.index));
            let f = render(file, markdown()?, images, names, text_width(&body), near)?;
            let new = fitted(&f, before, c.index);
            let n = &t.nodes[body.body];
            if n.open == n.end {
                splices.push(t.append(&xml, body.body, &new));
            } else {
                let at = body.place(c.index);
                splices.push((at..at, new));
            }
        }
        Action::Replace => {
            let (first, last) = range()?;
            body.check(&span(first, last), &what(first, last))?;
            let before = first.checked_sub(1);
            let near = neighbour(first).or_else(|| before.and_then(neighbour)).or_else(|| neighbour(last + 1));
            let old = body.blocks[first];
            let plain_paragraph = first == last && t.local(old) == "p" && heading_level(t, old, &styles).is_none() && numbering_of(t, old, &styles).is_none();
            let keep = plain_paragraph.then(|| t.child(old, "pPr")).flatten().map(|p| t.without(&xml, p, &tracked));
            let mut f = render(file, markdown()?, images, names, text_width(&body), near)?;
            if let Some(keep) = keep {
                // Plain paragraphs keep the style and alignment of the one they replace.
                f.xml = f.xml.replace(&format!("<{w}p><{w}pPr></{w}pPr>"), &format!("<{w}p>{keep}"));
            }
            splices.push((span(first, last), fitted(&f, before, last + 1)));
        }
        Action::Delete => {
            let (first, last) = range()?;
            body.check(&span(first, last), &what(first, last))?;
            splices.push((span(first, last), left_behind(first, last)));
        }
        Action::Move => {
            let (first, last) = range()?;
            let to = c.to.ok_or("`to` is missing: the number of the part to put it before.")?;
            if to > count {
                return Err(format!("`to` can be 0 to {count}, where {count} is the end."));
            }
            if (first..=last + 1).contains(&to) {
                return Err("The parts are there already: `to` has to be before `index` or after `end` + 1.".into());
            }
            body.check(&span(first, last), &what(first, last))?;
            let moved = Fragment { xml: xml[span(first, last)].to_string(), starts_with_table: body.is_table(first), ends_with_table: body.is_table(last) };
            let at = body.place(to);
            splices.push((span(first, last), left_behind(first, last)));
            splices.push((at..at, fitted(&moved, to.checked_sub(1), to)));
            splices.sort_by_key(|s| (s.0.start, s.0.end));
        }
        Action::SetCell | Action::InsertRow | Action::DeleteRow => {
            let index = number(c.index)?;
            let tbl = body.blocks[index];
            if t.local(tbl) != "tbl" {
                return Err(format!("Part {index} is not a table."));
            }
            let rows = table_rows(t, tbl);
            let row = c.row.ok_or("`row` is missing.")?;
            let no_row = || format!("Part {index} has rows 0 to {}.", rows.len().saturating_sub(1));
            match c.action {
                Action::SetCell => {
                    let (_, _, cells) = rows.get(row).ok_or_else(no_row)?;
                    let column = c.column.ok_or("`column` is missing.")?;
                    let tc = *cells.get(column).ok_or_else(|| format!("Row {row} has columns 0 to {}.", cells.len().saturating_sub(1)))?;
                    if vmerge(t, tc) == Some("continue") {
                        return Err("This cell is merged into the one above: set that one.".into());
                    }
                    if t.all(tc).any(|i| matches!(t.local(i), "tbl" | "drawing" | "pict" | "object")) {
                        return Err("This cell holds an image or a table, which new text would remove. Change its words with edit_document, or replace the whole table.".into());
                    }
                    let n = &t.nodes[tc];
                    body.check(&(n.open..n.close), "This cell")?;
                    let text = c.text.as_deref().ok_or("`text` is missing.")?;
                    let new = cell_paragraphs(file, names, text, t, &xml, t.find(tc, "p"), images)?;
                    let tcpr = t.child(tc, "tcPr").map_or("", |p| t.xml(&xml, p));
                    splices.push((n.start..n.end, format!("<{w}tc>{tcpr}{new}</{w}tc>")));
                }
                Action::InsertRow => {
                    if row > rows.len() || rows.is_empty() {
                        return Err(format!("`row` can be 0 to {}, where {} is the end.", rows.len(), rows.len()));
                    }
                    if rows.len() >= MAX_ROWS {
                        return Err("The table has too many rows.".into());
                    }
                    // The new row looks like the one above, unless that is the header.
                    let header = |i: usize| t.path(rows[i].1, &["trPr", "tblHeader"]).is_some() || i == 0;
                    let like = match row.checked_sub(1) {
                        Some(above) if !header(above) || row == rows.len() => above,
                        _ => row.min(rows.len() - 1),
                    };
                    let (_, tr, cells) = &rows[like];
                    let given = c.cells.as_deref().unwrap_or_default();
                    if given.len() > cells.len() {
                        return Err(format!("A row of this table has {} cells.", cells.len()));
                    }
                    // Columns that are merged across the place of the new row stay merged.
                    let merged: HashSet<usize> = rows.get(row).map_or_else(HashSet::new, |(_, tr, cells)| {
                        cells.iter().zip(columns(t, *tr, cells)).filter(|(c, _)| vmerge(t, **c) == Some("continue")).map(|c| c.1).collect()
                    });
                    let mut new = format!("<{w}tr>");
                    for p in t.children(*tr) {
                        match t.local(p) {
                            "tblPrEx" => new.push_str(&t.without(&xml, p, &tracked)),
                            "trPr" => new.push_str(&t.without(&xml, p, &|l| tracked(l) || l == "tblHeader" && row > 0)),
                            _ => {}
                        }
                    }
                    for (i, (tc, column)) in cells.iter().zip(columns(t, *tr, cells)).enumerate() {
                        let mut tcpr = t.child(*tc, "tcPr").map_or(String::new(), |p| t.without(&xml, p, &|l| tracked(l) || l == "vMerge"));
                        if merged.contains(&column) {
                            tcpr = with_vmerge(&tcpr, w, &format!("<{w}vMerge/>"));
                        }
                        let text = given.get(i).map_or("", String::as_str);
                        let p = cell_paragraphs(file, names, text, t, &xml, t.find(*tc, "p"), images)?;
                        let _ = write!(new, "<{w}tc>{tcpr}{p}</{w}tc>");
                    }
                    let _ = write!(new, "</{w}tr>");
                    let at = match rows.get(row) {
                        Some(r) => t.nodes[r.0].start,
                        None => t.nodes[rows[rows.len() - 1].0].end,
                    };
                    splices.push((at..at, new));
                }
                _ => {
                    let (top, tr, cells) = rows.get(row).ok_or_else(no_row)?;
                    if rows.len() == 1 {
                        return Err("That is the only row. Delete the whole table instead.".into());
                    }
                    // A content control with nothing but this row goes with it.
                    let gone = if rows.iter().filter(|r| r.0 == *top).count() == 1 { *top } else { *tr };
                    let gone = t.nodes[gone].start..t.nodes[gone].end;
                    body.check(&gone, "This row")?;
                    splices.push((gone, String::new()));
                    // A merge that started in this row now starts in the next.
                    if let Some((_, next, below)) = rows.get(row + 1) {
                        let started: HashSet<usize> = cells.iter().zip(columns(t, *tr, cells)).filter(|(c, _)| vmerge(t, **c) == Some("restart")).map(|c| c.1).collect();
                        for (tc, column) in below.iter().zip(columns(t, *next, below)) {
                            if started.contains(&column) && vmerge(t, *tc) == Some("continue") {
                                let m = t.path(*tc, &["tcPr", "vMerge"]).ok_or(BAD)?;
                                splices.push((t.nodes[m].start..t.nodes[m].end, format!("<{w}vMerge {}val=\"restart\"/>", names.wa)));
                            }
                        }
                    }
                }
            }
        }
    }
    let new = splice(&xml, 0..xml.len(), &splices);
    if new.len() > MAX_PART {
        return Err("The document would become too large.".into());
    }
    if !Body::new(&new)?.keeps_a_paragraph() {
        return Err("A document has to keep at least one paragraph outside of tables.".into());
    }
    (file.doc.xml, file.doc.changed) = (Some(new), true);
    Ok(())
}

/// Make the changes one after another. Returns the new file and how many parts it has.
pub fn edit(bytes: &[u8], changes: &[Change], images: Images) -> Result<(Vec<u8>, usize), String> {
    if changes.is_empty() || changes.len() > MAX_CHANGES {
        return Err(format!("Give 1 to {MAX_CHANGES} changes."));
    }
    let mut markdown = 0;
    for c in changes {
        let length = c.markdown.as_ref().map_or(0, String::len);
        markdown += length;
        if length > MAX_MARKDOWN || markdown > MAX_ALL_MARKDOWN {
            return Err("The Markdown is too long. Add it in several calls.".into());
        }
        if c.cells.as_ref().is_some_and(|c| c.len() > 63) {
            return Err("A row can't have more than 63 cells.".into());
        }
    }
    let mut file = Docfile::open(bytes)?;
    file.drawing_ids()?;
    // Declarations on the root are added before any place in the document is looked up.
    let mut xml = file.document().to_string();
    let names = namespaces(&mut xml)?;
    file.doc.xml = Some(xml);
    let loaded = std::cell::Cell::new(0usize);
    let images = |url: &str| {
        let bytes = images(url)?;
        loaded.set(loaded.get().saturating_add(bytes.len()));
        (loaded.get() <= MAX_PICTURE_BYTES).then_some(bytes)
    };
    for (i, c) in changes.iter().enumerate() {
        apply(&mut file, c, &images, &names).map_err(|e| format!("Change {} ({:?}): {e} Nothing was changed.", i + 1, c.action))?;
    }
    let parts = Body::new(file.document())?.blocks.len();
    Ok((file.save(bytes.len())?, parts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const NO_IMAGES: Images = &|_| None;
    const HEAD: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";

    fn png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==").unwrap()
    }

    fn zipped(list: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, text) in list {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    /// A bare package: no styles, numbering or relationships.
    fn bare(body: &str) -> Vec<u8> {
        document(&format!("<w:document {HEAD}><w:body>{body}</w:body></w:document>"))
    }

    fn document(xml: &str) -> Vec<u8> {
        zipped(&[("[Content_Types].xml", "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/></Types>"), ("word/document.xml", xml)])
    }

    fn p(text: &str) -> String {
        format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>")
    }

    fn part(bytes: &[u8], name: &str) -> String {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut s = String::new();
        zip.by_name(name).unwrap_or_else(|_| panic!("no {name}")).read_to_string(&mut s).unwrap();
        s
    }

    fn main(bytes: &[u8]) -> String {
        part(bytes, "word/document.xml")
    }

    /// Every XML part is well-formed, with every prefix declared, and its relationships lead somewhere.
    fn sound(bytes: &[u8]) {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let names: Vec<String> = zip.file_names().map(|n| n.unwrap().into_owned()).collect();
        for name in &names {
            if !(name.ends_with(".xml") || name.ends_with(".rels")) {
                continue;
            }
            let mut s = String::new();
            zip.by_name(name).unwrap().read_to_string(&mut s).unwrap();
            let mut r = quick_xml::NsReader::from_str(&s);
            loop {
                match r.read_resolved_event().unwrap_or_else(|e| panic!("{name}: {e}")) {
                    (ns, quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e)) => {
                        assert!(!matches!(ns, quick_xml::name::ResolveResult::Unknown(_)), "{name}: {:?}", e.name());
                        e.attributes().for_each(|a| {
                            let a = a.unwrap_or_else(|e| panic!("{name}: {e}"));
                            assert!(!matches!(r.resolver().resolve_attribute(a.key).0, quick_xml::name::ResolveResult::Unknown(_)), "{name}: {:?}", a.key);
                        });
                    }
                    (_, quick_xml::events::Event::Eof) => break,
                    _ => {}
                }
            }
        }
        if names.iter().any(|n| n == "word/_rels/document.xml.rels") {
            for (_, target) in relationships(&part(bytes, "word/_rels/document.xml.rels")).unwrap() {
                assert!(names.contains(&resolve("word", &target)), "{target}");
            }
        }
    }

    fn changes(v: Value) -> Vec<Change> {
        serde_json::from_value(v).unwrap()
    }

    fn run(bytes: &[u8], v: Value) -> Vec<u8> {
        let images = |src: &str| (src == "pic.png").then(png);
        let out = edit(bytes, &changes(v), &images).unwrap().0;
        sound(&out);
        out
    }

    fn refused(bytes: &[u8], v: Value) -> String {
        edit(bytes, &changes(v), NO_IMAGES).unwrap_err()
    }

    fn texts(bytes: &[u8]) -> Vec<String> {
        read(bytes).unwrap().into_iter().map(|b| b.text.unwrap_or_else(|| format!("{:?}", b.rows.unwrap_or_default()))).collect()
    }

    const DOC: &str = "# Title\n\nFirst para.\n\n- one\n- two\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n1. x\n2. y\n\nLast.\n";

    fn made() -> Vec<u8> {
        docx("", DOC, NO_IMAGES).unwrap()
    }

    #[test]
    fn a_cell_with_an_image_or_table_is_not_overwritten() {
        for inner in ["<w:p><w:r><w:drawing/></w:r></w:p>".to_string(), format!("<w:tbl><w:tr><w:tc>{0}</w:tc></w:tr></w:tbl>{0}", p("in"))] {
            let bytes = bare(&format!("<w:tbl><w:tr><w:tc>{inner}</w:tc></w:tr></w:tbl>{}", p("after")));
            let why = refused(&bytes, json!([{ "action": "set_cell", "index": 0, "row": 0, "column": 0, "text": "x" }]));
            assert!(why.contains("holds an image or a table"), "{why}");
        }
    }

    #[test]
    fn parts_are_listed_with_their_kind() {
        let blocks = read(&made()).unwrap();
        let kinds: Vec<_> = blocks.iter().map(|b| (b.kind, b.level)).collect();
        assert_eq!(kinds, [("heading", Some(1)), ("paragraph", None), ("list item", Some(0)), ("list item", Some(0)), ("table", None), ("paragraph", None), ("list item", Some(0)), ("list item", Some(0)), ("paragraph", None)]);
        assert_eq!(blocks[0].style.as_deref(), Some("heading 1"));
        assert_eq!(blocks[4].rows.as_ref().unwrap(), &[["A", "B"], ["1", "2"]]);
        assert_eq!(blocks[8].text.as_deref(), Some("Last."));
        let image = docx("", "![a](pic.png)\n\nx &amp; <y>", &|_| Some(png())).unwrap();
        assert_eq!(read(&image).unwrap()[0].kind, "image");
    }

    #[test]
    fn parts_are_inserted_replaced_moved_and_deleted_in_turn() {
        let out = run(&made(), json!([
            { "action": "insert", "index": 1, "markdown": "## Sub **bold** & <x>" },
            { "action": "replace", "index": 2, "markdown": "New first.\n\nAnd [a link](https://example.org/q?a=1&b=2)." },
            { "action": "delete", "index": 4, "end": 5 },
            { "action": "move", "index": 0, "to": 7 },
            { "action": "insert", "index": 9, "markdown": "At the end." },
        ]));
        let got = texts(&out);
        assert_eq!(got[..4], ["Sub bold & <x>", "New first.", "And a link.", "[[\"A\", \"B\"], [\"1\", \"2\"]]"], "{got:?}");
        assert_eq!(got[6..], ["Title", "y", "Last.", "At the end."], "{got:?}");
        let xml = main(&out);
        assert!(xml.ends_with("</w:sectPr></w:body></w:document>") && xml.contains("<w:pStyle w:val=\"Heading2\"/>") && xml.contains("<w:hyperlink r:id="), "{xml}");
        assert!(part(&out, "word/_rels/document.xml.rels").contains("Target=\"https://example.org/q?a=1&amp;b=2\" TargetMode=\"External\""));
    }

    #[test]
    fn what_is_not_touched_stays_byte_for_byte() {
        let odd = "<w:p w14:paraId=\"1A\" xmlns:w14=\"urn:x\"><w:pPr><w:jc   w:val='center'/></w:pPr><w:r><w:t>keep &#x41; me</w:t></w:r></w:p><!-- note -->";
        let bytes = bare(&format!("{odd}{}<w:sectPr/>", p("change me")));
        let out = run(&bytes, json!([{ "action": "replace", "index": 1, "markdown": "changed" }]));
        assert!(main(&out).contains(odd), "{}", main(&out));
        let out = run(&made(), json!([{ "action": "delete", "index": 1 }]));
        let raw = |b: &[u8], name: &str| {
            let mut zip = ZipArchive::new(Cursor::new(b.to_vec())).unwrap();
            let i = zip.index_for_name(name).unwrap();
            let mut v = Vec::new();
            zip.by_index_raw(i).unwrap().read_to_end(&mut v).unwrap();
            v
        };
        let before = made();
        for name in ["word/styles.xml", "word/numbering.xml", "word/settings.xml", "[Content_Types].xml", "word/_rels/document.xml.rels"] {
            assert_eq!(raw(&before, name), raw(&out, name), "{name}");
        }
    }

    #[test]
    fn a_bare_document_gets_the_styles_and_lists_it_needs() {
        let bytes = bare(&format!("{}<w:sectPr/>", p("Start")));
        let out = run(&bytes, json!([{ "action": "insert", "index": 1,
            "markdown": "# Head\n\n- a\n  - b\n\n3. c\n4. d\n\n> quoted\n\n`code` and [l](https://e.org)\n\n```\nx\n```\n\n| h |\n|---|\n| v |\n\n![p](pic.png)" }]));
        let styles = part(&out, "word/styles.xml");
        for id in ["Heading1", "ListParagraph", "Quote", "CodeChar", "Code", "Hyperlink", "TableGrid"] {
            assert!(styles.contains(&format!("w:styleId=\"{id}\"")), "{id}: {styles}");
        }
        assert!(!styles.contains("docDefaults") && !styles.contains("w:default"), "{styles}");
        let numbering = part(&out, "word/numbering.xml");
        assert!(numbering.rfind("<w:abstractNum ").unwrap() < numbering.find("<w:num ").unwrap(), "{numbering}");
        assert!(numbering.contains("<w:startOverride w:val=\"3\"/>"));
        let types = part(&out, "[Content_Types].xml");
        assert!(types.contains("/word/styles.xml") && types.contains("/word/numbering.xml") && types.contains("Extension=\"png\""), "{types}");
        assert!(main(&out).contains("xmlns:r=") && main(&out).contains("<w:drawing>"));
        let kinds: Vec<_> = read(&out).unwrap().iter().map(|b| b.kind).collect();
        assert_eq!(kinds, ["paragraph", "heading", "list item", "list item", "list item", "list item", "paragraph", "paragraph", "paragraph", "table", "image"]);
        // A second time nothing is added twice.
        let again = run(&out, json!([{ "action": "insert", "index": 0, "markdown": "# More\n\n- z\n\n![p](pic.png)" }]));
        assert_eq!(part(&again, "word/styles.xml"), styles);
        assert_eq!(part(&again, "word/numbering.xml"), numbering);
        let xml = main(&again);
        assert!(xml.contains("<wp:docPr id=\"1\"") && xml.contains("<wp:docPr id=\"2\""), "{xml}");
        assert!(ZipArchive::new(Cursor::new(again)).unwrap().index_for_name("word/media/image2.png").is_some());
    }

    #[test]
    fn styles_are_found_by_name_in_localised_files_and_lists_are_joined() {
        let styles = format!("<w:styles {HEAD}><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"a\"><w:name w:val=\"Normal\"/></w:style><w:style w:type=\"paragraph\" w:styleId=\"berschrift1\"><w:name w:val=\"heading 1\"/></w:style><w:style w:type=\"character\" w:styleId=\"Code\"><w:name w:val=\"Other\"/></w:style></w:styles>");
        let numbering = format!("<w:numbering {HEAD}><w:abstractNum w:abstractNumId=\"7\"><w:lvl w:ilvl=\"0\"><w:numFmt w:val=\"decimal\"/></w:lvl></w:abstractNum><w:num w:numId=\"4\"><w:abstractNumId w:val=\"7\"/></w:num></w:numbering>");
        let item = "<w:p><w:pPr><w:pStyle w:val=\"a\"/><w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"4\"/></w:numPr></w:pPr><w:r><w:t>old item</w:t></w:r></w:p>";
        let bytes = zipped(&[
            ("[Content_Types].xml", "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>"),
            ("word/document.xml", &format!("<w:document {HEAD}><w:body>{item}{}</w:body></w:document>", p("end"))),
            ("word/styles.xml", &styles),
            ("word/numbering.xml", &numbering),
        ]);
        let out = run(&bytes, json!([{ "action": "insert", "index": 1, "markdown": "1. next" }, { "action": "insert", "index": 3, "markdown": "# H\n\n```\nc\n```\n\n1. fresh" }]));
        let xml = main(&out);
        assert!(xml.contains("berschrift1") && xml.contains("<w:pStyle w:val=\"Code1\"/>"), "{xml}");
        assert!(xml.contains("<w:pStyle w:val=\"a\"/><w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"4\"/></w:numPr></w:pPr><w:r><w:t xml:space=\"preserve\">next"), "{xml}");
        // The list after other text starts again, with the document's own numbers.
        // It has the document's look under a number of its own, so it doesn't count on from the old list.
        let numbering = part(&out, "word/numbering.xml");
        assert!(numbering.contains("<w:abstractNum w:abstractNumId=\"1\"><w:lvl w:ilvl=\"0\"><w:numFmt w:val=\"decimal\"/>"), "{numbering}");
        assert!(numbering.contains("<w:num w:numId=\"1\"><w:abstractNumId w:val=\"1\"/>"), "{numbering}");
        assert!(part(&out, "word/styles.xml").contains("<w:basedOn w:val=\"a\"/>"));
    }

    #[test]
    fn tables_are_edited_by_cell_and_row() {
        let out = run(&made(), json!([
            { "action": "set_cell", "index": 4, "row": 1, "column": 1, "text": "two **bold**\n- not a list" },
            { "action": "insert_row", "index": 4, "row": 2, "cells": ["3"] },
            { "action": "insert_row", "index": 4, "row": 0 },
            { "action": "delete_row", "index": 4, "row": 0 },
        ]));
        assert_eq!(read(&out).unwrap()[4].rows.as_ref().unwrap(), &[vec!["A", "B"], vec!["1", "two bold\n- not a list"], vec!["3", ""]]);
        assert_eq!(main(&out).matches("<w:tblHeader/>").count(), 1);
        assert!(refused(&made(), json!([{ "action": "set_cell", "index": 0, "row": 0, "column": 0, "text": "" }])).contains("not a table"));
        assert!(refused(&made(), json!([{ "action": "set_cell", "index": 4, "row": 9, "column": 0, "text": "" }])).contains("rows 0 to 1"));
        assert!(refused(&made(), json!([{ "action": "insert_row", "index": 4, "row": 1, "cells": ["1", "2", "3"] }])).contains("2 cells"));
    }

    #[test]
    fn merged_cells_stay_whole() {
        let cell = |m: &str, t: &str| format!("<w:tc><w:tcPr><w:tcW w:w=\"10\"/>{m}</w:tcPr>{}</w:tc>", p(t));
        let row = |m: &str, t: &str| format!("<w:tr>{}{}</w:tr>", cell(m, t), cell("", "x"));
        let bytes = bare(&format!("<w:tbl>{}{}{}</w:tbl>{}", row("<w:vMerge w:val=\"restart\"/>", "top"), row("<w:vMerge/>", ""), row("<w:vMerge/>", ""), p("after")));
        let out = run(&bytes, json!([{ "action": "insert_row", "index": 0, "row": 2 }]));
        assert_eq!(main(&out).matches("<w:vMerge/>").count(), 3, "{}", main(&out));
        let out = run(&bytes, json!([{ "action": "delete_row", "index": 0, "row": 0 }]));
        assert_eq!((main(&out).matches("w:val=\"restart\"").count(), main(&out).matches("<w:vMerge/>").count()), (1, 1));
        assert!(refused(&bytes, json!([{ "action": "set_cell", "index": 0, "row": 1, "column": 0, "text": "t" }])).contains("merged"));
    }

    #[test]
    fn tables_get_the_paragraphs_they_need() {
        let out = run(&made(), json!([{ "action": "insert", "index": 4, "markdown": "| n |\n|---|\n| 1 |" }, { "action": "insert", "index": 11, "markdown": "| m |\n|---|\n| 1 |" }]));
        let kinds: Vec<_> = read(&out).unwrap().iter().map(|b| b.kind).collect();
        assert_eq!(kinds[4..7], ["table", "paragraph", "table"]);
        assert_eq!(kinds[kinds.len() - 2..], ["table", "paragraph"]);
        // Deleting what keeps two tables apart leaves an empty paragraph.
        let out = run(&out, json!([{ "action": "delete", "index": 5 }]));
        assert_eq!(read(&out).unwrap()[5].kind, "paragraph");
    }

    #[test]
    fn what_would_break_the_file_is_refused() {
        let section = format!("{}<w:p><w:pPr><w:sectPr/></w:pPr></w:p>{}<w:sectPr/>", p("a"), p("b"));
        let bookmark = "<w:p><w:bookmarkStart w:id=\"1\" w:name=\"n\"/></w:p><w:p><w:bookmarkEnd w:id=\"1\"/></w:p><w:p/>";
        let comment = "<w:p><w:commentRangeStart w:id=\"2\"/></w:p><w:p><w:commentRangeEnd w:id=\"2\"/><w:r><w:commentReference w:id=\"2\"/></w:r></w:p><w:p/>";
        let field = "<w:p><w:r><w:fldChar w:fldCharType=\"begin\"/></w:r></w:p><w:p/><w:p><w:r><w:fldChar w:fldCharType=\"end\"/></w:r></w:p><w:p/>";
        let changed = "<w:p><w:ins w:id=\"3\"><w:r><w:t>new</w:t></w:r></w:ins></w:p><w:p/>";
        let format = "<w:p><w:pPr><w:pPrChange w:id=\"4\"/></w:pPr></w:p><w:p/>";
        for (body, why) in [(section.as_str(), "section break"), (bookmark, "bookmark"), (comment, "comment"), (field, "field"), (changed, "tracked"), (format, "tracked")] {
            let index = usize::from(why == "section break");
            for action in [json!({ "action": "delete", "index": index }), json!({ "action": "replace", "index": index, "markdown": "x" }), json!({ "action": "move", "index": index, "to": 3 })] {
                let to_end = if why == "tracked" { json!({ "action": "move", "index": 0, "to": 2 }) } else { action.clone() };
                let action = if why == "tracked" && action["action"] == "move" { to_end } else { action };
                let e = refused(&bare(body), json!([action]));
                assert!(e.contains(why) && e.contains("Nothing was changed"), "{why}: {e}");
            }
        }
        // All of a pair can go.
        for body in [bookmark, comment, field] {
            run(&bare(body), json!([{ "action": "delete", "index": 0, "end": if body == field { 2 } else { 1 } }]));
        }
        assert!(refused(&bare(&p("a")), json!([{ "action": "delete", "index": 0 }])).contains("at least one paragraph"));
        for (c, why) in [
            (json!({ "action": "delete", "index": 9 }), "no part 9"),
            (json!({ "action": "delete", "index": 1, "end": 0 }), "before"),
            (json!({ "action": "move", "index": 1, "to": 2 }), "there already"),
            (json!({ "action": "insert", "index": 1 }), "`markdown`"),
            (json!({ "action": "insert", "index": 1, "markdown": " " }), "empty"),
            (json!({ "action": "insert", "index": 1, "markdown": "a[^1]\n\n[^1]: b" }), "Footnotes"),
        ] {
            let e = refused(&made(), json!([c]));
            assert!(e.contains(why), "{e}");
        }
        assert!(refused(&made(), json!([])).contains("1 to 100"));
        assert!(refused(&made(), json!([{ "action": "insert", "index": 0, "markdown": "x".repeat(MAX_MARKDOWN + 1) }])).contains("too long"));
    }

    #[test]
    fn content_controls_are_one_part() {
        let sdt = format!("<w:sdt><w:sdtPr/><w:sdtContent>{}{}</w:sdtContent></w:sdt>", p("in"), p("control"));
        let bytes = bare(&format!("{sdt}{}", p("after")));
        let blocks = read(&bytes).unwrap();
        assert_eq!((blocks.len(), blocks[0].kind, blocks[0].text.as_deref()), (2, "other", Some("in\ncontrol")));
        let out = run(&bytes, json!([{ "action": "move", "index": 0, "to": 2 }]));
        assert!(main(&out).contains(&format!("{}{sdt}", p("after"))));
    }

    #[test]
    fn any_prefix_works() {
        for (root, prefix) in [("xmlns:x=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"", "x:"), ("xmlns=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"", ""), ("xmlns:w=\"http://purl.oclc.org/ooxml/wordprocessingml/main\"", "w:")] {
            let xml = format!("\u{feff}<?xml version=\"1.0\"?><{prefix}document {root}><{prefix}body><{prefix}p><{prefix}r><{prefix}t>hi</{prefix}t></{prefix}r></{prefix}p></{prefix}body></{prefix}document>");
            let out = run(&document(&xml), json!([{ "action": "insert", "index": 1, "markdown": "# H\n\n- **b** [l](https://e.org)\n\n| a |\n|---|\n| 1 |\n\n![p](pic.png)" },
                { "action": "set_cell", "index": 3, "row": 0, "column": 0, "text": "z" }]));
            let xml = main(&out);
            assert!(xml.contains(&format!("<{prefix}tbl>")), "{xml}");
            assert_eq!(texts(&out)[..3], ["hi", "H", "b l"]);
            assert_eq!(read(&out).unwrap()[3].rows.as_ref().unwrap()[0], ["z"]);
        }
        let empty = document(&format!("<w:document {HEAD}><w:body/></w:document>"));
        assert_eq!(texts(&run(&empty, json!([{ "action": "insert", "index": 0, "markdown": "first" }]))), ["first"]);
    }

    #[test]
    fn damaged_and_hostile_files_are_refused() {
        let deep = format!("{}{}", "<w:sdt>".repeat(100_000), "</w:sdt>".repeat(100_000));
        for bytes in [
            b"not a zip".to_vec(),
            zipped(&[("a.txt", "x")]),
            bare("<w:p>"),
            bare(&deep),
            document("<!DOCTYPE x [<!ENTITY a \"aaaa\">]><w:document/>"),
            document(""),
            document("<a/><b/>"),
            document(&format!("<w:document {HEAD}/>")),
            bare("<w:p a=\"1\" a=\"2\"/>"),
        ] {
            assert!(read(&bytes).is_err());
            assert!(edit(&bytes, &changes(json!([{ "action": "insert", "index": 0, "markdown": "x" }])), NO_IMAGES).is_err());
        }
        // Styles that build on each other, and huge numbers, end.
        let styles = format!("<w:styles {HEAD}><w:style w:styleId=\"a\"><w:basedOn w:val=\"a\"/></w:style></w:styles>");
        let odd = "<w:tbl><w:tr><w:tc><w:tcPr><w:gridSpan w:val=\"99999999999999999999\"/></w:tcPr><w:p/></w:tc></w:tr></w:tbl><w:p><w:pPr><w:pStyle w:val=\"a\"/></w:pPr></w:p>";
        let bytes = zipped(&[("[Content_Types].xml", "<Types/>"), ("word/document.xml", &format!("<w:document {HEAD}><w:body>{odd}</w:body></w:document>")), ("word/styles.xml", &styles)]);
        assert_eq!(read(&bytes).unwrap().len(), 2);
        run(&bytes, json!([{ "action": "insert_row", "index": 0, "row": 1 }]));
    }
}
