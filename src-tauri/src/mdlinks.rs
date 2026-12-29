//! Ordinary Markdown links and pictures (`[t](a.md)`, `![](a.png)`, `[x]: a.png`): keep the
//! relative ones pointing at the same files after a rename or move.

use std::collections::HashSet;
use std::path::Path;

use comrak::nodes::NodeValue;
use comrak::{parse_document, Arena, Options};
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS};
use rusqlite::Connection;

use crate::db;
use crate::history::{Keeper, Unkept};
use crate::meta_sync;

/// What a bare link destination cannot hold as it is.
const BARE: &AsciiSet = &CONTROLS
    .add(b' ').add(b'"').add(b'#').add(b'%').add(b'&').add(b'<').add(b'>').add(b'?')
    .add(b'(').add(b')').add(b'[').add(b']').add(b'\\').add(b'`').add(b'{').add(b'}').add(b'|').add(b'^');
/// Inside `<…>` spaces and brackets may stay.
const ANGLE: &AsciiSet = &CONTROLS.add(b'#').add(b'%').add(b'<').add(b'>').add(b'?').add(b'\\');

/// A relative `/`-separated path as a link destination.
pub fn encode_path(rel: &str) -> String {
    let out = utf8_percent_encode(rel, BARE).to_string();
    // "a:b.png" would read as an address with the scheme "a".
    if out.split('/').next().is_some_and(|first| first.contains(':')) {
        format!("./{out}")
    } else {
        out
    }
}

/// Backslash escapes and `&amp;` undone, as the Markdown parser reads a destination.
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek().is_some_and(char::is_ascii_punctuation) => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out.replace("&amp;", "&")
}

/// Web addresses, `data:`, absolute paths and same-note anchors are left alone.
fn is_relative(target: &str) -> bool {
    let Some(first) = target.chars().next() else { return false };
    if matches!(first, '/' | '\\' | '#' | '?') {
        return false;
    }
    let scheme = target.split(['/', '?', '#']).next().unwrap_or("");
    !scheme.contains(':')
}

/// `dir/rel` with `.` and `..` resolved; None when it leaves the library.
fn resolve(dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

pub(crate) fn relative(from_dir: &str, to: &str) -> String {
    let from: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to: Vec<&str> = to.split('/').filter(|s| !s.is_empty()).collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut out = vec![".."; from.len() - common];
    out.extend(&to[common..]);
    if out.is_empty() { ".".to_string() } else { out.join("/") }
}

/// A destination in the text: its bytes (without `<>`).
struct Dest {
    start: usize,
    end: usize,
    angle: bool,
}

/// The destination that starts at `at` (after spaces), if it is well formed.
fn destination_at(text: &str, at: usize) -> Option<Dest> {
    let b = text.as_bytes();
    let mut i = at;
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if b.get(i) == Some(&b'<') {
        let start = i + 1;
        let mut j = start;
        while j < b.len() && !matches!(b[j], b'>' | b'\n') {
            j += if b[j] == b'\\' { 2 } else { 1 };
        }
        return (b.get(j) == Some(&b'>')).then_some(Dest { start, end: j, angle: true });
    }
    let (start, mut depth) = (i, 0usize);
    while i < b.len() && !b[i].is_ascii_whitespace() {
        match b[i] {
            b'\\' if b.get(i + 1).is_some_and(u8::is_ascii_punctuation) => i += 1,
            b'(' => depth += 1,
            b')' if depth == 0 => break,
            b')' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    (i > start && depth == 0).then_some(Dest { start, end: i, angle: false })
}

/// A reference definition `[label]: dest` on this line.
fn definition(line: &str) -> Option<usize> {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 {
        return None;
    }
    let label = rest.strip_prefix('[')?;
    let close = label.find("]:")?;
    if close == 0 || label.starts_with('^') || label[..close].contains(['[', ']']) {
        return None;
    }
    Some(line.len() - label.len() + close + 2)
}

/// Where the body starts: after a `---` front matter block.
fn body_start(text: &str) -> usize {
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|l| l.trim_start_matches('\u{feff}').trim_end() == "---") else { return 0 };
    let mut at = first.len();
    for line in lines {
        at += line.len();
        if line.trim_end() == "---" {
            return at;
        }
    }
    0
}

/// The link and picture destinations of `text`, outside code, HTML blocks and comments.
fn destinations(text: &str) -> Vec<Dest> {
    let body_at = body_start(text);
    let body = &text[body_at..];

    // The parser says which lines are code and which addresses really are links.
    let arena = Arena::new();
    let mut options = Options::default();
    options.extension.table = true;
    options.extension.footnotes = true;
    options.extension.tasklist = true;
    options.extension.strikethrough = true;
    let mut code_lines = HashSet::new();
    let mut urls = HashSet::new();
    for node in parse_document(&arena, body, &options).descendants() {
        let data = node.data.borrow();
        match &data.value {
            NodeValue::CodeBlock(_) | NodeValue::HtmlBlock(_) => {
                code_lines.extend(data.sourcepos.start.line..=data.sourcepos.end.line);
            }
            NodeValue::Link(l) | NodeValue::Image(l) => {
                urls.insert(l.url.clone());
            }
            _ => {}
        }
    }

    // Stretches of prose: code blocks and blank lines end a code span, so they cut here.
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut defs = Vec::new();
    let (mut at, mut open, mut may_define) = (0, None, true);
    for (i, line) in body.split_inclusive('\n').enumerate() {
        let code = code_lines.contains(&(i + 1));
        let blank = line.trim().is_empty();
        let def = (!code && may_define).then(|| definition(line)).flatten();
        may_define = blank || code || def.is_some();
        if let Some(d) = def.and_then(|d| destination_at(body, at + d)) {
            defs.push(d);
        }
        if code || blank || def.is_some() {
            if let Some(start) = open.take() {
                spans.push((start, at));
            }
        } else if open.is_none() {
            open = Some(at);
        }
        at += line.len();
    }
    if let Some(start) = open {
        spans.push((start, body.len()));
    }

    let mut out = defs;
    for (start, end) in spans {
        let b = &body.as_bytes()[..end];
        let mut i = start;
        while i < end {
            match b[i] {
                b'\\' => i += 2,
                b'`' => {
                    let run = |from: usize| b[from..].iter().take_while(|&&c| c == b'`').count();
                    let ticks = run(i);
                    let mut j = i + ticks;
                    let mut close = None;
                    while j < end {
                        if b[j] == b'`' {
                            let n = run(j);
                            if n == ticks {
                                close = Some(j + n);
                                break;
                            }
                            j += n;
                        } else {
                            j += 1;
                        }
                    }
                    i = close.unwrap_or(i + ticks);
                }
                b'<' if b[i..].starts_with(b"<!--") => {
                    // A comment may run over blank lines.
                    i = body[i + 4..].find("-->").map_or(i + 4, |n| i + 4 + n + 3);
                }
                b']' if b.get(i + 1) == Some(&b'(') => {
                    match destination_at(&body[..end], i + 2) {
                        Some(d) if urls.contains(&unescape(&body[d.start..d.end])) => {
                            i = d.end;
                            out.push(d);
                        }
                        _ => i += 2,
                    }
                }
                _ => i += 1,
            }
        }
    }
    for d in &mut out {
        d.start += body_at;
        d.end += body_at;
    }
    out.sort_by_key(|d| d.start);
    out
}

/// What a rename did: `old` (a file, or a folder with all in it) is now `new`.
pub struct Move<'a> {
    pub old: &'a str,
    pub new: &'a str,
    pub is_dir: bool,
}

impl Move<'_> {
    fn swap(path: &str, from: &str, to: &str, is_dir: bool) -> Option<String> {
        if path == from {
            return Some(to.to_string());
        }
        let rest = path.strip_prefix(from)?.strip_prefix('/')?;
        is_dir.then(|| format!("{to}/{rest}"))
    }

    /// Where what was at `path` is now.
    pub fn forward(&self, path: &str) -> String {
        Self::swap(path, self.old, self.new, self.is_dir).unwrap_or_else(|| path.to_string())
    }

    /// Where what is at `path` was before.
    pub fn back(&self, path: &str) -> String {
        Self::swap(path, self.new, self.old, self.is_dir).unwrap_or_else(|| path.to_string())
    }

    /// Cheap check: can this text link to what moved? A relative link from outside names it.
    pub fn may_be_linked(&self, text: &str) -> bool {
        if !text.contains("](") && !text.contains("]:") {
            return false;
        }
        let name = self.old.rsplit('/').next().unwrap_or(self.old);
        // Only links to notes may leave the extension out.
        let name = match name.rsplit_once('.') {
            Some((stem, "md" | "markdown")) if !self.is_dir && !stem.is_empty() => stem,
            _ => name,
        };
        unescape(&percent_decode_str(text).decode_utf8_lossy()).contains(name)
    }
}

/// `text` of the note now at `note` with its relative links following `moved`; None when
/// nothing changes. `exists` says whether there is a file or folder at a library path now.
pub fn rewrite(text: &str, note: &str, moved: &Move, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let was = moved.back(note);
    let dir = |p: &str| p.rsplit_once('/').map_or(String::new(), |(d, _)| d.to_string());
    let (old_dir, new_dir) = (dir(&was), dir(note));
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for d in destinations(text) {
        let raw = &text[d.start..d.end];
        if !is_relative(&unescape(raw)) {
            continue;
        }
        let (path_raw, suffix) = raw.split_at(raw.find(['#', '?']).unwrap_or(raw.len()));
        let plain = unescape(path_raw);
        let Ok(path) = percent_decode_str(&plain).decode_utf8() else { continue };
        let Some(target) = resolve(&old_dir, &path) else { continue };
        let has_ext = path.rsplit('/').next().is_some_and(|n| n.contains('.'));
        let exts: &[&str] = if has_ext { &[""] } else { &["", ".md", ".markdown"] };
        for ext in exts {
            let now = moved.forward(&format!("{target}{ext}"));
            if !exists(&now) {
                continue;
            }
            let still = resolve(&new_dir, &path).map(|p| format!("{p}{ext}"));
            if still.as_deref() != Some(now.as_str()) {
                let now = now.strip_suffix(ext).unwrap_or(&now);
                let mut link = relative(&new_dir, now);
                if path.starts_with("./") && !link.starts_with('.') {
                    link = format!("./{link}");
                }
                if path.ends_with('/') {
                    link.push('/');
                }
                let link = if d.angle { utf8_percent_encode(&link, ANGLE).to_string() } else { encode_path(&link) };
                out.push_str(&text[copied..d.start]);
                out.push_str(&link);
                out.push_str(suffix);
                copied = d.end;
            }
            break;
        }
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

/// The link from the folder of the note `from` to the library file `path`, encoded.
pub fn relative_link(from: &str, path: &str) -> String {
    encode_path(&relative(from.rsplit_once('/').map_or("", |(d, _)| d), path))
}

/// `text` of the note `from` moved into the note `to`: its relative links and pictures point at
/// the same files from there.
pub fn rebase(text: &str, from: &str, to: &str) -> String {
    let dir = |p: &str| p.rsplit_once('/').map_or(String::new(), |(d, _)| d.to_string());
    let (old, new) = (dir(from), dir(to));
    if old == new {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for d in destinations(text) {
        let raw = &text[d.start..d.end];
        if !is_relative(&unescape(raw)) {
            continue;
        }
        let (path_raw, suffix) = raw.split_at(raw.find(['#', '?']).unwrap_or(raw.len()));
        let plain = unescape(path_raw);
        let Ok(path) = percent_decode_str(&plain).decode_utf8() else { continue };
        let Some(target) = resolve(&old, &path) else { continue };
        let link = relative(&new, &target);
        let link = if d.angle { utf8_percent_encode(&link, ANGLE).to_string() } else { encode_path(&link) };
        out.push_str(&text[copied..d.start]);
        out.push_str(&link);
        out.push_str(suffix);
        copied = d.end;
    }
    out.push_str(&text[copied..]);
    out
}

/// Companion notes link relative to the folder of the file they belong to. Call after the
/// database and the sidecars have followed the rename. Like linking files, a note is kept in the
/// history first and left alone if that fails. Never fails: the rename is done.
pub fn rewrite_companion_links(conn: &mut Connection, root: &Path, moved: &Move, keeper: &Keeper, adjacent: bool) {
    let notes = conn.prepare("SELECT path, body FROM file_notes").and_then(|mut stmt| {
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    });
    let notes = match notes {
        Ok(notes) => notes,
        Err(e) => return keeper.links_not_updated("companion notes", &e.to_string()),
    };
    let exists = |rel: &str| crate::state::safe_join(root, rel).is_ok_and(|p| p.exists());
    let mut store_failed: Option<String> = None;
    for (path, body) in notes.into_iter().filter(|(path, _)| keeper.may_change(path)) {
        let Some(new_body) = rewrite(&body, &path, moved, &exists) else { continue };
        let what = format!("companion note of {path}");
        let unkept = store_failed.clone().or_else(|| {
            let unkept = keeper.force_note(&path, body.as_bytes(), "links").err()?;
            let store = matches!(unkept, Unkept::Store(_));
            let reason = format!("The history can't keep the earlier content: {}", unkept.reason());
            if store {
                store_failed = Some(reason.clone());
            }
            Some(reason)
        });
        if let Some(reason) = unkept {
            keeper.links_not_updated(&what, &reason);
            continue;
        }
        match db::save_file_note(conn, &path, &new_body) {
            Ok(_) => {
                let _ = meta_sync::sync_file_sidecar(root, conn, &path, adjacent);
            }
            Err(e) => keeper.links_not_updated(&what, &e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rewrite with the files `files` existing after the move.
    fn run(text: &str, note: &str, old: &str, new: &str, is_dir: bool, files: &[&str]) -> Option<String> {
        rewrite(text, note, &Move { old, new, is_dir }, &|p| files.contains(&p))
    }

    #[test]
    fn a_renamed_picture_is_followed_in_every_form() {
        let text = "![](a.png) ![x](a.png \"t\") [l](./a.png#frag) ![](<a.png>)\r\n\r\n[x]: a.png \"t\"\r\n[![](a.png)](a.png)\r\n";
        let got = run(text, "n.md", "a.png", "my pic (1).png", false, &["my pic (1).png"]).unwrap();
        assert_eq!(
            got,
            "![](my%20pic%20%281%29.png) ![x](my%20pic%20%281%29.png \"t\") [l](./my%20pic%20%281%29.png#frag) ![](<my pic (1).png>)\r\n\r\n\
             [x]: my%20pic%20%281%29.png \"t\"\r\n[![](my%20pic%20%281%29.png)](my%20pic%20%281%29.png)\r\n"
        );
    }

    #[test]
    fn links_of_copied_text_are_rebased() {
        let text = "![a](pics/x%20y.png) [n](../n.md#h) [w](https://e.com/) `[c](c.md)`";
        assert_eq!(rebase(text, "a/b/src.md", "a/view.md"), "![a](b/pics/x%20y.png) [n](n.md#h) [w](https://e.com/) `[c](c.md)`");
        assert_eq!(rebase(text, "a/b/src.md", "a/b/other.md"), text);
        assert_eq!(relative_link("a/view.md", "a/b c.png"), "b%20c.png");
    }

    #[test]
    fn encoded_names_round_trip() {
        for name in ["a b.png", "a#b?.png", "100%.png", "p(1.png", "été 図.png", "a&amp;b.png", "x:y.png", "[1].png"] {
            let text = format!("![]({})", encode_path(name));
            let got = run(&text, "n.md", name, "new.png", false, &["new.png"]);
            // A "./" that the link needed is kept.
            let new = if name.contains(':') { "![](./new.png)" } else { "![](new.png)" };
            assert_eq!(got.as_deref(), Some(new), "{name}");
        }
        for text in ["![](a%20b.png)", "![](<a b.png>)", "![](a(1).png)", "![](a\\(1\\).png)"] {
            let old = if text.contains('1') { "a(1).png" } else { "a b.png" };
            assert!(run(text, "n.md", old, "c.png", false, &["c.png"]).is_some(), "{text}");
        }
    }

    #[test]
    fn code_comments_addresses_and_broken_links_are_left_alone() {
        let text = "---\ncover: \"![](a.png)\"\n---\n`![](a.png)` and ``x ` ![](a.png)``\n\n```\n![](a.png)\n```\n\n    ![](a.png)\n\n\
                    > ~~~\n> [x](a.png)\n> ~~~\n\n<!-- ![](a.png)\n\n![](a.png) -->\n\n\\![x\\](a.png)\n\n\
                    <img src=\"a.png\">\n\n![](https://x/a.png) ![](/a.png) ![](data:image/png;base64,a.png) [h](#a.png) [[a.png]] ](a.png)\n";
        assert_eq!(run(text, "n.md", "a.png", "b.png", false, &["b.png"]), None);
        // Nothing to point at: not touched.
        assert_eq!(run("![](gone.png)", "d/n.md", "n.md", "d/n.md", false, &["d/n.md"]), None);
        assert_eq!(run("![](../../a.png)", "n.md", "a.png", "b.png", false, &["b.png"]), None);
    }

    #[test]
    fn a_span_across_lines_hides_and_a_real_link_beside_it_is_rewritten() {
        let got = run("`code\n![](a.png)` ![](a.png)", "n.md", "a.png", "b.png", false, &["b.png"]);
        assert_eq!(got.as_deref(), Some("`code\n![](a.png)` ![](b.png)"));
    }

    #[test]
    fn a_moved_note_keeps_pointing_at_the_same_files() {
        let text = "![](assets/a.png) [n](other.md) [bare](other) [up](../top.md)";
        let got = run(text, "x/y/n.md", "d/n.md", "x/y/n.md", false, &["x/y/n.md", "d/assets/a.png", "d/other.md", "top.md"]);
        assert_eq!(
            got.as_deref(),
            Some("![](../../d/assets/a.png) [n](../../d/other.md) [bare](../../d/other) [up](../../top.md)")
        );
    }

    #[test]
    fn what_moves_together_stays_as_it_is() {
        let text = "![](assets/a.png) [u](../x.png)";
        // Same depth: even the link out of the folder is still right.
        assert_eq!(run(text, "e/n.md", "d", "e", true, &["e/n.md", "e/assets/a.png", "x.png"]), None);
        // Deeper: only the link out of the folder changes.
        let got = run(text, "p/e/n.md", "d", "p/e", true, &["p/e/n.md", "p/e/assets/a.png", "x.png"]);
        assert_eq!(got.as_deref(), Some("![](assets/a.png) [u](../../x.png)"));
    }

    #[test]
    fn a_renamed_folder_is_followed_from_outside() {
        let text = "![](../pics/a.png) [f](../pics/) [other](../pics2/a.png)";
        let got = run(text, "n/n.md", "pics", "My Pics", true, &["My Pics/a.png", "My Pics", "pics2/a.png"]);
        assert_eq!(got.as_deref(), Some("![](../My%20Pics/a.png) [f](../My%20Pics/) [other](../pics2/a.png)"));
        let m = Move { old: "pics", new: "My Pics", is_dir: true };
        assert!(m.may_be_linked(text) && !m.may_be_linked("pics, no link"));
        let m = Move { old: "d/a.png", new: "d/b.png", is_dir: false };
        assert!(m.may_be_linked("[x]: a.png") && !m.may_be_linked("![a](c.png)"));
        let m = Move { old: "d/a.md", new: "d/b.md", is_dir: false };
        assert!(m.may_be_linked("[x](a)"));
    }
}
