//! Pages: Markdown notes with `editor: page` in their front matter.

use crate::daily::front_matter;

/// The `editor` property that makes a note a page. Any other value means a normal note.
pub const PROPERTY: &str = "editor";
pub const VALUE: &str = "page";

pub fn is_page(text: &str) -> bool {
    let Some(found) = front_matter(text) else { return false };
    text[found.open..found.close].lines().any(|line| {
        let Some(value) = line.strip_prefix(PROPERTY).and_then(|rest| rest.trim_start().strip_prefix(':')) else { return false };
        let value = value.split(" #").next().unwrap_or(value).trim();
        value.trim_matches(['"', '\'']) == VALUE
    })
}

/// A page with nothing written in it yet: no more than the empty title.
pub fn is_blank(text: &str) -> bool {
    let Some(found) = front_matter(text) else { return false };
    let body = text[found.close..].split_once('\n').map_or("", |(_, body)| body);
    matches!(body.trim(), "" | "#") && is_page(text)
}

/// The title of a page: its first line of text, when that is a level 1 heading.
pub fn title(text: &str) -> Option<&str> {
    let body = match front_matter(text) {
        Some(found) => text[found.close..].split_once('\n').map_or("", |(_, body)| body),
        None => text,
    };
    let line = body.lines().find(|l| !l.trim().is_empty())?;
    let rest = line.strip_prefix('#').filter(|r| r.is_empty() || r.starts_with([' ', '\t']))?;
    let rest = rest.trim();
    // `# Title ##` closes the heading; a `#` that is part of a word stays.
    let open = rest.trim_end_matches('#');
    let rest = if open.ends_with([' ', '\t']) { open.trim_end() } else { rest };
    (!rest.is_empty()).then_some(rest)
}

/// Whether a file name (without ending) is one a new page was given.
pub fn is_untitled(stem: &str) -> bool {
    stem == "Untitled" || stem.strip_prefix("Untitled ").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Longest file name made from a title, in characters.
const MAX_NAME: usize = 100;

/// A file name (without ending) for a page titled `title`; None when nothing usable is left.
/// Characters that file names or `[[links]]` can't hold are left out.
pub fn file_stem(title: &str) -> Option<String> {
    let mut text = strip_format_tags(title).into_owned();
    // [[note|label]] and [label](address) become their label.
    while let Some(open) = text.find("[[") {
        let Some(end) = text[open..].find("]]").map(|e| open + e) else { break };
        let inner = &text[open + 2..end];
        let label = inner.rsplit('|').next().unwrap_or(inner).to_string();
        text.replace_range(open..end + 2, &label);
    }
    while let Some(mid) = text.find("](") {
        let Some(end) = text[mid..].find(')').map(|e| mid + e) else { break };
        text.replace_range(mid..=end, "");
    }
    let text = text.replace("~~", "").replace("==", "");
    let kept: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '^' | '[' | ']' | '`'))
        .collect();
    let joined = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = joined.trim_start_matches(['.', ' ']).chars().take(MAX_NAME).collect();
    let name = short.trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return None;
    }
    // Windows keeps these names for devices, with any ending.
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']));
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT");
    Some(if device { format!("Page {name}") } else { name.to_string() })
}

// ---------------------------------------------------------------- formatting tags

/// The nine colours of text and backgrounds (`nd-c-<name>`, `nd-bg-<name>`). The editor's list is
/// `editor/src/formats.js`, the styles are `ui/nd-colors.css`.
pub const COLORS: [&str; 9] = ["gray", "brown", "orange", "yellow", "green", "blue", "purple", "pink", "red"];

/// The table of contents and breadcrumb blocks, as they are saved.
pub const TOC: &str = "<nav class=\"nd-toc\"></nav>";
pub const BREADCRUMB: &str = "<nav class=\"nd-breadcrumb\"></nav>";

/// `nd-c-x`, `nd-bg-y` or `nd-c-x nd-bg-y`: the class values a colour is saved with.
fn color_classes(value: &str) -> bool {
    let one = |class: &str, prefix: &str| class.strip_prefix(prefix).is_some_and(|name| COLORS.contains(&name));
    match value.split_once(' ') {
        Some((text, back)) => one(text, "nd-c-") && one(back, "nd-bg-"),
        None => one(value, "nd-c-") || one(value, "nd-bg-"),
    }
}

/// `<div class="nd-columns">`, `<div class="nd-tabs">` and `<div class="nd-column">`, the last
/// also with a width, `nd-column nd-w-40`: 10 to 95 in steps of five.
fn layout_classes(value: &str) -> bool {
    if matches!(value, "nd-columns" | "nd-column" | "nd-tabs" | "nd-bookmark") {
        return true;
    }
    value.strip_prefix("nd-column nd-w-").is_some_and(|n| {
        n.len() == 2 && n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<u32>().is_ok_and(|n| (10..=95).contains(&n) && n % 5 == 0)
    })
}

/// Whether `tag` is one of the tags pages are saved with, written exactly: no other attribute,
/// class, spelling or space. Nothing else counts as harmless.
pub fn is_format_tag(tag: &str) -> bool {
    if matches!(
        tag,
        "<br>" | "<u>" | "</u>" | "</span>" | "</div>" | "</nav>" | "<details>" | "</details>" | "<summary>" | "</summary>"
            | "<h1>" | "</h1>" | "<h2>" | "</h2>" | "<h3>" | "</h3>"
            | "<nav class=\"nd-toc\">" | "<nav class=\"nd-breadcrumb\">"
    ) {
        return true;
    }
    let class = |open: &str| tag.strip_prefix(open).and_then(|rest| rest.strip_suffix("\">"));
    class("<span class=\"").is_some_and(color_classes) || class("<div class=\"").is_some_and(|c| color_classes(c) || layout_classes(c))
}

/// Whether a piece of HTML holds no tag, comment or declaration other than the ones above.
pub fn only_format_tags(html: &str) -> bool {
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        let Some(end) = rest[at..].find('>') else { return false };
        if !is_format_tag(&rest[at..=at + end]) {
            return false;
        }
        rest = &rest[at + end + 1..];
    }
    true
}

/// The lengths of the backtick run at the start of `s`.
fn ticks(s: &str) -> usize {
    s.bytes().take_while(|b| *b == b'`').count()
}

/// A note without the formatting tags, for search: the text inside stays, also where a tag
/// splits a word. Code keeps its text, and other HTML stays as it is. Lines are not added or
/// removed.
pub fn strip_format_tags(text: &str) -> std::borrow::Cow<'_, str> {
    if !["<br>", "<u>", "class=\"nd-", "<details><summary><h"].iter().any(|t| text.contains(t)) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    // For each open `<span>`, `<div>`, `<nav>`, `<details>`: whether it was taken out.
    let mut open: Vec<(&str, bool)> = Vec::new();
    // Where in `open` the tabs blocks are.
    let mut tabs: Vec<usize> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let start = line.trim_start_matches([' ', '\t', '>']);
        let mark = start.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = mark.map_or(0, |m| start.chars().take_while(|c| *c == m).count());
        if let Some((c, len)) = fence {
            if mark == Some(c) && run >= len && start[run..].trim().is_empty() {
                fence = None;
            }
            out.push_str(line);
            continue;
        }
        if run >= 3 && (mark == Some('~') || !start[run..].contains('`')) {
            fence = Some((mark.unwrap_or('`'), run));
            out.push_str(line);
            continue;
        }
        // A toggle heading is written on one line; a plain toggle stays as it is.
        let heading_toggle = line.contains("<details><summary><h");
        let mut rest = line;
        while let Some(at) = rest.find(['<', '`']) {
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            if rest.starts_with('`') {
                let n = ticks(rest);
                let mut from = n;
                let mut end = None;
                while let Some(next) = rest[from..].find('`') {
                    let at = from + next;
                    let m = ticks(&rest[at..]);
                    if m == n {
                        end = Some(at + m);
                        break;
                    }
                    from = at + m;
                }
                let end = end.unwrap_or(n);
                out.push_str(&rest[..end]);
                rest = &rest[end..];
                continue;
            }
            let Some(end) = rest.find('>') else { break };
            // Another `<` first: this one is not a tag.
            if rest[1..end].contains('<') {
                out.push('<');
                rest = &rest[1..];
                continue;
            }
            let tag = &rest[..=end];
            let name = tag.trim_start_matches(['<', '/']).split([' ', '>', '/', '\t', '\n']).next().unwrap_or("");
            let closes = tag.starts_with("</");
            // A line break in a table cell keeps the words on its sides apart.
            if tag == "<br>" {
                out.push(' ');
                rest = &rest[end + 1..];
                continue;
            }
            let remove = match name {
                "u" => tag == "<u>" || tag == "</u>",
                "span" | "div" | "nav" | "details" => {
                    if closes {
                        match open.iter().rposition(|(n, _)| *n == name) {
                            Some(i) => {
                                if name == "div" {
                                    tabs.truncate(tabs.iter().filter(|&&at| at < i).count());
                                }
                                open.remove(i).1 && is_format_tag(tag)
                            }
                            None => false,
                        }
                    } else {
                        if tag == "<div class=\"nd-tabs\">" {
                            tabs.push(open.len());
                        }
                        // The tags of a tab go; its name stays, as words.
                        let ours = if name == "details" { (heading_toggle || !tabs.is_empty()) && tag == "<details>" } else { is_format_tag(tag) };
                        let name = match name {
                            "span" => "span",
                            "div" => "div",
                            "nav" => "nav",
                            _ => "details",
                        };
                        open.push((name, ours));
                        ours
                    }
                }
                "summary" => (heading_toggle || !tabs.is_empty()) && is_format_tag(tag),
                "h1" | "h2" | "h3" => heading_toggle && is_format_tag(tag),
                _ => false,
            };
            if !remove {
                out.push_str(tag);
            }
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
    }
    out.into()
}

// ---------------------------------------------------------------- block ids

/// A web bookmark is this tag, a link, an optional description and `</div>`.
pub const BOOKMARK: &str = "<div class=\"nd-bookmark\">";

/// Whether `id` is a block id as Obsidian writes them: letters, digits and `-`.
pub fn is_block_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Whether `id` is one the Google tasks sync makes (`gt-` and six letters and digits).
pub fn is_sync_id(id: &str) -> bool {
    id.strip_prefix("gt-").is_some_and(|r| r.len() == 6 && r.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

/// The block ids at the end of a line: the text before them, the block's id, and the id of the
/// Google sync when it follows one of the block's own (`text ^k3f9a2 ^gt-ab12cd`).
pub fn split_block_ids(line: &str) -> Option<(&str, &str, Option<&str>)> {
    let (before, last) = split_last_id(line)?;
    if is_sync_id(last) {
        if let Some((text, own)) = split_last_id(before).filter(|(_, own)| !is_sync_id(own)) {
            return Some((text, own, Some(last)));
        }
    }
    Some((before, last, None))
}

/// A line that ends with ` ^id`: the text before the ids and the block's id (its own where a
/// sync id follows it). A line that is only `^id` gives an empty text.
pub fn split_block_id(line: &str) -> Option<(&str, &str)> {
    split_block_ids(line).map(|(text, id, _)| (text, id))
}

fn split_last_id(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_end();
    let at = line.rfind('^')?;
    let (before, id) = (&line[..at], &line[at + 1..]);
    if !is_block_id(id) || !(before.is_empty() || before.ends_with([' ', '\t'])) {
        return None;
    }
    Some((before.trim_end(), id))
}

/// The line without `#^id` in its `[[links]]`.
fn strip_link_ids(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find("[[") {
        let Some(end) = rest[open + 2..].find("]]").map(|e| open + 2 + e) else { break };
        let inner = &rest[open + 2..end];
        let (target, label) = inner.find('|').map_or((inner, ""), |i| inner.split_at(i));
        let target = match target.split_once("#^") {
            Some((name, id)) if is_block_id(id.trim()) => name,
            _ => target,
        };
        out.push_str(&rest[..open + 2]);
        out.push_str(target);
        out.push_str(label);
        out.push_str("]]");
        rest = &rest[end + 2..];
    }
    out.push_str(rest);
    out
}

/// A note without its block ids, for search and snippets. Code stays as it is, and no line is
/// added or removed. The `^gt-…` ids of tasks linked to Google stay: the sync finds a moved
/// task by searching for its id.
pub fn strip_block_ids(text: &str) -> std::borrow::Cow<'_, str> {
    strip_ids(text, true)
}

/// Without the ids of the blocks in it; the `#^id` of its links stay. For the text of a copy.
pub fn strip_own_ids(text: &str) -> std::borrow::Cow<'_, str> {
    strip_ids(text, false)
}

fn strip_ids(text: &str, links: bool) -> std::borrow::Cow<'_, str> {
    if !text.contains('^') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    for whole in text.split_inclusive('\n') {
        let line = whole.trim_end_matches(['\r', '\n']);
        let ending = &whole[line.len()..];
        let start = line.trim_start_matches([' ', '\t', '>']);
        let mark = start.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = mark.map_or(0, |m| start.chars().take_while(|c| *c == m).count());
        if let Some((c, len)) = fence {
            if mark == Some(c) && run >= len && start[run..].trim().is_empty() {
                fence = None;
            }
            out.push_str(whole);
            continue;
        }
        if run >= 3 && (mark == Some('~') || !start[run..].contains('`')) {
            fence = Some((mark.unwrap_or('`'), run));
            out.push_str(whole);
            continue;
        }
        let line = if links { strip_link_ids(line) } else { line.to_string() };
        match split_block_ids(&line) {
            // The sync looks for its id in the index.
            Some((text, _, Some(sync))) if links => {
                out.push_str(text);
                out.push_str(" ^");
                out.push_str(sync);
            }
            Some((_, id, None)) if links && id.starts_with("gt-") => out.push_str(&line),
            Some((text, ..)) => out.push_str(text),
            None => out.push_str(&line),
        }
        out.push_str(ending);
    }
    out.into()
}

// ---------------------------------------------------------------- buttons

/// The info string of the fence a button is saved as.
pub const BUTTON_INFO: &str = "nd-button";

/// A button: what it says and the Markdown a click inserts. It never runs anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub label: String,
    pub icon: String,
    /// `below` (the default), `above` or `end`.
    pub insert: String,
    pub body: String,
}

/// What is inside an `nd-button` fence; None when it is not a button, so that it shows as source.
/// The editor's rules are `editor/src/buttons.js`.
pub fn parse_button(literal: &str) -> Option<Button> {
    let mut button = Button { label: String::new(), icon: String::new(), insert: "below".into(), body: String::new() };
    let mut lines = literal.split('\n').map(|l| l.trim_end_matches('\r'));
    let mut separated = false;
    for line in lines.by_ref() {
        if line.trim_end() == "---" {
            separated = true;
            break;
        }
        let (key, value) = line.split_once(':')?;
        let value = value.trim();
        match key.trim() {
            "label" => button.label = value.into(),
            "icon" => button.icon = value.into(),
            "insert" if matches!(value, "below" | "above" | "end") => button.insert = value.into(),
            _ => return None,
        }
    }
    button.body = lines.collect::<Vec<_>>().join("\n").trim_end().to_string();
    (separated && !button.label.is_empty() && !button.body.trim().is_empty()).then_some(button)
}

/// The names shown by a breadcrumb: the folder, the folders in it and the note.
pub fn crumbs(folder: &str, path: &str) -> Vec<String> {
    let mut parts: Vec<String> = path.split('/').filter(|p| !p.is_empty()).map(String::from).collect();
    if let Some(last) = parts.last_mut() {
        if let Some((stem, _)) = last.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) {
            *last = stem.to_string();
        }
    }
    if !folder.is_empty() {
        parts.insert(0, folder.to_string());
    }
    parts
}

/// Rendered HTML with its breadcrumb blocks filled in.
pub fn fill_breadcrumb(html: &str, crumbs: &[String]) -> String {
    if !html.contains(BREADCRUMB) {
        return html.to_string();
    }
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let items: Vec<String> = crumbs.iter().map(|c| format!("<span>{}</span>", escape(c))).collect();
    let filled = format!("<nav class=\"nd-breadcrumb\">{}</nav>", items.join("<span class=\"nd-crumb-sep\">/</span>"));
    html.replace(BREADCRUMB, &filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_says_so_in_its_front_matter() {
        for yes in ["---\neditor: page\n---\n", "---\r\na: 1\r\neditor:  \"page\"\r\n---\r\nx", "\u{feff}---\neditor: page # mine\n...\n"] {
            assert!(is_page(yes), "{yes:?}");
        }
        for no in ["", "# editor: page\n", "---\neditor: other\n---\n", "---\n  editor: page\n---\n", "---\neditor: page\n", "a\n---\neditor: page\n---\n"] {
            assert!(!is_page(no), "{no:?}");
        }
    }

    #[test]
    fn the_title_is_the_first_heading() {
        assert_eq!(title("---\neditor: page\n---\n\n# My page\n\nx\n"), Some("My page"));
        assert_eq!(title("---\r\na: 1\r\n---\r\n# C# ##\r\n"), Some("C#"));
        assert_eq!(title("---\neditor: page\n---\n\n# \n\n"), None);
        assert_eq!(title("text\n# later\n"), None);
        assert_eq!(title("## two\n"), None);
        assert!(is_blank("---\neditor: page\n---\n\n# \n\n"));
        assert!(!is_blank("---\neditor: page\n---\n\n# T\n"));
        assert!(!is_blank("---\na: 1\n---\n"));
    }

    #[test]
    fn names_from_titles() {
        assert!(is_untitled("Untitled") && is_untitled("Untitled 12"));
        for named in ["untitled", "Untitled ", "Untitled 2a", "Untitled notes", "Plan"] {
            assert!(!is_untitled(named), "{named}");
        }
        let cases = [
            ("Shopping list", "Shopping list"),
            ("  a/b\\c: d*e?f\"g<h>i|j  ", "abc defghij"),
            ("**Bold** and `code`", "Bold and code"),
            ("See [[Note|this]] and [that](https://a.b/c)", "See this and that"),
            ("...hidden.", "hidden"),
            ("con", "Page con"),
            ("v1.2 notes", "v1.2 notes"),
            ("<span class=\"nd-c-red\">Red</span> <u>plan</u>", "Red plan"),
        ];
        for (from, to) in cases {
            assert_eq!(file_stem(from).as_deref(), Some(to), "{from:?}");
        }
        assert_eq!(file_stem(" ??? "), None);
        assert_eq!(file_stem(&"é".repeat(300)).unwrap().chars().count(), MAX_NAME);
    }

    #[test]
    fn only_the_exact_tags_are_harmless() {
        for yes in ["<u>", "</u>", "<span class=\"nd-c-red\">", "<span class=\"nd-bg-gray\">", "<div class=\"nd-c-blue nd-bg-pink\">", "<nav class=\"nd-toc\">", "<details>", "<h3>"] {
            assert!(is_format_tag(yes), "{yes}");
        }
        for no in [
            "<span class=\"nd-c-red\" onclick=\"x()\">", "<span onclick=x class=\"nd-c-red\">", "<span class=\"nd-c-red evil\">", "<span class=\"nd-c-black\">",
            "<span class=\"nd-bg-red nd-c-red\">", "<span class='nd-c-red'>", "<span  class=\"nd-c-red\">", "<SPAN class=\"nd-c-red\">", "<span style=\"color:red\">",
            "<u onmouseover=x>", "<div class=\"nd-c-red\" id=\"a\">", "<nav class=\"nd-toc\" hidden>", "<details open>", "<h4>", "<script>", "<img src=x>",
            "<span class=\"nd-c-red\"><script>", "<a class=\"nd-c-red\">",
        ] {
            assert!(!is_format_tag(no), "{no}");
        }
        assert!(only_format_tags("<details><summary><h2>A title</h2></summary>\n"));
        assert!(only_format_tags("<div class=\"nd-bg-red\">\n"));
        for no in ["<<u>script>", "<u><img src=x onerror=y>", "<!-- c -->", "<u", "<div class=\"nd-c-red\"><iframe>"] {
            assert!(!only_format_tags(no), "{no}");
        }
    }

    #[test]
    fn the_tags_of_columns_and_tabs_are_exact() {
        for yes in ["<div class=\"nd-columns\">", "<div class=\"nd-tabs\">", "<div class=\"nd-column\">", "<div class=\"nd-column nd-w-10\">", "<div class=\"nd-column nd-w-55\">", "<div class=\"nd-column nd-w-95\">"] {
            assert!(is_format_tag(yes), "{yes}");
        }
        for no in [
            "<div class=\"nd-column nd-w-5\">", "<div class=\"nd-column nd-w-05\">", "<div class=\"nd-column nd-w-100\">", "<div class=\"nd-column nd-w-42\">", "<div class=\"nd-column nd-w-+5\">",
            "<div class=\"nd-column nd-w-40 x\">", "<div class=\"nd-column  nd-w-40\">", "<div class=\"nd-w-40\">", "<div class=\"nd-columns nd-w-40\">", "<div class=\"nd-columns\" style=\"x\">",
            "<div class=\"nd-column\" onclick=\"x()\">", "<div class='nd-tabs'>", "<span class=\"nd-columns\">", "<div class=\"nd-tabs nd-c-red\">",
        ] {
            assert!(!is_format_tag(no), "{no}");
        }
        let s = |t: &str| strip_format_tags(t).into_owned();
        assert_eq!(s("<div class=\"nd-columns\">\n\n<div class=\"nd-column nd-w-40\">\n\nleft\n\n</div>\n\n</div>\n"), "\n\n\n\nleft\n\n\n\n\n");
        // A tab's name is kept as words; a toggle outside tabs stays as it is.
        assert_eq!(
            s("<div class=\"nd-tabs\">\n\n<details>\n<summary>Name</summary>\n\nx\n\n</details>\n\n</div>\n\n<details>\n<summary>S</summary>\n\ny\n\n</details>\n"),
            "\n\n\nName\n\nx\n\n\n\n\n\n<details>\n<summary>S</summary>\n\ny\n\n</details>\n"
        );
    }

    #[test]
    fn search_text_has_no_formatting_tags() {
        let s = |t: &str| strip_format_tags(t).into_owned();
        assert_eq!(s("col<span class=\"nd-c-red\">our</span> <u>und</u>er"), "colour under");
        assert_eq!(s("<div class=\"nd-bg-red\">\n\ntext\n\n</div>\n"), "\n\ntext\n\n\n");
        assert_eq!(s("<details><summary><h2>Head</h2></summary>\n\nin\n\n</details>\n"), "Head\n\nin\n\n\n");
        assert_eq!(s("<nav class=\"nd-toc\"></nav>"), "");
        // Other HTML, a plain toggle and code stay as they are.
        for same in [
            "<span style=\"x\">a</span> <div>b</div>",
            "<details>\n<summary>S</summary>\n\nx\n\n</details>",
            "`<u>` and ``<span class=\"nd-c-red\">``",
            "```html\n<u>x</u> <div class=\"nd-c-red\">\n```\n",
            "a < b <u",
        ] {
            assert_eq!(s(same), same, "{same:?}");
        }
        assert_eq!(s("<span class=\"nd-c-red\"><span lang=\"de\">x</span></span>"), "<span lang=\"de\">x</span>");
    }

    #[test]
    fn block_ids_are_read_and_left_out_of_search() {
        assert_eq!(split_block_id("text ^abc123"), Some(("text", "abc123")));
        assert_eq!(split_block_id("- [ ] a ^My-Id  "), Some(("- [ ] a", "My-Id")));
        assert_eq!(split_block_id("^x1"), Some(("", "x1")));
        for no in ["x^2", "a ^b c", "a ^", "a ^b_c", "plain"] {
            assert_eq!(split_block_id(no), None, "{no}");
        }
        let s = |t: &str| strip_block_ids(t).into_owned();
        assert_eq!(s("one ^abc\r\n\n| a |\n|---|\n\n^def\n![[n#^abc]] [[n#^abc|label]] [[n#Head]]\n"), "one\r\n\n| a |\n|---|\n\n\n![[n]] [[n|label]] [[n#Head]]\n");
        for same in ["```\nx ^abc\n```\n", "2^10 and x^y", "`a ^b`", "- [ ] pay ^gt-abc123"] {
            assert_eq!(s(same), same, "{same:?}");
        }
    }

    #[test]
    fn buttons_are_parsed_strictly() {
        let button = parse_button("label: Add task\nicon: \u{2705}\n---\n- [ ] {{cursor}}\n").unwrap();
        assert_eq!((button.label.as_str(), button.icon.as_str(), button.insert.as_str(), button.body.as_str()), ("Add task", "\u{2705}", "below", "- [ ] {{cursor}}"));
        assert_eq!(parse_button("label: a\ninsert: end\n---\nx\n```js\n1\n```").unwrap().insert, "end");
        for broken in ["", "label: a", "label: a\n---\n", "---\nx", "label: \n---\nx", "label: a\nrun: calc\n---\nx", "label: a\ninsert: left\n---\nx"] {
            assert_eq!(parse_button(broken), None, "{broken:?}");
        }
    }

    #[test]
    fn the_tag_of_a_bookmark_is_exact() {
        assert!(is_format_tag(BOOKMARK));
        for no in ["<div class=\"nd-bookmark\" onclick=\"x()\">", "<div class=\"nd-bookmark x\">", "<div class='nd-bookmark'>", "<span class=\"nd-bookmark\">"] {
            assert!(!is_format_tag(no), "{no}");
        }
        assert_eq!(strip_format_tags(&format!("{BOOKMARK}\n\n[T](https://e.com/)\n\n</div>")), "\n\n[T](https://e.com/)\n\n");
    }

    #[test]
    fn breadcrumbs_name_the_folders_and_the_note() {
        let names = crumbs("Notes", "A & B/Trip.plan.md");
        assert_eq!(names, ["Notes", "A & B", "Trip.plan"]);
        let html = fill_breadcrumb(&format!("<p>x</p>\n{BREADCRUMB}\n"), &names);
        assert!(html.contains("<span>A &amp; B</span>"), "{html}");
    }
}

#[cfg(test)]
mod sync_id_tests {
    use super::*;

    #[test]
    fn a_sync_id_may_follow_the_blocks_own() {
        assert_eq!(split_block_ids("- [ ] a ^k3f9a2 ^gt-ab12cd"), Some(("- [ ] a", "k3f9a2", Some("gt-ab12cd"))));
        assert_eq!(split_block_id("- [ ] a ^k3f9a2 ^gt-ab12cd"), Some(("- [ ] a", "k3f9a2")));
        assert_eq!(split_block_id("- [ ] a ^gt-ab12cd"), Some(("- [ ] a", "gt-ab12cd")));
        // Only the sync's own shape pairs, and only behind a block's own id.
        assert_eq!(split_block_id("x ^a ^gt-1"), Some(("x ^a", "gt-1")));
        assert_eq!(split_block_id("x ^a ^b"), Some(("x ^a", "b")));
        assert_eq!(split_block_id("x ^gt-aaaaaa ^gt-bbbbbb"), Some(("x ^gt-aaaaaa", "gt-bbbbbb")));
        // The search text keeps the sync's id, which the sync looks for.
        assert_eq!(strip_block_ids("- [ ] a ^k3f9a2 ^gt-ab12cd\n"), "- [ ] a ^gt-ab12cd\n");
        assert_eq!(strip_own_ids("- [ ] a ^k3f9a2 ^gt-ab12cd\n"), "- [ ] a\n");
    }
}
