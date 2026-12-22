//! Rename or merge a tag inside one Markdown file: its front matter and its inline `#tags`.
//! Only the bytes of the tag names change. What a tag is comes from the indexer; this module
//! leaves even more alone (code, links, headings, HTML, math).
//!
//! Nested tags follow their parent: renaming `work` also turns `work/draft` into `new/draft`.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use comrak::nodes::{AstNode, NodeValue};
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::{Marker, TScalarStyle};
use yaml_rust2::Yaml;

use crate::indexer;

/// A tag name as typed by the user, checked: it has to be one both in the text and in YAML.
pub fn valid_name(raw: &str) -> Result<String, String> {
    let name = raw.trim().trim_start_matches('#');
    let parts_ok = name.split('/').all(|p| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-')));
    if !parts_ok || !indexer::is_valid_inline_tag(name) {
        return Err(format!(
            "“{raw}” can't be a tag. Use letters, digits, “_”, “-” and “/” for nesting, with at least one letter."
        ));
    }
    Ok(name.to_string())
}

/// What `tag` becomes when `old` (lower case) is renamed to `new`, if it is `old` or inside it.
pub fn renamed(tag: &str, old: &str, new: &str) -> Option<String> {
    let lower = tag.to_lowercase();
    if lower == old {
        return Some(new.to_string());
    }
    if !lower.strip_prefix(old).is_some_and(|rest| rest.starts_with('/')) {
        return None;
    }
    // Keep the spelling of what follows.
    let rest: Vec<&str> = tag.split('/').skip(old.split('/').count()).collect();
    Some(format!("{new}/{}", rest.join("/")))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Occurrence {
    /// The tag name in the text, without `#`.
    pub range: Range<usize>,
    /// What it becomes. Empty: the entry is removed, the file already has that tag.
    pub result: String,
    edit: (Range<usize>, String),
}

#[derive(Debug, Default, PartialEq)]
pub struct Found {
    pub occurrences: Vec<Occurrence>,
    /// Places that look like the tag but are in code, a link, a heading, HTML or math.
    pub left_alone: usize,
}

/// Byte ranges of `body` in which a `#` is never a tag to rename.
fn protected(body: &str) -> Vec<Range<usize>> {
    let mut line_starts = vec![0];
    line_starts.extend(body.match_indices('\n').map(|(i, _)| i + 1));
    let lines = |from: usize, to: usize| {
        let at = |n: usize| line_starts.get(n).copied().unwrap_or(body.len());
        at(from.saturating_sub(1))..at(to)
    };
    let mut options = crate::markdown::options();
    options.extension.front_matter_delimiter = None;
    let arena = comrak::Arena::new();
    let root: &AstNode = comrak::parse_document(&arena, body, &options);
    let mut out = Vec::new();
    for node in root.descendants() {
        let data = node.data.borrow();
        if matches!(data.value, NodeValue::CodeBlock(_) | NodeValue::HtmlBlock(_) | NodeValue::Heading(_)) {
            out.push(lines(data.sourcepos.start.line, data.sourcepos.end.line));
        }
    }
    inline_protected(body, &mut out);
    out
}

/// Code spans, math, HTML, links and addresses, also where they run over several lines of a
/// paragraph. A doubtful case counts as protected.
fn inline_protected(body: &str, out: &mut Vec<Range<usize>>) {
    let b = body.as_bytes();
    // The end of the paragraph around `i`: nothing inline runs past a blank line.
    let paragraph_end = |i: usize| {
        let mut at = i;
        while let Some(n) = body[at..].find('\n').map(|n| at + n + 1) {
            if body[n..].split('\n').next().unwrap_or("").trim().is_empty() {
                return n;
            }
            at = n;
        }
        body.len()
    };
    let find = |from: usize, to: usize, pat: &str| body.get(from..to).and_then(|s| s.find(pat)).map(|n| from + n);
    let run = |i: usize, c: u8| b[i..].iter().take_while(|&&x| x == c).count();
    let mut i = 0;
    while i < b.len() {
        let end = match b[i] {
            b'\\' => {
                i += 1 + body[i + 1..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            b'`' => {
                let ticks = run(i, b'`');
                let stop = paragraph_end(i);
                let mut j = i + ticks;
                let mut close = None;
                while let Some(n) = find(j, stop, "`") {
                    let len = run(n, b'`');
                    if len == ticks {
                        close = Some(n + len);
                        break;
                    }
                    j = n + len;
                }
                if close.is_none() {
                    i += ticks;
                    continue;
                }
                close
            }
            b'$' if run(i, b'$') >= 2 => find(i + 2, body.len(), "$$").map(|n| n + 2),
            b'$' if b.get(i + 1).is_some_and(|c| !c.is_ascii_whitespace()) => {
                let stop = paragraph_end(i);
                let mut j = i + 1;
                let mut close = None;
                while let Some(n) = find(j, stop, "$") {
                    if !b[n - 1].is_ascii_whitespace() && b[n - 1] != b'\\' {
                        close = Some(n + 1);
                        break;
                    }
                    j = n + 1;
                }
                close
            }
            b'<' if body[i..].starts_with("<!--") => Some(find(i + 4, body.len(), "-->").map_or(body.len(), |n| n + 3)),
            b'<' if b.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'/' | b'!' | b'?')) => {
                find(i + 1, paragraph_end(i), ">").map(|n| n + 1)
            }
            b'[' => link_end(body, i, paragraph_end(i)),
            b':' if body[i..].starts_with("://") => Some(i + body[i..].find(char::is_whitespace).unwrap_or(body.len() - i)),
            b'w' if body[i..].starts_with("www.") => Some(i + body[i..].find(char::is_whitespace).unwrap_or(body.len() - i)),
            _ => None,
        };
        match end {
            Some(end) if end > i => {
                out.push(i..end);
                i = end;
            }
            _ => i += 1,
        }
    }
}

/// Where the link that starts with the `[` at `i` ends, if it is one.
fn link_end(body: &str, i: usize, stop: usize) -> Option<usize> {
    let text = &body[i..stop];
    if text.starts_with("[[") {
        return text.find("]]").map(|n| i + n + 2);
    }
    let mut depth = 0;
    let mut close = None;
    for (n, c) in text.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(n);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let after = &text[close + 1..];
    let line_start = body[..i].rfind('\n').map_or(0, |n| n + 1);
    if after.starts_with(':') && body[line_start..i].trim().is_empty() {
        // [name]: address "title"
        return Some(i + text[close..].find('\n').map_or(text.len(), |n| close + n));
    }
    let (open, shut) = match after.chars().next()? {
        '(' => ('(', ')'),
        '[' => ('[', ']'),
        _ => return None,
    };
    let mut depth = 0;
    for (n, c) in after.char_indices() {
        if c == open {
            depth += 1;
        } else if c == shut {
            depth -= 1;
            if depth == 0 {
                return Some(i + close + 1 + n + 1);
            }
        }
    }
    None
}

/// The byte range of the front matter's YAML, if the file has front matter.
fn yaml_range(text: &str) -> Option<Range<usize>> {
    let body = indexer::parse_frontmatter(text).2;
    let body_at = body.as_ptr() as usize - text.as_ptr() as usize;
    let bom = if text.starts_with('\u{feff}') { 3 } else { 0 };
    if body_at <= bom {
        return None;
    }
    let start = bom + text[bom..].find('\n')? + 1;
    let head = text[..body_at].trim_end_matches(['\r', '\n']);
    let end = head.rfind('\n')? + 1;
    (end >= start).then_some(start..end)
}

struct Scalar {
    value: String,
    style: TScalarStyle,
    line: usize,
    col: usize,
    /// An item of a list (one tag), not a text holding several.
    item: bool,
}

/// The scalars under the top-level `tags` / `tag` keys.
#[derive(Default)]
struct TagValues {
    /// Open maps and lists; for a map, whether a key comes next.
    stack: Vec<(bool, bool)>,
    /// The value that comes next (or is being read) belongs to a tag key.
    wanted: bool,
    out: Vec<Scalar>,
}

impl TagValues {
    fn value_done(&mut self) {
        if let Some((true, key_next)) = self.stack.last_mut() {
            *key_next = true;
        }
        if self.stack.len() == 1 {
            self.wanted = false;
        }
    }
}

impl MarkedEventReceiver for TagValues {
    fn on_event(&mut self, event: Event, mark: Marker) {
        match event {
            Event::MappingStart(..) => self.stack.push((true, true)),
            Event::SequenceStart(..) => self.stack.push((false, false)),
            Event::MappingEnd | Event::SequenceEnd => {
                self.stack.pop();
                self.value_done();
            }
            Event::Alias(_) => self.value_done(),
            Event::Scalar(value, style, ..) => {
                if let Some((true, key_next)) = self.stack.last_mut() {
                    if *key_next {
                        *key_next = false;
                        if self.stack.len() == 1 {
                            self.wanted = value.eq_ignore_ascii_case("tags") || value.eq_ignore_ascii_case("tag");
                        }
                        return;
                    }
                }
                let item = matches!(self.stack.last(), Some((false, _)));
                // Directly the value, or an item of the list that is the value.
                if self.wanted && (self.stack.len() == 1 || (item && self.stack.len() == 2)) {
                    self.out.push(Scalar { value, style, line: mark.line(), col: mark.col(), item });
                }
                self.value_done();
            }
            _ => {}
        }
    }
}

/// One tag in the front matter.
struct Entry {
    /// The tag name.
    name: Range<usize>,
    /// The scalar as written, quotes included.
    source: Range<usize>,
    /// The text between the quotes (or the plain scalar).
    inner: Range<usize>,
    item: bool,
    plain: bool,
}

/// Where each tag of the front matter is written. `Err`: written in a way that can't be edited
/// in place (folded text, escapes).
fn entries(text: &str, yaml: &Range<usize>) -> Result<Vec<Entry>, ()> {
    let src = &text[yaml.clone()];
    let mut values = TagValues::default();
    Parser::new_from_str(src).load(&mut values, false).map_err(|_| ())?;
    let mut out = Vec::new();
    for s in values.out {
        // `2024`, `true` or `~` written bare is no tag to the indexer.
        if s.style == TScalarStyle::Plain && !matches!(Yaml::from_str(&s.value), Yaml::String(_)) {
            continue;
        }
        let line_at: usize = src.split_inclusive('\n').take(s.line.saturating_sub(1)).map(str::len).sum();
        let line = &src[line_at..];
        let col = line.char_indices().nth(s.col).map_or(line.len(), |(i, _)| i);
        let at = line_at + col;
        let (quote, plain) = match s.style {
            TScalarStyle::Plain => (0, true),
            TScalarStyle::SingleQuoted | TScalarStyle::DoubleQuoted => (1, false),
            _ => return Err(()),
        };
        let inner = at + quote..at + quote + s.value.len();
        let end = inner.end + quote;
        let quote_char = if s.style == TScalarStyle::SingleQuoted { "'" } else { "\"" };
        let fits = src.get(inner.clone()) == Some(s.value.as_str())
            && (plain || (src.get(at..inner.start) == Some(quote_char) && src.get(inner.end..end) == Some(quote_char)));
        if !fits {
            return Err(());
        }
        let shift = |r: Range<usize>| r.start + yaml.start..r.end + yaml.start;
        let mut add = |token: &str, from: usize| {
            let name = token.trim().trim_start_matches('#');
            if name.is_empty() {
                return;
            }
            let start = inner.start + from + (name.as_ptr() as usize - token.as_ptr() as usize);
            out.push(Entry { name: shift(start..start + name.len()), source: shift(at..end), inner: shift(inner.clone()), item: s.item, plain });
        };
        if s.item {
            add(&s.value, 0);
        } else {
            for token in s.value.split(|c: char| c == ',' || c.is_whitespace()) {
                add(token, token.as_ptr() as usize - s.value.as_ptr() as usize);
            }
        }
    }
    Ok(out)
}

/// The bytes to delete so that entry `i` is gone without breaking the YAML around it.
fn removal(text: &str, all: &[Entry], removed: &[bool], i: usize) -> Option<Range<usize>> {
    let e = &all[i];
    let neighbours = |j: usize| all.get(j).is_some_and(|o| o.source == e.source);
    // An entry that stays before this one: then the separator before this one goes with it,
    // else the one after it. So removals next to each other never overlap.
    let kept_before = |same: &dyn Fn(&Entry) -> bool| (0..i).any(|j| !removed[j] && same(&all[j]));
    if !e.item {
        // One of several in a text: with the separator before it, or after it.
        let has_before = kept_before(&|o| o.source == e.source);
        let has_after = neighbours(i + 1);
        let start = e.name.start - usize::from(text[..e.name.start].ends_with('#'));
        let sep = |c: char| c == ',' || c == ' ' || c == '\t';
        return if has_before {
            Some(text[..start].trim_end_matches(sep).len()..e.name.end)
        } else if has_after {
            let rest = &text[e.name.end..e.inner.end];
            Some(start..e.name.end + (rest.len() - rest.trim_start_matches(sep).len()))
        } else {
            None
        };
    }
    let line_start = text[..e.source.start].rfind('\n').map_or(0, |n| n + 1);
    if text[line_start..e.source.start].trim() == "-" {
        // A block list: the whole line, if it holds nothing else.
        let line_end = text[e.source.end..].find('\n').map_or(text.len(), |n| e.source.end + n + 1);
        return text[e.source.end..line_end].trim().is_empty().then_some(line_start..line_end);
    }
    let before = text[..e.source.start].trim_end();
    let comma_before = before.ends_with(',').then(|| before.len() - 1..e.source.end);
    let after = text[e.source.end..].trim_start();
    let comma_after = after.strip_prefix(',').map(|rest| e.source.start..text.len() - rest.trim_start().len());
    // In the same list: nothing closes a list or starts a key in between.
    if kept_before(&|o| !text[o.source.end..e.source.start].contains([']', ':'])) {
        comma_before
    } else {
        comma_after.or(comma_before)
    }
}

/// Every place in `text` where `old` (lower case) would become `new`. `Err` with the reason
/// when the file has the tag but it can't be edited safely.
pub fn find(text: &str, old: &str, new: &str) -> Result<Found, String> {
    let mut found = Found::default();
    let (_, fm_tags, body) = indexer::parse_frontmatter(text);
    let body = body.strip_prefix('\u{feff}').unwrap_or(body);
    let body_at = body.as_ptr() as usize - text.as_ptr() as usize;

    if fm_tags.iter().any(|t| renamed(t, old, new).is_some()) {
        const UNSAFE: &str = "its front matter writes the tags in a way NoteDeck can't edit safely";
        let yaml = yaml_range(text).ok_or(UNSAFE)?;
        let all = entries(text, &yaml).map_err(|_| UNSAFE)?;
        let names: Vec<&str> = all.iter().map(|e| &text[e.name.clone()]).collect();
        // Tags the list has without any renaming.
        let mut have: BTreeSet<String> = names.iter().filter(|n| renamed(n, old, new).is_none()).map(|n| n.to_lowercase()).collect();
        let removed: Vec<bool> = names.iter().map(|n| renamed(n, old, new).is_some_and(|to| !have.insert(to.to_lowercase()))).collect();
        // What the indexer counts beyond what is written out comes from YAML aliases.
        let counted = fm_tags.iter().filter(|t| renamed(t, old, new).is_some()).count();
        let written = names.iter().filter(|n| renamed(n, old, new).is_some()).count();
        found.left_alone += counted.saturating_sub(written);
        for (i, e) in all.iter().enumerate() {
            let Some(to) = renamed(names[i], old, new) else { continue };
            let remove = removed[i].then(|| removal(text, &all, &removed, i)).flatten();
            let edit = match remove {
                Some(range) => (range, String::new()),
                // YAML would read these as something other than text.
                None if e.plain && matches!(to.to_lowercase().as_str(), "true" | "false" | "null") => (e.name.clone(), format!("\"{to}\"")),
                None => (e.name.clone(), to.clone()),
            };
            let result = if edit.1.is_empty() { String::new() } else { to };
            found.occurrences.push(Occurrence { range: e.name.clone(), result, edit });
        }
    }

    let spans: Vec<Range<usize>> = indexer::inline_tag_spans(body).into_iter().filter(|r| renamed(&body[r.clone()], old, new).is_some()).collect();
    if !spans.is_empty() {
        let shut = protected(body);
        for r in spans {
            if shut.iter().any(|p| p.start < r.end && r.start < p.end) {
                found.left_alone += 1;
                continue;
            }
            let to = renamed(&body[r.clone()], old, new).unwrap_or_default();
            let range = r.start + body_at..r.end + body_at;
            found.occurrences.push(Occurrence { range: range.clone(), result: to.clone(), edit: (range, to) });
        }
    }
    Ok(found)
}

/// The front matter's tags, one for each time the indexer counts it, and the other properties.
fn front(text: &str) -> (Vec<String>, BTreeMap<String, String>) {
    let (props, tags, _) = indexer::parse_frontmatter(text);
    let others = props
        .into_iter()
        .filter(|p| !p.key.eq_ignore_ascii_case("tags") && !p.key.eq_ignore_ascii_case("tag"))
        .map(|p| (p.key, p.value))
        .collect();
    (tags, others)
}

/// `text` with the occurrences at `ticked` renamed. The result is read back as the indexer
/// reads it, and refused if anything else would differ.
pub fn rewrite(text: &str, old: &str, new: &str, ticked: &[(usize, usize)]) -> Result<String, String> {
    let found = find(text, old, new)?;
    let chosen: Vec<&Occurrence> = found.occurrences.iter().filter(|o| ticked.contains(&(o.range.start, o.range.end))).collect();
    if chosen.len() != ticked.len() {
        return Err("the file no longer matches the preview".into());
    }
    let mut edits: Vec<&(Range<usize>, String)> = chosen.iter().map(|o| &o.edit).collect();
    edits.sort_by_key(|e| e.0.start);
    if edits.windows(2).any(|w| w[0].0.end > w[1].0.start) {
        // Two removals next to each other that share a comma.
        return Err("these entries can't be removed together; NoteDeck left the file as it is".into());
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (range, with) in edits {
        out.push_str(&text[at..range.start]);
        out.push_str(with);
        at = range.end;
    }
    out.push_str(&text[at..]);

    let (before_tags, before_props) = front(text);
    let (after_tags, after_props) = front(&out);
    let after_tags: BTreeSet<String> = after_tags.into_iter().collect();
    // Tags that come from an alias are not written out, and may or may not change with it.
    let mut aliased = before_tags.clone();
    let mut expected = BTreeSet::new();
    match yaml_range(text).map(|y| entries(text, &y)) {
        Some(Ok(all)) => {
            for e in &all {
                let name = &text[e.name.clone()];
                if let Some(i) = aliased.iter().position(|t| *t == name.to_lowercase()) {
                    aliased.remove(i);
                }
                expected.insert(match ticked.contains(&(e.name.start, e.name.end)) {
                    true => renamed(name, old, new).unwrap_or_default().to_lowercase(),
                    false => name.to_lowercase(),
                });
            }
        }
        _ => expected.extend(before_tags.iter().cloned()),
    }
    let only_wanted = after_tags.iter().all(|t| expected.contains(t) || aliased.contains(t));
    if before_props != after_props || !expected.is_subset(&after_tags) || !only_wanted || yaml_range(text).is_some() != yaml_range(&out).is_some() {
        return Err("changing the tag would also change something else in its front matter".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str, old: &str, new: &str) -> Result<String, String> {
        let found = find(text, old, new)?;
        let ticked: Vec<(usize, usize)> = found.occurrences.iter().map(|o| (o.range.start, o.range.end)).collect();
        rewrite(text, old, new, &ticked)
    }

    fn check(before: &str, after: &str) {
        assert_eq!(all(before, "work", "job").unwrap(), after, "{before:?}");
    }

    #[test]
    fn every_front_matter_form() {
        check("---\ntags: [work, home]\n---\nx", "---\ntags: [job, home]\n---\nx");
        check("---\ntags:\n  - home\n  - Work # main\n---\n", "---\ntags:\n  - home\n  - job # main\n---\n");
        check("---\ntags:\n- work\n---\n", "---\ntags:\n- job\n---\n");
        check("---\ntags: work\n---\n", "---\ntags: job\n---\n");
        check("---\ntag: \"work\"\n---\n", "---\ntag: \"job\"\n---\n");
        check("---\ntags: ['#work', \"work/a\"]\n---\n", "---\ntags: ['#job', \"job/a\"]\n---\n");
        check("---\ntags: home, work home2\n---\n", "---\ntags: home, job home2\n---\n");
        check("---\ntags: \"a,work\"\n---\n", "---\ntags: \"a,job\"\n---\n");
        check("\u{feff}---\r\ntitle: é work\r\ntags: [é, work]\r\n---\r\nBody #work\r\n", "\u{feff}---\r\ntitle: é work\r\ntags: [é, job]\r\n---\r\nBody #job\r\n");
        // Other keys and nested maps are not tags.
        check("---\nother: [work]\nm:\n  tags: [work]\n---\n", "---\nother: [work]\nm:\n  tags: [work]\n---\n");
    }

    #[test]
    fn a_merge_leaves_the_tag_once() {
        check("---\ntags: [job, work]\n---\n", "---\ntags: [job]\n---\n");
        check("---\ntags: [work, job]\n---\n", "---\ntags: [job]\n---\n");
        check("---\ntags:\n  - job\n  - work\n  - a\n---\n", "---\ntags:\n  - job\n  - a\n---\n");
        check("---\ntags: job, work\n---\n", "---\ntags: job\n---\n");
        check("---\ntags: work a job\n---\n", "---\ntags: a job\n---\n");
        check("---\ntags: [work, Work]\n---\n", "---\ntags: [job]\n---\n");
    }

    #[test]
    fn inline_tags_but_never_code_links_headings_html_or_math() {
        check("a #work, b #Work/draft. #workshop", "a #job, b #job/draft. #workshop");
        let kept = [
            "`#work`", "``a #work``", "`a\n#work b`", "```\n#work\n```", "~~~\n #work\n~~~", "text\n\n    #work indented",
            "# Title #work", "Title #work\n===", "<div title=\" #work\">\n</div>", "a <span data-x=\" #work\">b</span>",
            "<!--\n #work\n-->", "$a #work$", "$$\n #work\n$$", "[see #work](x.md)", "[x](a.md \" #work\")", "[[note| #work]]",
            "[ref]: http://x \" #work\"", "http://x.org/(#work)", "[a][ #work]", "> ```\n> #work\n> ```", "- item\n\n  ```\n  #work\n  ```",
        ];
        for k in kept {
            assert_eq!(all(k, "work", "job").unwrap(), k, "{k:?}");
        }
        check("`x` #work `y`", "`x` #job `y`");
        check("- item\n\n    more #work", "- item\n\n    more #job");
        check("costs $ 5 and #work", "costs $ 5 and #job");
    }

    #[test]
    fn only_ticked_places_and_a_stale_tick_is_refused() {
        let text = "#work and #work";
        let found = find(text, "work", "job").unwrap();
        let second = (found.occurrences[1].range.start, found.occurrences[1].range.end);
        assert_eq!(rewrite(text, "work", "job", &[second]).unwrap(), "#work and #job");
        assert!(rewrite(text, "work", "job", &[(0, 4)]).is_err());
    }

    #[test]
    fn names() {
        assert_eq!(valid_name(" #Work/a-b_1 ").unwrap(), "Work/a-b_1");
        for bad in ["", "#", "a b", "a//b", "/a", "a/", "123", "abc", "a,b", "[x]", "a:b"] {
            assert!(valid_name(bad).is_err(), "{bad}");
        }
        assert_eq!(renamed("Work/Sub/X", "work", "job").as_deref(), Some("job/Sub/X"));
        assert_eq!(renamed("workshop", "work", "job"), None);
        assert_eq!(all("---\ntags: [work]\n---\n", "work", "true").unwrap(), "---\ntags: [\"true\"]\n---\n");
    }

    #[test]
    fn items_that_are_not_text_do_not_stop_the_rename() {
        check("---\ntags: [2024, work]\n---\n", "---\ntags: [2024, job]\n---\n");
        check("---\ntags: [true, work, ~]\n---\n", "---\ntags: [true, job, ~]\n---\n");
        check("---\ntags:\n  - 2024\n  - work\n  - job\n---\n", "---\ntags:\n  - 2024\n  - job\n---\n");
    }

    #[test]
    fn several_removals_in_one_list() {
        check("---\ntags: [work, work, job]\n---\n", "---\ntags: [job]\n---\n");
        check("---\ntags: [job, work, work]\n---\n", "---\ntags: [job]\n---\n");
        check("---\ntags: [work, work]\n---\n", "---\ntags: [job]\n---\n");
        check("---\ntags: [a, work, work, job, b]\n---\n", "---\ntags: [a, job, b]\n---\n");
        check("---\ntags: work work job\n---\n", "---\ntags: job\n---\n");
        check("---\ntags: work, work\n---\n", "---\ntags: job\n---\n");
    }

    #[test]
    fn an_aliased_tag_is_counted_as_left_alone() {
        let text = "---\nx: &a work\ntags: [*a]\n---\n";
        let found = find(text, "work", "job").unwrap();
        assert_eq!((found.occurrences.len(), found.left_alone), (0, 1));
        check("---\nx: &a work\ntags: [*a, work]\n---\n", "---\nx: &a work\ntags: [*a, job]\n---\n");
    }
}
