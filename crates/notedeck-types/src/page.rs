//! Pages: Markdown notes with `editor: page` in their front matter.

use crate::daily::front_matter;

/// The `editor` property that makes a note a page. Any other value means a normal note.
pub const PROPERTY: &str = "editor";
pub const VALUE: &str = "page";

/// Page header front-matter properties.
pub const ICON_PROPERTY: &str = "icon";
pub const COVER_PROPERTY: &str = "cover";
pub const COVER_POS_PROPERTY: &str = "cover_pos";

/// Per-page Notion-style settings front-matter properties.
pub const FONT_PROPERTY: &str = "font";
pub const SMALL_TEXT_PROPERTY: &str = "small_text";
pub const FULL_WIDTH_PROPERTY: &str = "full_width";
pub const LOCKED_PROPERTY: &str = "locked";

/// Default vertical crop position (percentage from top) for cover images.
pub const DEFAULT_COVER_POS: u8 = 50;

/// Built-in cover presets shared 1:1 with `editor/src/page-header.js`.
pub const COVER_PRESETS: [(&str, &str); 12] = [
    ("gradient:ocean", "linear-gradient(135deg, #0ea5e9 0%, #2563eb 50%, #1e3a8a 100%)"),
    ("gradient:sunset", "linear-gradient(135deg, #f97316 0%, #ec4899 55%, #7e22ce 100%)"),
    ("gradient:aurora", "linear-gradient(135deg, #10b981 0%, #06b6d4 50%, #6366f1 100%)"),
    ("gradient:forest", "linear-gradient(135deg, #064e3b 0%, #047857 55%, #34d399 100%)"),
    ("gradient:rose", "linear-gradient(135deg, #fda4af 0%, #fb7185 50%, #be123c 100%)"),
    ("gradient:slate", "linear-gradient(135deg, #475569 0%, #334155 55%, #0f172a 100%)"),
    ("color:sand", "#e8dcc8"),
    ("color:sky", "#bae6fd"),
    ("color:lavender", "#ddd6fe"),
    ("color:sage", "#bbf7d0"),
    ("color:charcoal", "#334155"),
    ("color:terracotta", "#c26a4a"),
];

/// Allowed image file extensions for relative library cover paths.
pub const COVER_IMAGE_EXTENSIONS: [&str; 8] = ["png", "jpg", "jpeg", "gif", "webp", "svg", "avif", "bmp"];

/// Maximum Unicode scalar values accepted for a page `icon`.
const MAX_ICON_CHARS: usize = 32;

/// A validated page cover: either a built-in preset or a safe relative library image path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cover {
    Preset { id: &'static str, css: &'static str },
    Image(String),
}

/// Validated page header metadata read from YAML front matter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageHeader {
    pub icon: Option<String>,
    pub cover: Option<Cover>,
    pub cover_pos: u8,
}

impl Default for PageHeader {
    fn default() -> Self {
        Self { icon: None, cover: None, cover_pos: DEFAULT_COVER_POS }
    }
}

impl PageHeader {
    pub fn is_empty(&self) -> bool {
        self.icon.is_none() && self.cover.is_none()
    }
}

/// Typography style for a page (`sans` default, `serif`, or `mono`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageFont {
    #[default]
    Sans,
    Serif,
    Mono,
}

impl PageFont {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sans => "sans",
            Self::Serif => "serif",
            Self::Mono => "mono",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "serif" => Self::Serif,
            "mono" => Self::Mono,
            _ => Self::Sans,
        }
    }
}

/// Validated per-page display and lock settings read from YAML front matter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PageSettings {
    pub font: PageFont,
    pub small_text: bool,
    pub full_width: bool,
    pub locked: bool,
}

impl PageSettings {
    pub fn is_default(self) -> bool {
        self.font == PageFont::Sans && !self.small_text && !self.full_width && !self.locked
    }

    /// CSS classes reflecting these settings (`nd-font-serif`, `nd-font-mono`,
    /// `nd-small-text`, `nd-full-width`, `nd-locked`).
    pub fn css_classes(self) -> Vec<&'static str> {
        let mut classes = Vec::new();
        match self.font {
            PageFont::Sans => {}
            PageFont::Serif => classes.push("nd-font-serif"),
            PageFont::Mono => classes.push("nd-font-mono"),
        }
        if self.small_text {
            classes.push("nd-small-text");
        }
        if self.full_width {
            classes.push("nd-full-width");
        }
        if self.locked {
            classes.push("nd-locked");
        }
        classes
    }
}

/// Whether `key` is one of the page-header front-matter properties hidden from property tables.
pub fn is_header_property(key: &str) -> bool {
    matches!(key.trim(), ICON_PROPERTY | COVER_PROPERTY | COVER_POS_PROPERTY)
}

/// Whether `key` is one of the per-page settings front-matter properties hidden from property tables.
pub fn is_settings_property(key: &str) -> bool {
    matches!(key.trim(), FONT_PROPERTY | SMALL_TEXT_PROPERTY | FULL_WIDTH_PROPERTY | LOCKED_PROPERTY)
}

fn parse_yaml_bool(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case("true")
}

/// Extract and validate `font`, `small_text`, `full_width`, and `locked` from a note's YAML front matter.
pub fn parse_settings(text: &str) -> PageSettings {
    let mut settings = PageSettings::default();
    let Some(found) = front_matter(text) else { return settings };
    for line in text[found.open..found.close].lines() {
        let line = line.trim_end_matches('\r');
        // Top-level keys only (no leading indentation).
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else { continue };
        let key = key.trim();
        let val = unquote_yaml_scalar(rest);
        match key {
            FONT_PROPERTY => settings.font = PageFont::parse(&val),
            SMALL_TEXT_PROPERTY => settings.small_text = parse_yaml_bool(&val),
            FULL_WIDTH_PROPERTY => settings.full_width = parse_yaml_bool(&val),
            LOCKED_PROPERTY => settings.locked = parse_yaml_bool(&val),
            _ => {}
        }
    }
    settings
}

/// Look up the CSS `background` value of a built-in cover preset ID.
pub fn cover_preset_css(id: &str) -> Option<&'static str> {
    COVER_PRESETS.iter().find_map(|(k, v)| (*k == id).then_some(*v))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Strictly check a single path segment (including percent-encoded forms).
fn is_safe_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." {
        return false;
    }
    let bytes = seg.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let (Some(hi), Some(lo)) = (bytes.get(i + 1).copied().and_then(hex_val), bytes.get(i + 2).copied().and_then(hex_val)) else {
                return false;
            };
            let val = (hi << 4) | lo;
            if val == 0 || matches!(val, b'/' | b'\\' | b':' | b'?' | b'#' | b'"' | b'<' | b'>' | b'|' | b'*') {
                return false;
            }
            decoded.push(val);
            i += 3;
        } else {
            let b = bytes[i];
            if b == 0 || matches!(b, b'\\' | b':' | b'?' | b'#' | b'"' | b'<' | b'>' | b'|' | b'*') {
                return false;
            }
            decoded.push(b);
            i += 1;
        }
    }
    let Ok(s) = std::str::from_utf8(&decoded) else { return false };
    if s.is_empty() || s == "." || s == ".." {
        return false;
    }
    if s.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '?' | '#' | '"' | '<' | '>' | '|' | '*')) {
        return false;
    }
    true
}

/// Whether `raw` is a safe relative library image path for a page cover.
/// Blocks absolute paths, backslashes, `..` traversal (including percent-encoded `%2e%2e`, `%2f`, `%5c`),
/// URL schemes (`http:`, `https:`, `javascript:`, `data:`, `file:`, `notefile:`, etc.),
/// query/fragment markers, control chars, and non-image extensions.
/// Spaces encoded as `%20` (as returned by `mdlinks::encode_path`) are allowed.
pub fn is_safe_cover_path(raw: &str) -> bool {
    if raw.is_empty() || raw.trim() != raw {
        return false;
    }
    if raw.starts_with('/') || raw.ends_with('/') {
        return false;
    }
    if raw.chars().any(|c| c.is_control() || matches!(c, '\\' | ':' | '?' | '#' | '"' | '<' | '>' | '|' | '*')) {
        return false;
    }
    let mut last = "";
    for seg in raw.split('/') {
        if !is_safe_segment(seg) {
            return false;
        }
        last = seg;
    }
    let Some((stem, ext)) = last.rsplit_once('.') else { return false };
    if stem.is_empty() {
        return false;
    }
    let lower = ext.to_ascii_lowercase();
    COVER_IMAGE_EXTENSIONS.contains(&lower.as_str())
}

/// Validate a raw `cover` front-matter value into either a built-in preset or safe relative image path.
pub fn validate_cover(raw: &str) -> Option<Cover> {
    if raw.is_empty() {
        return None;
    }
    if let Some((id, css)) = COVER_PRESETS.iter().copied().find(|(id, _)| *id == raw) {
        return Some(Cover::Preset { id, css });
    }
    if is_safe_cover_path(raw) {
        return Some(Cover::Image(raw.to_string()));
    }
    None
}

/// Sanitize a raw `icon` front-matter value (non-empty single line, no control chars, bounded length).
pub fn sanitize_icon(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    if trimmed.chars().count() > MAX_ICON_CHARS {
        return None;
    }
    Some(trimmed.to_string())
}

/// Parse `cover_pos` into a clamped integer percentage `0..=100` (default `50`).
pub fn parse_cover_pos(raw: &str) -> u8 {
    let trimmed = raw.trim();
    match trimmed.parse::<f64>() {
        Ok(v) if v.is_finite() => v.round().clamp(0.0, 100.0) as u8,
        _ => DEFAULT_COVER_POS,
    }
}

/// Unquote a single-line YAML scalar (handling double quotes with `\"`/`\\`, single quotes with `''`,
/// and inline ` # comment` after quoted or unquoted values).
fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if let Some(after_open) = s.strip_prefix('"') {
        let mut out = String::with_capacity(after_open.len());
        let mut chars = after_open.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else if c == '"' {
                let tail = chars.as_str().trim_start();
                if tail.is_empty() || tail.starts_with('#') {
                    return out;
                }
                // Trailing non-comment text: keep the literal characters so malformed scalars stay intact.
                out.push('"');
                out.push_str(chars.as_str());
                return s.to_string();
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if let Some(after_open) = s.strip_prefix('\'') {
        let mut out = String::with_capacity(after_open.len());
        let mut chars = after_open.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    let rest: String = chars.collect();
                    let tail = rest.trim_start();
                    if tail.is_empty() || tail.starts_with('#') {
                        return out;
                    }
                    return s.to_string();
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    s.split(" #").next().unwrap_or(s).trim().to_string()
}

/// Extract and validate `icon`, `cover`, and `cover_pos` from a note's YAML front matter.
pub fn parse_header(text: &str) -> PageHeader {
    let mut header = PageHeader::default();
    let Some(found) = front_matter(text) else { return header };
    for line in text[found.open..found.close].lines() {
        let line = line.trim_end_matches('\r');
        // Top-level keys only (no leading indentation).
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else { continue };
        let key = key.trim();
        match key {
            ICON_PROPERTY => header.icon = sanitize_icon(&unquote_yaml_scalar(rest)),
            COVER_PROPERTY => header.cover = validate_cover(&unquote_yaml_scalar(rest)),
            COVER_POS_PROPERTY => header.cover_pos = parse_cover_pos(&unquote_yaml_scalar(rest)),
            _ => {}
        }
    }
    header
}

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

#[cfg(test)]
mod header_tests {
    use super::*;

    #[test]
    fn cover_presets_match_known_ids() {
        assert_eq!(COVER_PRESETS.len(), 12);
        for (id, css) in COVER_PRESETS {
            assert_eq!(cover_preset_css(id), Some(css));
            assert_eq!(validate_cover(id), Some(Cover::Preset { id, css }));
        }
        assert_eq!(validate_cover("gradient:unknown"), None);
        assert_eq!(validate_cover("color:neon"), None);
    }

    #[test]
    fn cover_image_paths_are_strictly_validated() {
        for good in [
            "cover.png",
            "assets/banner.jpg",
            "sub/dir/my%20shot%20(2).webp",
            "img/hero.JPEG",
            "pics/a.gif",
            "pics/a.svg",
            "pics/a.avif",
            "pics/a.bmp",
            "v1.2/pic.name.png",
        ] {
            assert!(is_safe_cover_path(good), "should accept {good:?}");
            assert_eq!(validate_cover(good), Some(Cover::Image(good.to_string())));
        }
        for bad in [
            "",
            "   ",
            " cover.png",
            "cover.png ",
            "/abs/cover.png",
            "//host/cover.png",
            "\\win\\cover.png",
            "assets\\cover.png",
            "../cover.png",
            "assets/../cover.png",
            "assets/..",
            "./cover.png",
            "assets/./cover.png",
            "assets//cover.png",
            "assets/cover.png/",
            "%2e%2e/cover.png",
            "assets/%2E%2E/cover.png",
            "assets%2fcover.png",
            "assets%2Fcover.png",
            "assets%5ccover.png",
            "assets/a%00.png",
            "assets/bad%zz.png",
            "http://example.com/a.png",
            "https://example.com/a.png",
            "javascript:alert(1)//.png",
            "data:image/png;base64,aaa.png",
            "file:///etc/passwd.png",
            "notefile://localhost/1/a.png",
            "C:/cover.png",
            "cover.png?x=1",
            "cover.png#frag",
            "cover.png\n",
            "cover.png\x07",
            "cover.html",
            "cover.exe",
            "cover.txt",
            "cover",
            ".png",
        ] {
            assert!(!is_safe_cover_path(bad), "should reject {bad:?}");
            assert_eq!(validate_cover(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn parse_header_reads_valid_values_and_clamps_cover_pos() {
        let md = "---\neditor: page\nicon: \"\u{1f680}\"\ncover: gradient:ocean\ncover_pos: 140\n---\n# Title\n";
        assert!(is_page(md));
        let h = parse_header(md);
        assert_eq!(h.icon.as_deref(), Some("\u{1f680}"));
        assert_eq!(h.cover, Some(Cover::Preset { id: "gradient:ocean", css: COVER_PRESETS[0].1 }));
        assert_eq!(h.cover_pos, 100);

        let md_img = "\u{feff}---\r\neditor: page\r\nicon: '\u{1f4dd}'\r\ncover: assets/my%20cover.png # hero\r\ncover_pos: -12\r\n...\r\n# Hi\r\n";
        assert!(is_page(md_img));
        let h = parse_header(md_img);
        assert_eq!(h.icon.as_deref(), Some("\u{1f4dd}"));
        assert_eq!(h.cover, Some(Cover::Image("assets/my%20cover.png".to_string())));
        assert_eq!(h.cover_pos, 0);

        let md_bad = "---\neditor: page\nicon: \"bad\\nctrl\"\ncover: https://evil.test/x.png\ncover_pos: nope\n---\n# Hi\n";
        let h = parse_header(md_bad);
        assert_eq!(h.icon, None);
        assert_eq!(h.cover, None);
        assert_eq!(h.cover_pos, DEFAULT_COVER_POS);

        assert!(parse_header("# No front matter\n").is_empty());
        assert!(is_header_property("icon") && is_header_property("cover") && is_header_property("cover_pos"));
        assert!(!is_header_property("editor") && !is_header_property("tags"));
    }

    #[test]
    fn parse_header_ignores_indented_keys() {
        let md = "---\nmeta:\n  icon: \u{1f525}\n  cover: gradient:ocean\n  cover_pos: 10\n---\n";
        assert_eq!(parse_header(md), PageHeader::default());
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn parse_settings_defaults_when_missing_or_invalid() {
        assert_eq!(parse_settings("# Plain note\n"), PageSettings::default());
        assert!(parse_settings("# Plain note\n").is_default());
        assert!(parse_settings("# Plain note\n").css_classes().is_empty());

        let md = "---\neditor: page\nfont: comic-sans\nsmall_text: maybe\nfull_width: 1\nlocked: no\n---\n";
        let s = parse_settings(md);
        assert_eq!(s, PageSettings::default());
        assert!(s.is_default());
        assert!(s.css_classes().is_empty());
    }

    #[test]
    fn parse_settings_reads_valid_values_and_builds_classes() {
        let md = "---\neditor: page\nfont: serif\nsmall_text: true\nfull_width: true\nlocked: true\n---\n# Title\n";
        let s = parse_settings(md);
        assert_eq!(s.font, PageFont::Serif);
        assert!(s.small_text);
        assert!(s.full_width);
        assert!(s.locked);
        assert!(!s.is_default());
        assert_eq!(s.css_classes(), vec!["nd-font-serif", "nd-small-text", "nd-full-width", "nd-locked"]);

        let md_mono = "\u{feff}---\r\neditor: page\r\nfont: \"MONO\" # type\r\nsmall_text: 'true'\r\nfull_width: false\r\nlocked: TRUE\r\n...\r\n# Hi\r\n";
        let s_mono = parse_settings(md_mono);
        assert_eq!(s_mono.font, PageFont::Mono);
        assert_eq!(s_mono.font.as_str(), "mono");
        assert!(s_mono.small_text);
        assert!(!s_mono.full_width);
        assert!(s_mono.locked);
        assert_eq!(s_mono.css_classes(), vec!["nd-font-mono", "nd-small-text", "nd-locked"]);

        let md_sans = "---\neditor: page\nfont: sans\n---\n";
        assert_eq!(parse_settings(md_sans).font, PageFont::Sans);
        assert_eq!(parse_settings(md_sans).font.as_str(), "sans");
        assert!(parse_settings(md_sans).css_classes().is_empty());
    }

    #[test]
    fn parse_settings_ignores_indented_keys_and_identifies_property_names() {
        let md = "---\nmeta:\n  font: mono\n  small_text: true\n  full_width: true\n  locked: true\n---\n";
        assert_eq!(parse_settings(md), PageSettings::default());

        for k in ["font", "small_text", "full_width", "locked", " locked "] {
            assert!(is_settings_property(k), "{k}");
        }
        for k in ["editor", "icon", "cover", "cover_pos", "tags"] {
            assert!(!is_settings_property(k), "{k}");
        }
    }
}
