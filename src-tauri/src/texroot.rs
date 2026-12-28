//! LaTeX projects: which document a `.tex` file belongs to, and what that document contains.
//!
//! A document is a main file (with `\documentclass`) and everything it reaches through `\input`,
//! `\include`, `\subfile`, `\import` and the like. `Index` holds what is needed of every `.tex`
//! file of a library; `resolve` picks the main file of one of them, in this order:
//!
//! 1. a `% !TEX root` comment in the file,
//! 2. the main file chosen by hand (`Choice`, kept in the settings),
//! 3. a document that includes the file,
//! 4. the parent named by `\documentclass[parent]{subfiles}`,
//! 5. the file itself, if it is a document,
//! 6. the nearest main file in its folder or the folders above, though it doesn't include it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use notedeck_types::{LatexFile, LatexHeading, LatexOutline, SourceLoc};

use crate::library::is_hidden;

const MAX_FILES: usize = 4000;
const MAX_BYTES: u64 = 2 * 1024 * 1024;
const MAX_DEPTH: usize = 10;
/// How long the list of files is reused before the library is walked again.
const WALK_EVERY: Duration = Duration::from_secs(20);
/// Main files offered in the menu.
const MAX_CANDIDATES: usize = 12;

// ------------------------------------------------------------------ scanning

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// `dir` is the first argument of `\import` and friends, or empty.
    Include { cmd: String, dir: String, name: String },
    Heading { level: u8, text: String },
    /// `\begin{abstract}` or `\abstract{…}`.
    Abstract,
    /// `\bibliography` / `\addbibresource` names, as written.
    Bib(String),
    Label(String),
    /// Key of a `\bibitem`.
    BibItem(String),
    BeginDocument,
    EndDocument,
    Class { name: String, option: String },
}

/// Text without `%` comments (a `\%` is kept). Line numbers don't change.
fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let b = line.as_bytes();
        let mut cut = b.len();
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'\\' => i += 2,
                b'%' => {
                    cut = i;
                    break;
                }
                _ => i += 1,
            }
        }
        out.push_str(&line[..cut.min(line.len())]);
        out.push('\n');
    }
    out
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// The `open…close` group at `i` (after white space), nesting respected: (content, end).
fn group(s: &str, i: usize, open: u8, close: u8) -> Option<(&str, usize)> {
    let b = s.as_bytes();
    let i = skip_ws(b, i);
    if b.get(i) != Some(&open) {
        return None;
    }
    let mut depth = 0usize;
    let mut j = i;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 1,
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some((s[i + 1..j].trim(), j + 1));
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

/// `{...}` at `i`, after an optional `[...]`.
fn brace_arg(s: &str, i: usize) -> Option<(&str, usize)> {
    let i = group(s, i, b'[', b']').map_or(i, |(_, end)| end);
    group(s, i, b'{', b'}')
}

/// A usable file name: no macros or macro parameters.
fn plain(name: &str) -> bool {
    !name.is_empty() && !name.contains(['\\', '#', '{', '}'])
}

/// Commands that stand for a character.
const SYMBOLS: &[(&str, &str)] = &[
    ("LaTeX", "LaTeX"), ("TeX", "TeX"), ("BibTeX", "BibTeX"),
    ("ss", "ß"), ("ae", "æ"), ("AE", "Æ"), ("oe", "œ"), ("OE", "Œ"), ("o", "ø"), ("O", "Ø"), ("aa", "å"), ("AA", "Å"),
    ("l", "ł"), ("L", "Ł"), ("i", "ı"), ("j", "ȷ"),
    ("dots", "…"), ("ldots", "…"), ("textellipsis", "…"), ("textendash", "–"), ("textemdash", "—"), ("textbackslash", "\\"),
    ("textasciitilde", "~"), ("textunderscore", "_"), ("S", "§"), ("copyright", "©"), ("textregistered", "®"), ("texttrademark", "™"),
    ("quad", " "), ("qquad", " "), ("newline", " "), ("linebreak", " "),
    ("alpha", "α"), ("beta", "β"), ("gamma", "γ"), ("delta", "δ"), ("epsilon", "ε"), ("varepsilon", "ε"), ("zeta", "ζ"), ("eta", "η"),
    ("theta", "θ"), ("kappa", "κ"), ("lambda", "λ"), ("mu", "μ"), ("nu", "ν"), ("xi", "ξ"), ("pi", "π"), ("rho", "ρ"), ("sigma", "σ"),
    ("tau", "τ"), ("phi", "φ"), ("varphi", "φ"), ("chi", "χ"), ("psi", "ψ"), ("omega", "ω"),
    ("Gamma", "Γ"), ("Delta", "Δ"), ("Theta", "Θ"), ("Lambda", "Λ"), ("Pi", "Π"), ("Sigma", "Σ"), ("Phi", "Φ"), ("Psi", "Ψ"), ("Omega", "Ω"),
    ("times", "×"), ("cdot", "·"), ("pm", "±"), ("to", "→"), ("rightarrow", "→"), ("infty", "∞"), ("leq", "≤"), ("geq", "≥"), ("approx", "≈"),
];

/// The combining character of an accent command such as `\'` or `\c`.
fn accent(cmd: &str) -> Option<char> {
    Some(match cmd {
        "`" => '\u{300}',
        "'" => '\u{301}',
        "^" => '\u{302}',
        "~" => '\u{303}',
        "=" => '\u{304}',
        "u" => '\u{306}',
        "." => '\u{307}',
        "\"" => '\u{308}',
        "r" => '\u{30a}',
        "H" => '\u{30b}',
        "v" => '\u{30c}',
        "d" => '\u{323}',
        "c" => '\u{327}',
        "k" => '\u{328}',
        _ => return None,
    })
}

/// What an accent at `i` goes on: a group, a command such as `\i`, or one character.
fn accent_base(s: &str, i: usize) -> Option<(String, usize)> {
    if let Some((g, end)) = group(s, i, b'{', b'}') {
        return Some((clean_heading(g), end));
    }
    let i = skip_ws(s.as_bytes(), i);
    let c = s[i..].chars().next()?;
    let end = i + c.len_utf8() + if c == '\\' { s[i + 1..].bytes().take_while(u8::is_ascii_alphabetic).count() } else { 0 };
    Some((clean_heading(&s[i..end]), end))
}

/// Heading text for display: commands removed, their arguments kept.
fn clean_heading(s: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    let b = s.as_bytes();
    while i < b.len() {
        match b[i] {
            b'\\' => {
                let n = s[i + 1..].bytes().take_while(u8::is_ascii_alphabetic).count();
                let cmd = &s[i + 1..i + 1 + n];
                i += 1 + n;
                let name = if n > 0 { cmd } else { s[i..].chars().next().map_or("", |c| &s[i..i + c.len_utf8()]) };
                if let Some(mark) = accent(name) {
                    if let Some((base, end)) = accent_base(s, i + name.len() - n) {
                        let mut chars = base.chars();
                        if let Some(c) = chars.next() {
                            out.push(match c { 'ı' => 'i', 'ȷ' => 'j', c => c });
                            out.push(mark);
                        }
                        out.push_str(chars.as_str());
                        i = end;
                    } else {
                        i += name.len() - n;
                    }
                    continue;
                }
                if let Some((_, text)) = SYMBOLS.iter().find(|(c, _)| *c == cmd) {
                    out.push_str(text);
                    i = skip_ws(b, i);
                    continue;
                }
                match cmd {
                    "" => {
                        i += name.len();
                        match name {
                            // A line break, with an optional distance.
                            "\\" => {
                                out.push(' ');
                                i = group(s, i, b'[', b']').map_or(i, |(_, end)| end);
                            }
                            // Spaces, then what doesn't print: `\-`, `\/`, `\(`…
                            "," | ";" | ":" | ">" | " " | "\n" => out.push(' '),
                            "!" | "-" | "/" | "@" | "(" | ")" | "[" | "]" => {}
                            // An escaped character such as `\&`.
                            _ => out.push_str(name),
                        }
                    }
                    // The second argument is the plain-text version.
                    "texorpdfstring" => {
                        if let Some((_, end)) = group(s, i, b'{', b'}') {
                            if let Some((plain, end2)) = group(s, end, b'{', b'}') {
                                out.push_str(&clean_heading(plain));
                                i = end2;
                            }
                        }
                    }
                    // Not part of the text; of `\textcolor{red}{x}` and the like, only the first argument.
                    "label" | "footnote" | "footnotetext" | "footnotemark" | "thanks" | "index" | "vspace" | "hspace" | "phantomsection" | "addtocounter" | "setcounter"
                    | "cite" | "citep" | "citet" | "autocite" | "parencite" | "textcite" | "ref" | "eqref" | "cref" | "Cref" | "autoref" | "pageref"
                    | "includegraphics" | "color" | "textcolor" | "colorbox" | "href" | "raisebox" | "scalebox" | "foreignlanguage" | "fontsize" => {
                        if b.get(i) == Some(&b'*') {
                            i += 1;
                        }
                        i = group(s, i, b'[', b']').map_or(i, |(_, end)| end);
                        i = group(s, i, b'[', b']').map_or(i, |(_, end)| end);
                        i = group(s, i, b'{', b'}').map_or(i, |(_, end)| end);
                    }
                    "hyperref" => i = group(s, i, b'[', b']').map_or(i, |(_, end)| end),
                    _ => {}
                }
            }
            b'{' | b'}' | b'$' => i += 1,
            b'~' => {
                out.push(' ');
                i += 1;
            }
            _ => {
                let typed = [("---", "—"), ("--", "–"), ("``", "“"), ("''", "”")];
                if let Some((from, to)) = typed.iter().find(|(from, _)| s[i..].starts_with(from)) {
                    out.push_str(to);
                    i += from.len();
                    continue;
                }
                let c = s[i..].chars().next().unwrap_or(' ');
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

const VERBATIM: &[&str] = &["verbatim", "lstlisting", "minted", "Verbatim", "comment", "filecontents"];

/// Where the definition ends whose command `cmd` ends at `i`: a `\section` in it is no heading.
fn definition_end(s: &str, cmd: &str, i: usize) -> Option<usize> {
    let b = s.as_bytes();
    // `\name` or `{name}`.
    let target = |i: usize| {
        let j = skip_ws(b, i);
        if b.get(j) == Some(&b'\\') {
            return j + 1 + b[j + 1..].iter().take_while(|c| c.is_ascii_alphabetic() || **c == b'@').count();
        }
        group(s, i, b'{', b'}').map_or(i, |(_, end)| end)
    };
    let bodies = match cmd {
        "titleformat" | "titlespacing" => return Some(target(i)),
        "let" => {
            let j = skip_ws(b, target(i));
            return Some(target(if b.get(j) == Some(&b'=') { j + 1 } else { j }));
        }
        "def" | "gdef" | "edef" | "xdef" => {
            let j = target(i);
            let open = j + s[j..].find('{')?;
            return group(s, open, b'{', b'}').map(|(_, end)| end);
        }
        "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand" => 1,
        "newenvironment" | "renewenvironment" => 2,
        _ => return None,
    };
    let mut j = target(i);
    while let Some((_, end)) = group(s, j, b'[', b']') {
        j = end;
    }
    for _ in 0..bodies {
        j = group(s, j, b'{', b'}').map_or(j, |(_, end)| end);
    }
    Some(j)
}

/// What a LaTeX source declares, in order, with 1-based lines.
pub fn scan(src: &str) -> Vec<(u32, Event)> {
    let s = strip_comments(src);
    let b = s.as_bytes();
    let mut out: Vec<(u32, Event)> = Vec::new();
    let (mut line, mut counted) = (1u32, 0usize);
    let mut from = 0;
    // End of the macro definition around `pos`.
    let mut defined = 0;
    while let Some(pos) = s[from..].find('\\').map(|p| p + from) {
        line += b[counted..pos].iter().filter(|c| **c == b'\n').count() as u32;
        counted = pos;
        let name_len = b[pos + 1..].iter().take_while(|c| c.is_ascii_alphabetic()).count();
        let cmd = &s[pos + 1..pos + 1 + name_len];
        if cmd.is_empty() {
            // `\\`, `\{`, …: skip the escaped character too (it may be several bytes long).
            from = pos + 1 + s[pos + 1..].chars().next().map_or(0, char::len_utf8);
            continue;
        }
        let mut after = pos + 1 + name_len;
        if b.get(after) == Some(&b'*') {
            after += 1;
        }
        from = after;
        if let Some(end) = definition_end(&s, cmd, after) {
            defined = defined.max(end);
            continue;
        }
        let mut add = |e: Event| out.push((line, e));
        let level = match cmd {
            "part" => Some(0),
            "chapter" => Some(1),
            "section" => Some(2),
            "subsection" => Some(3),
            "subsubsection" => Some(4),
            "paragraph" => Some(5),
            "frametitle" => Some(5),
            _ => None,
        };
        if let Some(level) = level {
            if let Some((arg, _)) = brace_arg(&s, after).filter(|_| pos >= defined) {
                let text = clean_heading(arg);
                // `#1` appears in macro definitions; `\#` is a character.
                if !text.is_empty() && !arg.replace("\\#", "").contains('#') {
                    add(Event::Heading { level, text });
                }
            }
            continue;
        }
        match cmd {
            "abstract" if pos >= defined && b.get(skip_ws(b, after)) == Some(&b'{') => add(Event::Abstract),
            "verb" | "lstinline" => {
                let after = group(&s, after, b'[', b']').map_or(after, |(_, end)| end);
                if let Some((_, end)) = group(&s, after, b'{', b'}').filter(|_| cmd == "lstinline") {
                    from = end;
                } else if let Some(d) = s[after..].chars().next() {
                    let start = after + d.len_utf8();
                    from = s[start..].find(d).map_or(start, |e| start + e + d.len_utf8());
                }
            }
            "input" | "include" | "subfile" | "subfileinclude" => {
                if let Some((arg, end)) = brace_arg(&s, after) {
                    if plain(arg) {
                        add(Event::Include { cmd: cmd.into(), dir: String::new(), name: arg.into() });
                    }
                    from = end;
                } else if cmd == "input" && b.get(after).is_some_and(|c| *c == b' ') {
                    // TeX's own form: \input chapters/intro
                    let start = skip_ws(b, after);
                    let len = s[start..].find(|c: char| c.is_whitespace() || c == '\\' || c == '}').unwrap_or(0);
                    if plain(&s[start..start + len]) {
                        add(Event::Include { cmd: cmd.into(), dir: String::new(), name: s[start..start + len].into() });
                    }
                }
            }
            "import" | "subimport" | "inputfrom" | "includefrom" | "subinputfrom" | "subincludefrom" => {
                if let Some((dir, end)) = brace_arg(&s, after) {
                    from = end;
                    if let Some((file, end2)) = brace_arg(&s, end) {
                        if plain(file) && !dir.contains(['\\', '#']) {
                            add(Event::Include { cmd: cmd.into(), dir: dir.into(), name: file.into() });
                        }
                        from = end2;
                    }
                }
            }
            "bibliography" | "addbibresource" => {
                if let Some((arg, end)) = brace_arg(&s, after) {
                    for n in arg.split(',').map(str::trim).filter(|n| plain(n)) {
                        add(Event::Bib(n.into()));
                    }
                    from = end;
                }
            }
            "label" => {
                if let Some((arg, end)) = group(&s, after, b'{', b'}') {
                    add(Event::Label(arg.into()));
                    from = end;
                }
            }
            "bibitem" => {
                if let Some((arg, end)) = brace_arg(&s, after) {
                    add(Event::BibItem(arg.into()));
                    from = end;
                }
            }
            "documentclass" | "documentstyle" => {
                let option = group(&s, after, b'[', b']').map(|(o, _)| o.to_string()).unwrap_or_default();
                let name = brace_arg(&s, after).map(|(n, _)| n.to_string()).unwrap_or_default();
                add(Event::Class { name, option });
            }
            "begin" => {
                let Some((env, end)) = group(&s, after, b'{', b'}') else { continue };
                if env == "document" {
                    add(Event::BeginDocument);
                } else if env == "abstract" && pos >= defined {
                    add(Event::Abstract);
                } else if VERBATIM.contains(&env.trim_end_matches('*')) {
                    from = s[end..].find(&format!("\\end{{{env}}}")).map_or(s.len(), |e| end + e);
                } else if env == "frame" {
                    // \begin{frame}<1->[opts]{Title}; without a title the brace is body text.
                    let mut i = end;
                    while let Some((_, e)) = group(&s, i, b'[', b']').or_else(|| group(&s, i, b'<', b'>')) {
                        i = e;
                    }
                    if b.get(i) == Some(&b'{') {
                        if let Some((t, _)) = group(&s, i, b'{', b'}') {
                            let text = clean_heading(t);
                            if !text.is_empty() {
                                add(Event::Heading { level: 5, text });
                            }
                        }
                    }
                }
            }
            "end" => {
                if group(&s, after, b'{', b'}').is_some_and(|(env, _)| env == "document") {
                    add(Event::EndDocument);
                    break; // TeX reads nothing after this
                }
            }
            _ => {}
        }
    }
    out
}

/// Files a LaTeX source includes, as written: (directory prefix for `\import`, name).
#[cfg(test)]
pub fn includes(src: &str) -> Vec<(String, String)> {
    TexFile::parse(src).includes.into_iter().map(|i| (i.dir, i.name)).collect()
}

// ------------------------------------------------------------------ paths

/// Join and normalize '/'-separated paths; None if it leaves the library.
fn join(base_dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = if rel.starts_with('/') { vec![] } else { base_dir.split('/').filter(|p| !p.is_empty()).collect() };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

pub fn dir_of(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn with_tex(p: String) -> Vec<String> {
    if Path::new(&p).extension().is_some() {
        vec![p.clone(), format!("{p}.tex")]
    } else {
        vec![format!("{p}.tex")]
    }
}

/// `path` as seen from the folder `dir` ("../x" when it is outside).
pub fn relative_to(dir: &str, path: &str) -> String {
    let d: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    let p: Vec<&str> = path.split('/').collect();
    let same = d.iter().zip(&p).take_while(|(a, b)| a == b).count();
    let mut out: Vec<&str> = vec![".."; d.len() - same];
    out.extend(&p[same..]);
    out.join("/")
}

/// `dir` is `other` or one of the folders above it.
fn contains_dir(dir: &str, other: &str) -> bool {
    dir.is_empty() || dir == other || other.starts_with(&format!("{dir}/"))
}

fn levels(dir: &str) -> usize {
    dir.split('/').filter(|s| !s.is_empty()).count()
}

/// Folders between a file's folder and a main file's (or far away).
fn distance(main_dir: &str, file_dir: &str) -> usize {
    if contains_dir(main_dir, file_dir) {
        levels(file_dir) - levels(main_dir)
    } else {
        100
    }
}

// ------------------------------------------------------------------ index

#[derive(Debug, Clone, PartialEq)]
pub struct Include {
    pub cmd: String,
    pub dir: String,
    pub name: String,
}

/// What the index keeps of one `.tex` file.
#[derive(Debug, Clone, Default)]
pub struct TexFile {
    stamp: (u128, u64),
    /// Has a `\documentclass` or a `\begin{document}`.
    pub is_document: bool,
    /// Parent named by `\documentclass[parent]{subfiles}`, as written.
    pub subfile_of: Option<String>,
    /// `% !TEX root` and `% !TEX program`.
    pub magic: crate::latex::Magic,
    pub includes: Vec<Include>,
}

impl TexFile {
    pub fn parse(src: &str) -> Self {
        let mut f = TexFile { magic: crate::latex::parse_magic(src), ..Default::default() };
        for (_, e) in scan(src) {
            match e {
                Event::Include { cmd, dir, name } => f.includes.push(Include { cmd, dir, name }),
                Event::BeginDocument => f.is_document = true,
                Event::Class { name, option } => {
                    f.is_document = true;
                    if name == "subfiles" && plain(&option) {
                        f.subfile_of = Some(option);
                    }
                }
                _ => {}
            }
        }
        f
    }
}

/// A main file chosen by hand. `scope`: a folder with a trailing slash (all files whose document
/// is found there; "/" is the library root) or one file. An empty `main` means the file itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub scope: String,
    pub main: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolved {
    pub main: Option<String>,
    /// "magic", "file", "project" or "auto".
    pub how: &'static str,
    /// What automatic detection says.
    pub auto: Option<String>,
    /// The main file reaches the file (or is the file).
    pub included: bool,
}

/// Every `.tex` file of a library, by library-relative path.
#[derive(Debug, Clone, Default)]
pub struct Index {
    files: HashMap<String, Arc<TexFile>>,
}

fn tex_stamp(p: &Path) -> Option<(u128, u64)> {
    let m = std::fs::metadata(p).ok().filter(|m| m.is_file())?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((t.as_nanos(), m.len()))
}

fn read_tex(abs: &Path) -> Option<String> {
    std::fs::read(abs).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

impl Index {
    #[cfg(test)]
    pub fn build(library_root: &Path, old: Option<&Index>) -> Index {
        Self::build_to(library_root, old, MAX_DEPTH)
    }

    /// Walk the library (hidden folders skipped) to `depth`, reading only files that changed
    /// since `old`.
    fn build_to(library_root: &Path, old: Option<&Index>, depth: usize) -> Index {
        let mut files = HashMap::new();
        let walker = walkdir::WalkDir::new(library_root)
            .follow_links(false)
            .max_depth(depth)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !(is_hidden(&e.file_name().to_string_lossy()) || e.file_name() == "node_modules"));
        for e in walker.filter_map(|e| e.ok()) {
            if files.len() >= MAX_FILES {
                break;
            }
            let p = e.path();
            if !e.file_type().is_file() || !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("tex")) {
                continue;
            }
            let Some(rel) = crate::state::to_rel(library_root, p) else { continue };
            let known = old.and_then(|o| o.files.get(&rel));
            if let Some(f) = load(p, known) {
                files.insert(rel, f);
            }
        }
        Index { files }
    }

    /// Re-read the known files that changed, without looking for new ones.
    fn restat(&mut self, library_root: &Path) {
        self.files.retain(|rel, f| match load(&library_root.join(rel), Some(f)) {
            Some(new) => {
                *f = new;
                true
            }
            None => false,
        });
    }

    #[cfg(test)]
    pub fn from_texts(files: &[(&str, &str)]) -> Index {
        Index { files: files.iter().map(|(p, t)| (p.to_string(), Arc::new(TexFile::parse(t)))).collect() }
    }

    pub fn get(&self, rel: &str) -> Option<&TexFile> {
        self.files.get(rel).map(|f| f.as_ref())
    }

    /// The file an include names: TeX looks next to the main file first; the subfiles and
    /// import packages next to the including file.
    fn target(&self, main_dir: &str, here: &str, inc: &Include) -> Option<String> {
        let rel = if inc.dir.is_empty() { inc.name.clone() } else { format!("{}/{}", inc.dir.trim_end_matches('/'), inc.name) };
        let bases = if inc.cmd.starts_with("sub") { [here, main_dir] } else { [main_dir, here] };
        bases.iter().flat_map(|b| join(b, &rel).map(with_tex).unwrap_or_default()).find(|c| self.files.contains_key(c))
    }

    /// Files a main file reaches through its includes, itself included.
    pub fn reached(&self, main: &str) -> HashSet<String> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut queue = VecDeque::from([main.to_string()]);
        while let Some(f) = queue.pop_front() {
            if !seen.insert(f.clone()) || seen.len() > MAX_FILES {
                continue;
            }
            let Some(file) = self.files.get(&f) else { continue };
            for inc in &file.includes {
                if let Some(t) = self.target(dir_of(main), dir_of(&f), inc) {
                    if !seen.contains(&t) {
                        queue.push_back(t);
                    }
                }
            }
        }
        seen
    }

    fn subfile_parent(&self, rel: &str, file: &TexFile) -> Option<String> {
        let p = file.subfile_of.as_ref()?;
        with_tex(join(dir_of(rel), p)?).into_iter().find(|c| c != rel && self.files.contains_key(c))
    }

    /// Documents that aren't subfiles of another one.
    fn documents(&self) -> impl Iterator<Item = &String> {
        self.files.iter().filter(|(rel, f)| f.is_document && self.subfile_parent(rel, f).is_none()).map(|(rel, _)| rel)
    }

    /// The document that includes `rel`: the closest folder wins, then a file called `main.tex`.
    fn including(&self, rel: &str) -> Option<String> {
        let found: Vec<(&String, HashSet<String>)> =
            self.documents().filter(|c| *c != rel).map(|c| (c, self.reached(c))).filter(|(_, r)| r.contains(rel)).collect();
        found
            .iter()
            // A document that is itself part of another one (a standalone figure) isn't the main file.
            .filter(|(c, r)| !found.iter().any(|(d, rd)| d != c && rd.contains(*c) && !r.contains(*d)))
            .map(|(c, _)| *c)
            .min_by_key(|c| (distance(dir_of(c), dir_of(rel)), !file_name(c).eq_ignore_ascii_case("main.tex"), c.len(), c.to_string()))
            .cloned()
    }

    /// The most likely main file in the folder of `rel` or the closest folder above it.
    fn nearest(&self, rel: &str) -> Option<String> {
        self.documents()
            .filter(|c| *c != rel && contains_dir(dir_of(c), dir_of(rel)))
            .map(|c| (distance(dir_of(c), dir_of(rel)), !file_name(c).eq_ignore_ascii_case("main.tex"), usize::MAX - self.reached(c).len(), c))
            .min()
            .map(|m| m.3.clone())
    }

    fn auto(&self, rel: &str, me: &TexFile, depth: usize) -> Option<(String, bool)> {
        if let Some(m) = self.including(rel) {
            return Some((m, true));
        }
        if let Some(p) = self.subfile_parent(rel, me).filter(|_| depth < 5) {
            // The parent may itself belong to a bigger document.
            let main = self.get(&p).and_then(|f| self.auto(&p, f, depth + 1)).map_or(p, |(m, _)| m);
            let included = main == rel || self.reached(&main).contains(rel);
            return Some((main, included));
        }
        if me.is_document {
            return Some((rel.to_string(), true));
        }
        self.nearest(rel).map(|m| (m, false))
    }

    /// The main file of `rel`. `me` is the file as it is in the editor. An error only for a
    /// `% !TEX root` that can't be used.
    pub fn resolve(&self, rel: &str, me: &TexFile, choices: &[Choice]) -> Result<Resolved, String> {
        let auto = self.auto(rel, me, 0);
        let mut r = Resolved { how: "auto", auto: auto.as_ref().map(|a| a.0.clone()), ..Default::default() };
        if let Some(v) = &me.magic.root {
            let main = crate::latex::resolve_root_rel(rel, v).ok_or_else(|| format!("% !TEX root = {v} points outside the library"))?;
            // `% !TEX root = ../main` without the extension works in other editors.
            let main = with_tex(main.clone()).into_iter().find(|c| self.files.contains_key(c)).unwrap_or(main);
            r.included = main == rel || self.reached(&main).contains(rel);
            r.main = Some(main);
            r.how = "magic";
            return Ok(r);
        }
        if let Some(c) = choices.iter().find(|c| c.scope == rel) {
            let main = if c.main.is_empty() { rel } else { c.main.as_str() };
            if if main == rel { me.is_document } else { self.files.contains_key(main) } {
                r.included = main == rel || self.reached(main).contains(rel);
                r.main = Some(main.to_string());
                r.how = "file";
                return Ok(r);
            }
        }
        let own = r.auto.as_deref() == Some(rel);
        if let Some(c) = choices.iter().find(|c| c.scope == self.scope(rel, r.auto.as_deref())) {
            let reached = c.main == rel || self.reached(&c.main).contains(rel);
            // Another document in the same folder keeps its own PDF.
            if self.files.contains_key(&c.main) && (reached || !own) {
                r.included = reached;
                r.main = Some(c.main.clone());
                r.how = "project";
                return Ok(r);
            }
        }
        if let Some((main, included)) = auto {
            r.main = Some(main);
            r.included = included;
        }
        Ok(r)
    }

    /// Where a choice for the project of `rel` is kept: the folder of its automatic main file.
    fn scope(&self, rel: &str, auto: Option<&str>) -> String {
        format!("{}/", dir_of(auto.unwrap_or(rel)))
    }

    /// `choices` after picking `main` for `rel`: None for automatic, `rel` itself for "this file only".
    pub fn choose(&self, rel: &str, main: Option<&str>, choices: &[Choice]) -> Vec<Choice> {
        let me = self.files.get(rel).cloned().unwrap_or_default();
        let auto = self.auto(rel, &me, 0).map(|a| a.0);
        let project = self.scope(rel, auto.as_deref());
        let own = auto.as_deref() == Some(rel);
        let mut out: Vec<Choice> = choices.iter().filter(|c| c.scope != rel).cloned().collect();
        match main {
            Some(m) if m == rel && own => {}
            Some(m) if m == rel => out.push(Choice { scope: rel.into(), main: String::new() }),
            Some(m) if own => out.push(Choice { scope: rel.into(), main: m.into() }),
            _ => {
                out.retain(|c| c.scope != project);
                if let Some(m) = main.filter(|m| auto.as_deref() != Some(m)) {
                    out.push(Choice { scope: project, main: m.into() });
                }
            }
        }
        out
    }

    /// Main files worth offering for `rel`, closest first.
    pub fn candidates(&self, rel: &str, auto: Option<&str>) -> Vec<String> {
        let (dir, home) = (dir_of(rel), dir_of(auto.unwrap_or(rel)));
        let mut v: Vec<(bool, usize, &String)> = self
            .documents()
            .filter(|c| *c != rel)
            .filter_map(|c| {
                let d = dir_of(c);
                let near = contains_dir(d, dir) || (!home.is_empty() && contains_dir(home, d));
                let reaches = self.reached(c).contains(rel);
                (near || reaches).then(|| (!reaches, distance(d, dir), c))
            })
            .collect();
        v.sort();
        v.into_iter().map(|x| x.2.clone()).take(MAX_CANDIDATES).collect()
    }

    // -------------------------------------------------------------- contents

    /// Text of a project file, preferring the editor's version of the file being edited.
    fn text(library_root: &Path, rel: &str, edited: Option<(&str, &str)>) -> Option<String> {
        match edited {
            Some((p, t)) if p == rel => Some(t.to_string()),
            _ => read_tex(&crate::state::safe_join(library_root, rel).ok()?),
        }
    }

    /// Visit the events of a document in the order TeX reads them. `f` gets the file, its depth
    /// and the event, and returns false to stop. An include is reported before its contents.
    fn visit(&self, library_root: &Path, main: &str, edited: Option<(&str, &str)>, f: &mut dyn FnMut(&str, u8, u32, &Event) -> bool) {
        struct Walk<'a> {
            idx: &'a Index,
            root: &'a Path,
            main: &'a str,
            edited: Option<(&'a str, &'a str)>,
            seen: HashSet<String>,
        }
        fn go(w: &mut Walk, rel: &str, depth: u8, f: &mut dyn FnMut(&str, u8, u32, &Event) -> bool) -> bool {
            if depth > 20 || !w.seen.insert(rel.to_string()) {
                return true;
            }
            let Some(text) = Index::text(w.root, rel, w.edited) else { return true };
            for (line, e) in scan(&text) {
                if !f(rel, depth, line, &e) {
                    return false;
                }
                if let Event::Include { cmd, dir, name } = e {
                    let t = w.idx.target(dir_of(w.main), dir_of(rel), &Include { cmd, dir, name });
                    if let Some(t) = t {
                        if !go(w, &t, depth + 1, f) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        go(&mut Walk { idx: self, root: library_root, main, edited, seen: HashSet::new() }, main, 0, f);
    }

    /// The files of a document, in document order.
    pub fn document_files(&self, main: &str) -> Vec<String> {
        fn go(idx: &Index, main: &str, rel: &str, out: &mut Vec<String>) {
            if out.len() > MAX_FILES || out.iter().any(|p| p == rel) {
                return;
            }
            out.push(rel.to_string());
            for inc in idx.get(rel).map(|f| f.includes.as_slice()).unwrap_or_default() {
                if let Some(t) = idx.target(dir_of(main), dir_of(rel), inc) {
                    go(idx, main, &t, out);
                }
            }
        }
        let mut out = Vec::new();
        go(self, main, main, &mut out);
        out
    }

    /// Sections and files of the whole document. `edited`: the file open in the editor, as it is there.
    pub fn outline(&self, library_root: &Path, main: &str, edited: Option<(&str, &str)>) -> LatexOutline {
        let mut out = LatexOutline::default();
        let file = |path: &str, depth: u8, kind: &str, missing: bool| LatexFile { path: path.into(), depth, kind: kind.into(), missing };
        out.files.push(file(main, 0, "tex", false));
        let main_dir = dir_of(main);
        let mut bibs: Vec<LatexFile> = Vec::new();
        let mut abstracts: Vec<usize> = Vec::new();
        self.visit(library_root, main, edited, &mut |rel, depth, line, e| {
            match e {
                Event::Heading { level, text } => {
                    out.items.push(LatexHeading { level: *level, text: text.clone(), path: rel.into(), line });
                }
                Event::Abstract => {
                    abstracts.push(out.items.len());
                    out.items.push(LatexHeading { level: 2, text: "Abstract".into(), path: rel.into(), line });
                }
                Event::Include { cmd, dir, name } => {
                    let inc = Include { cmd: cmd.clone(), dir: dir.clone(), name: name.clone() };
                    let (path, missing) = match self.target(main_dir, dir_of(rel), &inc) {
                        Some(p) => (p, false),
                        None => {
                            // Not in the index: missing, or another kind of file (.tikz, .pgf).
                            let shown = join(main_dir, &format!("{dir}/{name}").trim_start_matches('/').to_string()).unwrap_or_else(|| name.clone());
                            let there = |p: &str| crate::state::safe_join(library_root, p).is_ok_and(|a| a.is_file());
                            let found = with_tex(shown.clone()).into_iter().find(|p| there(p));
                            (found.clone().unwrap_or_else(|| with_tex(shown).pop().unwrap_or_default()), found.is_none())
                        }
                    };
                    if !out.files.iter().any(|f| f.path == path) {
                        out.files.push(file(&path, depth + 1, "tex", missing));
                    }
                }
                Event::Bib(name) => {
                    let name = if name.ends_with(".bib") { name.clone() } else { format!("{name}.bib") };
                    if let Some(p) = join(main_dir, &name).filter(|p| !bibs.iter().any(|b| b.path == *p)) {
                        let missing = !crate::state::safe_join(library_root, &p).is_ok_and(|a| a.is_file());
                        bibs.push(file(&p, 1, "bib", missing));
                    }
                }
                _ => {}
            }
            true
        });
        // The abstract stands beside the chapters, if there are any.
        if out.items.iter().any(|h| h.level == 1) {
            for i in abstracts {
                out.items[i].level = 1;
            }
        }
        out.files.extend(bibs);
        // The other sources of the project's folder. At the library root that could be anything.
        let mut unused: Vec<&String> = self
            .files
            .keys()
            .filter(|p| if main_dir.is_empty() { !out.files.iter().any(|f| f.path == **p) && self.nearest_is(p, main) } else { contains_dir(main_dir, dir_of(p)) })
            .filter(|p| !out.files.iter().any(|f| f.path == **p))
            .collect();
        unused.sort();
        let unused: Vec<LatexFile> = unused.into_iter().take(200).map(|p| file(p, 0, "unused", false)).collect();
        out.files.extend(unused);
        out
    }

    fn nearest_is(&self, rel: &str, main: &str) -> bool {
        !self.get(rel).is_some_and(|f| f.is_document) && self.nearest(rel).as_deref() == Some(main) && self.including(rel).is_none()
    }

    /// Where a `\label` (kind "ref"), a citation key ("cite") or an included file ("file") is defined.
    pub fn find_target(&self, library_root: &Path, main: &str, from: &str, kind: &str, name: &str, edited: Option<(&str, &str)>) -> Option<SourceLoc> {
        let name = name.trim();
        if kind == "file" {
            let inc = |cmd: &str| Include { cmd: cmd.into(), dir: String::new(), name: name.into() };
            if let Some(path) = self.target(dir_of(main), dir_of(from), &inc("input")) {
                return Some(SourceLoc { path, line: 1 });
            }
            // Images and other files, with the extension left out as LaTeX allows.
            let there = |p: &String| crate::state::safe_join(library_root, p).is_ok_and(|a| a.is_file());
            return [dir_of(main), dir_of(from)]
                .iter()
                .filter_map(|b| join(b, name))
                .flat_map(|p| ["", ".pdf", ".png", ".jpg", ".jpeg", ".svg", ".eps", ".tex", ".bib"].map(|x| format!("{p}{x}")))
                .find(there)
                .map(|path| SourceLoc { path, line: 1 });
        }
        let mut hit = None;
        let mut bibs = Vec::new();
        self.visit(library_root, main, edited, &mut |rel, _, line, e| {
            match e {
                Event::Label(l) if kind == "ref" && l == name => hit = Some(SourceLoc { path: rel.into(), line }),
                Event::BibItem(k) if kind == "cite" && k == name => hit = Some(SourceLoc { path: rel.into(), line }),
                Event::Bib(b) => bibs.push(if b.ends_with(".bib") { b.clone() } else { format!("{b}.bib") }),
                _ => {}
            }
            hit.is_none()
        });
        if hit.is_some() || kind != "cite" {
            return hit;
        }
        bibs.iter().filter_map(|b| join(dir_of(main), b)).find_map(|path| {
            let text = Self::text(library_root, &path, None)?;
            bib_line(&text, name).map(|line| SourceLoc { path, line })
        })
    }

    /// The line that would add `rel` to `main`, in the style the document uses.
    pub fn include_line(&self, main: &str, rel: &str) -> String {
        let name = relative_to(dir_of(main), rel);
        let name = name.strip_suffix(".tex").unwrap_or(&name);
        let subfile = self.get(rel).is_some_and(|f| f.subfile_of.is_some());
        let used = |cmd: &str| self.get(main).is_some_and(|f| f.includes.iter().any(|i| i.cmd == cmd && self.target(dir_of(main), dir_of(main), i).is_some_and(|t| dir_of(&t) == dir_of(rel))));
        // `\include` can't write its .aux file outside the main file's folder.
        let cmd = if subfile { "subfile" } else if used("include") && !name.starts_with("..") { "include" } else { "input" };
        format!("\\{cmd}{{{name}}}")
    }
}

/// 1-based line of the BibTeX entry `key`.
fn bib_line(text: &str, key: &str) -> Option<u32> {
    text.lines()
        .position(|l| {
            let l = l.trim_start();
            l.starts_with('@') && l.split_once('{').is_some_and(|(_, k)| k.split(',').next().unwrap_or("").trim() == key)
        })
        .map(|i| i as u32 + 1)
}

/// `main_src` with `line` added: after the last include from the same folder, else after the last
/// include of the body, else before `\end{document}`. Returns the text and the new line's number.
pub fn insert_include(main_src: &str, line: &str) -> (String, u32) {
    let folder = |l: &str| l.split_once('{').map(|(_, n)| dir_of(n.trim_end_matches('}')).to_string()).unwrap_or_default();
    let want = folder(line);
    let events = scan(main_src);
    let begin = events.iter().find(|(_, e)| *e == Event::BeginDocument).map_or(0, |(l, _)| *l);
    let body: Vec<(u32, String)> = events
        .iter()
        .filter(|(l, _)| *l >= begin)
        .filter_map(|(l, e)| match e {
            Event::Include { dir, name, .. } => Some((*l, if dir.is_empty() { dir_of(name).to_string() } else { dir.trim_end_matches('/').to_string() })),
            _ => None,
        })
        .collect();
    let after = body.iter().rev().find(|(_, d)| *d == want).or(body.last()).map(|(l, _)| *l);
    let lines: Vec<&str> = main_src.split_inclusive('\n').collect();
    let at = after
        .or_else(|| events.iter().find(|(_, e)| *e == Event::EndDocument).map(|(l, _)| l - 1))
        .map_or(lines.len(), |l| (l as usize).min(lines.len()));
    let eol = if main_src.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: String = lines[..at].concat();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(eol);
    }
    // Match the indentation of the include it follows.
    let indent: String = after.map(|l| lines[l as usize - 1].chars().take_while(|c| *c == ' ' || *c == '\t').collect()).unwrap_or_default();
    out.push_str(&format!("{indent}{line}{eol}"));
    out.push_str(&lines[at..].concat());
    (out, at as u32 + 1)
}

fn load(abs: &Path, known: Option<&Arc<TexFile>>) -> Option<Arc<TexFile>> {
    let stamp = tex_stamp(abs).filter(|s| s.1 <= MAX_BYTES)?;
    if let Some(k) = known.filter(|k| k.stamp == stamp) {
        return Some(k.clone());
    }
    let mut f = TexFile::parse(&read_tex(abs)?);
    f.stamp = stamp;
    Some(Arc::new(f))
}

// ------------------------------------------------------------------ cache

/// How up to date the index must be.
#[derive(Clone, Copy, PartialEq)]
pub enum Refresh {
    /// While typing: whatever is known already.
    Known,
    /// Opening or saving: re-read what changed on disk.
    Changed,
}

struct Cached {
    index: Arc<Index>,
    walked: Instant,
}

/// One index per library, so live preview doesn't scan the library on every keystroke.
#[derive(Default)]
pub struct RootCache {
    map: Mutex<HashMap<PathBuf, Cached>>,
    /// Folders of single files, which are only looked into a little.
    shallow: Mutex<HashSet<PathBuf>>,
}

/// How deep the folder of a single file is walked: itself and its subfolders.
const SHALLOW_DEPTH: usize = 2;

impl RootCache {
    /// Say whether `library_root` is only the folder of a single file.
    pub fn set_shallow(&self, library_root: &Path, shallow: bool) {
        let mut set = self.shallow.lock().unwrap_or_else(|e| e.into_inner());
        let changed = if shallow { set.insert(library_root.to_path_buf()) } else { set.remove(library_root) };
        if changed {
            self.map.lock().unwrap_or_else(|e| e.into_inner()).remove(library_root);
        }
    }

    /// The index of a library. `rel` is the file asked about: the library is walked again when
    /// the index doesn't know it (a new file).
    pub fn index(&self, library_root: &Path, rel: &str, refresh: Refresh) -> Arc<Index> {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = map.get_mut(library_root) {
            let old = c.walked.elapsed() >= WALK_EVERY;
            let known = c.index.files.contains_key(rel);
            match refresh {
                Refresh::Known if known || !old => return c.index.clone(),
                Refresh::Changed if known && !old => {
                    let mut i = (*c.index).clone();
                    i.restat(library_root);
                    c.index = Arc::new(i);
                    return c.index.clone();
                }
                _ => {}
            }
        }
        let shallow = self.shallow.lock().unwrap_or_else(|e| e.into_inner()).contains(library_root);
        let depth = if shallow { SHALLOW_DEPTH } else { MAX_DEPTH };
        let index = Arc::new(Index::build_to(library_root, map.get(library_root).map(|c| c.index.as_ref()), depth));
        map.insert(library_root.to_path_buf(), Cached { index: index.clone(), walked: Instant::now() });
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn main_of(idx: &Index, rel: &str) -> (Option<String>, bool) {
        let r = idx.resolve(rel, idx.get(rel).unwrap(), &[]).unwrap();
        (r.main, r.included)
    }

    fn on(path: &str, included: bool) -> (Option<String>, bool) {
        (Some(path.to_string()), included)
    }

    const DOC: &str = "\\documentclass{article}\\begin{document}x\\end{document}";

    fn thesis() -> Index {
        Index::from_texts(&[
            ("Thesis/main.tex", "\\documentclass{report}\n\\begin{document}\n\\include{chapters/one}\n\\include{chapters/two}\n\\appendix\n\\subfile{appendix/proofs}\n\\end{document}\n"),
            ("Thesis/chapters/one.tex", "\\chapter{One}\n\\input{chapters/deep/detail}"),
            ("Thesis/chapters/two.tex", "\\chapter{Two}"),
            ("Thesis/chapters/deep/detail.tex", "\\section{Detail}"),
            ("Thesis/chapters/draft.tex", "\\section{Draft}"),
            ("Thesis/appendix/proofs.tex", "\\documentclass[../main.tex]{subfiles}\n\\begin{document}\n\\chapter{Proofs}\n\\end{document}"),
            ("Thesis/appendix/extra.tex", "\\documentclass[../main]{subfiles}\n\\begin{document}\n\\chapter{Extra}\n\\end{document}"),
            ("Thesis/slides.tex", DOC),
            ("cv.tex", DOC),
        ])
    }

    #[test]
    fn parses_include_commands() {
        let src = "\\input{intro}\n\\include{chapters/two} % \\input{commented}\n\\subfile{a/b.tex}\n\\import{parts/}{three}\n\\input{\\jobname-x}\n\\input {spaced}\n\\input bare/name\n\\newcommand{\\inc}[1]{\\input{x/#1}}\n\\begin{verbatim}\\input{shown}\\end{verbatim}\n\\end{document}\\input{after}";
        let s = String::new;
        assert_eq!(
            includes(src),
            vec![
                (s(), "intro".into()),
                (s(), "chapters/two".into()),
                (s(), "a/b.tex".into()),
                ("parts/".into(), "three".into()),
                (s(), "spaced".into()),
                (s(), "bare/name".into()),
            ]
        );
    }

    #[test]
    fn finds_main_through_nested_includes() {
        let i = thesis();
        assert_eq!(main_of(&i, "Thesis/chapters/one.tex"), on("Thesis/main.tex", true));
        assert_eq!(main_of(&i, "Thesis/chapters/deep/detail.tex"), on("Thesis/main.tex", true));
        assert_eq!(main_of(&i, "Thesis/main.tex"), on("Thesis/main.tex", true));
        assert_eq!(main_of(&i, "Thesis/slides.tex"), on("Thesis/slides.tex", true));
        assert_eq!(i.document_files("Thesis/main.tex")[..3], ["Thesis/main.tex", "Thesis/chapters/one.tex", "Thesis/chapters/deep/detail.tex"].map(String::from));
    }

    #[test]
    fn subfiles_belong_to_their_parent() {
        let i = thesis();
        assert_eq!(main_of(&i, "Thesis/appendix/proofs.tex"), on("Thesis/main.tex", true));
        // Named as parent, but the parent doesn't pull it in yet.
        assert_eq!(main_of(&i, "Thesis/appendix/extra.tex"), on("Thesis/main.tex", false));
        assert_eq!(i.include_line("Thesis/main.tex", "Thesis/appendix/extra.tex"), "\\subfile{appendix/extra}");
        // A parent that doesn't exist: the file stands alone.
        let i = Index::from_texts(&[("a/x.tex", "\\documentclass[../gone.tex]{subfiles}\\begin{document}\\end{document}")]);
        assert_eq!(main_of(&i, "a/x.tex"), on("a/x.tex", true));
    }

    #[test]
    fn a_document_included_by_another_is_compiled_through_it() {
        let i = Index::from_texts(&[
            ("p/main.tex", "\\documentclass{article}\\usepackage{standalone}\\begin{document}\\input{figs/plot}\\end{document}"),
            ("p/figs/plot.tex", "\\documentclass{standalone}\\begin{document}\\input{figs/data}\\end{document}"),
            ("p/figs/data.tex", "1 2 3"),
        ]);
        assert_eq!(main_of(&i, "p/figs/plot.tex"), on("p/main.tex", true));
        // Not the standalone figure, though it is closer.
        assert_eq!(main_of(&i, "p/figs/data.tex"), on("p/main.tex", true));
    }

    #[test]
    fn a_class_in_an_included_preamble_still_makes_a_document() {
        let i = Index::from_texts(&[("p/thesis.tex", "\\input{pre}\\begin{document}\\input{a}\\end{document}"), ("p/pre.tex", "\\documentclass{book}"), ("p/a.tex", "a")]);
        assert_eq!(main_of(&i, "p/pre.tex"), on("p/thesis.tex", true));
        assert_eq!(main_of(&i, "p/a.tex"), on("p/thesis.tex", true));
        assert_eq!(main_of(&i, "p/thesis.tex"), on("p/thesis.tex", true));
    }

    #[test]
    fn orphans_use_the_nearest_main_file() {
        let i = thesis();
        assert_eq!(main_of(&i, "Thesis/chapters/draft.tex"), on("Thesis/main.tex", false));
        let i = Index::from_texts(&[("notes/a.tex", "just text"), ("paper/main.tex", DOC)]);
        assert_eq!(main_of(&i, "notes/a.tex"), (None, false));
    }

    #[test]
    fn subfiles_and_import_resolve_relative_to_the_including_file() {
        let i = Index::from_texts(&[
            ("thesis.tex", "\\documentclass{book}\\begin{document}\\subimport{ch1/}{ch1}\\end{document}"),
            ("ch1/ch1.tex", "\\import{figs/}{plot}"),
            ("ch1/figs/plot.tex", "plot"),
        ]);
        assert_eq!(main_of(&i, "ch1/figs/plot.tex"), on("thesis.tex", true));
    }

    #[test]
    fn prefers_the_closest_main_file() {
        let i = Index::from_texts(&[
            ("main.tex", "\\documentclass{article}\\input{paper/body}"),
            ("paper/draft.tex", "\\documentclass{article}\\input{body}"),
            ("paper/body.tex", "body"),
        ]);
        assert_eq!(main_of(&i, "paper/body.tex"), on("paper/draft.tex", true));
        assert_eq!(i.candidates("paper/body.tex", Some("paper/draft.tex")), ["paper/draft.tex", "main.tex"]);
    }

    #[test]
    fn include_cycles_end() {
        let i = Index::from_texts(&[("a.tex", "\\documentclass{x}\\input{b}"), ("b.tex", "\\input{a}\\input{b}")]);
        assert_eq!(main_of(&i, "b.tex"), on("a.tex", true));
        assert_eq!(i.document_files("a.tex").len(), 2);
    }

    #[test]
    fn magic_root_wins_over_everything() {
        let i = thesis();
        let choices = [Choice { scope: "Thesis/".into(), main: "Thesis/main.tex".into() }];
        let me = TexFile::parse("% !TEX root = ../slides\nText");
        let r = i.resolve("Thesis/chapters/one.tex", &me, &choices).unwrap();
        assert_eq!((r.main.as_deref(), r.how, r.included), (Some("Thesis/slides.tex"), "magic", false));
        assert!(i.resolve("cv.tex", &TexFile::parse("% !TEX root = ../../x.tex\n"), &[]).is_err());
    }

    #[test]
    fn a_choice_covers_the_project_but_not_its_other_documents() {
        let i = thesis();
        let at = |rel: &str, c: &[Choice]| i.resolve(rel, i.get(rel).unwrap(), c).unwrap();
        let c = i.choose("Thesis/chapters/one.tex", Some("Thesis/slides.tex"), &[]);
        assert_eq!(c, [Choice { scope: "Thesis/".into(), main: "Thesis/slides.tex".into() }]);
        for f in ["Thesis/chapters/one.tex", "Thesis/chapters/draft.tex", "Thesis/appendix/proofs.tex"] {
            assert_eq!((at(f, &c).main.as_deref(), at(f, &c).how), (Some("Thesis/slides.tex"), "project"), "{f}");
        }
        assert_eq!(at("Thesis/main.tex", &c).main.as_deref(), Some("Thesis/main.tex"));
        assert_eq!(at("cv.tex", &c).main.as_deref(), Some("cv.tex"));
        // Back to automatic; picking what automatic finds is the same.
        assert!(i.choose("Thesis/chapters/two.tex", None, &c).is_empty());
        assert!(i.choose("Thesis/chapters/two.tex", Some("Thesis/main.tex"), &c).is_empty());
        // A main file that is gone is ignored.
        let gone = [Choice { scope: "Thesis/".into(), main: "Thesis/old.tex".into() }];
        assert_eq!(at("Thesis/chapters/one.tex", &gone).how, "auto");
    }

    #[test]
    fn this_file_only_is_for_that_file() {
        let i = thesis();
        let p = "Thesis/appendix/proofs.tex";
        let c = i.choose(p, Some(p), &[]);
        assert_eq!(c, [Choice { scope: p.into(), main: String::new() }]);
        assert_eq!(i.resolve(p, i.get(p).unwrap(), &c).unwrap().main.as_deref(), Some(p));
        assert_eq!(i.resolve("Thesis/chapters/one.tex", i.get("Thesis/chapters/one.tex").unwrap(), &c).unwrap().how, "auto");
        assert!(i.choose(p, None, &c).is_empty());
        // A document can be made part of another one by hand.
        let c = i.choose("Thesis/slides.tex", Some("Thesis/main.tex"), &[]);
        let r = i.resolve("Thesis/slides.tex", i.get("Thesis/slides.tex").unwrap(), &c).unwrap();
        assert_eq!((r.main.as_deref(), r.included), (Some("Thesis/main.tex"), false));
    }

    #[test]
    fn join_stays_inside() {
        assert_eq!(join("a/b", "../c").as_deref(), Some("a/c"));
        assert_eq!(join("", "../x"), None);
        assert_eq!(relative_to("a/b", "a/c/d.tex"), "../c/d.tex");
        assert_eq!(relative_to("", "c/d.tex"), "c/d.tex");
    }

    #[test]
    fn headings_are_readable() {
        let src = "\\section*{Star}\n\\section[Short]{A \\emph{long} \\texorpdfstring{$x^2$}{x squared}~title\\label{sec:a}}\n% \\section{no}\n\\newcommand{\\s}[1]{\\section{#1}}\n\\subsection{\n  Split\n}\n\\begin{frame}[t]{Slide}\\end{frame}\n\\paragraph{Ü \\& ß}";
        let got: Vec<(u32, u8, String)> = scan(src)
            .into_iter()
            .filter_map(|(l, e)| if let Event::Heading { level, text } = e { Some((l, level, text)) } else { None })
            .collect();
        assert_eq!(
            got,
            [(1, 2, "Star".to_string()), (2, 2, "A long x squared title".into()), (5, 3, "Split".into()), (8, 5, "Slide".into()), (9, 5, "Ü & ß".into())]
        );
    }

    #[test]
    fn heading_titles_are_plain_text() {
        for (tex, plain) in [
            (r"\textbf{Air \textit{Pollution}} in Delhi", "Air Pollution in Delhi"),
            (r"\texorpdfstring{$\beta$}{Beta} decay\label{s}\footnote[1]{x}", "Beta decay"),
            (r"$\alpha$-helix, \(\Delta\)", "α-helix, Δ"),
            (r"\textcolor{red}{Red} \href{http://a.b}{link} \color{blue}blue", "Red link blue"),
            (r"Results \protect\cite[p.~2]{knuth}", "Results"),
            (r"C\# \& 5\,\% \_x", "C# & 5 % _x"),
            (r"One\\[2pt]two\vspace*{1em}", "One two"),
            (r"Pages 1--2 --- ``so''", "Pages 1–2 — “so”"),
            (r"Stra\ss e", "Straße"),
            ("Caf\\'e, na\\\"{\\i}ve, \\c{c}a", "Cafe\u{301}, nai\u{308}ve, c\u{327}a"),
            (r"\", ""),
            (r"x\'", "x"),
        ] {
            assert_eq!(clean_heading(tex), plain, "{tex}");
        }
    }

    /// Titles and levels of a one-file document.
    fn titles(src: &str) -> Vec<(String, u8)> {
        let d = on_disk(&[("t/main.tex", src)]);
        Index::build(&d.0, None).outline(&d.0, "t/main.tex", None).items.into_iter().map(|h| (h.text, h.level)).collect()
    }

    #[test]
    fn the_abstract_is_an_entry() {
        let t = titles("\\documentclass{article}\n\\begin{document}\n\\begin{abstract}\nx\n\\end{abstract}\n\\section*{Intro}\n\\end{document}");
        assert_eq!(t, [("Abstract".to_string(), 2), ("Intro".into(), 2)]);
        let t = titles("\\documentclass{report}\n\\abstract{x}\n\\begin{document}\n\\chapter{One}\n\\section{Two}\n\\end{document}");
        assert_eq!(t, [("Abstract".to_string(), 1), ("One".into(), 1), ("Two".into(), 2)]);
        assert!(titles("% \\begin{abstract}\n\\begin{verbatim}\n\\begin{abstract}\n\\section{no}\n\\end{verbatim}\n\\abstractname").is_empty());
    }

    #[test]
    fn definitions_are_not_headings() {
        let src = r"\newcommand{\refs}{\section*{References}}
\renewcommand\section{\@startsection{section}{1}{\z@}{1em}{1em}{\bfseries}}
\renewenvironment{abstract}{\section*{Summary}}{\section*{End}}
\newenvironment{abs}[1][x]{\begin{abstract}}{\end{abstract}}
\def\more#1{\subsection{More}}
\let\old=\abstract
{\small text}
\titlespacing\section{0pt}{1em}{1em}
\lstinline|\section{no}| \lstinline[language=TeX]{\section{no}} \verb*+\section{no}+
\section{C\#}";
        assert_eq!(titles(src), [("C#".to_string(), 2)]);
    }

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn on_disk(files: &[(&str, &str)]) -> Dir {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("nd-texproj-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        for (p, t) in files {
            let f = d.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        }
        Dir(d.canonicalize().unwrap())
    }

    #[test]
    fn outline_follows_the_document() {
        let d = on_disk(&[
            ("t/main.tex", "\\documentclass{report}\n\\begin{document}\n\\chapter{Intro}\n\\include{ch/two}\n\\input{gone}\n\\section{Last}\n\\bibliography{refs}\n\\end{document}"),
            ("t/ch/two.tex", "\\chapter{Two}\n\\label{ch:two}\nText\n\\section{In two}"),
            ("t/ch/unused.tex", "\\section{Unused}"),
            ("t/refs.bib", "@book{knuth,\n title={x}}\n\n@article{ lamport ,\n title={y}}"),
        ]);
        let i = Index::build(&d.0, None);
        let o = i.outline(&d.0, "t/main.tex", Some(("t/ch/two.tex", "\\chapter{Two, edited}\n\\section{In two}")));
        let items: Vec<(&str, &str, u32)> = o.items.iter().map(|h| (h.text.as_str(), h.path.as_str(), h.line)).collect();
        assert_eq!(items, [("Intro", "t/main.tex", 3), ("Two, edited", "t/ch/two.tex", 1), ("In two", "t/ch/two.tex", 2), ("Last", "t/main.tex", 6)]);
        let files: Vec<(&str, &str, bool)> = o.files.iter().map(|f| (f.path.as_str(), f.kind.as_str(), f.missing)).collect();
        assert_eq!(files, [("t/main.tex", "tex", false), ("t/ch/two.tex", "tex", false), ("t/gone.tex", "tex", true), ("t/refs.bib", "bib", false), ("t/ch/unused.tex", "unused", false)]);

        let find = |kind: &str, name: &str| i.find_target(&d.0, "t/main.tex", "t/main.tex", kind, name, None).map(|l| (l.path, l.line));
        assert_eq!(find("ref", "ch:two"), Some(("t/ch/two.tex".into(), 2)));
        assert_eq!(find("cite", "lamport"), Some(("t/refs.bib".into(), 4)));
        assert_eq!(find("file", "ch/two"), Some(("t/ch/two.tex".into(), 1)));
        assert_eq!(find("file", "refs"), Some(("t/refs.bib".into(), 1)));
        assert_eq!(find("ref", "nope"), None);
    }

    #[test]
    fn the_index_sees_saved_changes_and_new_files() {
        let d = on_disk(&[("main.tex", "\\documentclass{article}\\begin{document}\\end{document}"), ("a.tex", "a")]);
        let c = RootCache::default();
        let main = |rel: &str, r: Refresh| c.index(&d.0, rel, r).auto(rel, &TexFile::default(), 0);
        assert_eq!(main("a.tex", Refresh::Changed), Some(("main.tex".into(), false)));
        std::fs::write(d.0.join("main.tex"), "\\documentclass{article}\\begin{document}\\input{a}\\input{b}\\end{document}").unwrap();
        // Typing doesn't look at the disk; opening and saving do.
        assert_eq!(main("a.tex", Refresh::Known), Some(("main.tex".into(), false)));
        assert_eq!(main("a.tex", Refresh::Changed), Some(("main.tex".into(), true)));
        std::fs::write(d.0.join("b.tex"), "b").unwrap();
        assert_eq!(main("b.tex", Refresh::Changed), Some(("main.tex".into(), true)));
    }

    #[test]
    fn includes_are_inserted_where_they_belong() {
        let i = thesis();
        assert_eq!(i.include_line("Thesis/main.tex", "Thesis/chapters/draft.tex"), "\\include{chapters/draft}");
        assert_eq!(i.include_line("Thesis/slides.tex", "Thesis/chapters/draft.tex"), "\\input{chapters/draft}");
        let src = "\\documentclass{x}\n\\input{chapters/macros}\n\\begin{document}\n  \\include{chapters/a}\n  \\include{chapters/b}\n\\appendix\n\\include{extra/z}\n\\end{document}\n";
        let (out, line) = insert_include(src, "\\include{chapters/c}");
        assert_eq!(line, 6);
        assert_eq!(out.lines().nth(5), Some("  \\include{chapters/c}"));
        let (out, line) = insert_include("\\documentclass{x}\n\\begin{document}\nHi\n\\end{document}", "\\input{c}");
        assert_eq!((line, out.as_str()), (4, "\\documentclass{x}\n\\begin{document}\nHi\n\\input{c}\n\\end{document}"));
    }
}
