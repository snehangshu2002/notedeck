//! Markdown rendering (CommonMark + GitHub extensions) via comrak with syntect highlighting,
//! plus standalone line-numbered code highlighting for text/code files.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::OnceLock;

use comrak::adapters::SyntaxHighlighterAdapter;
use comrak::html::Anchorizer;
use comrak::nodes::{Ast, AstNode, LineColumn, NodeList, NodeValue};
use comrak::{format_html_with_plugins, markdown_to_html_with_plugins, parse_document, Arena, Options, Plugins};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::html::{
    css_for_theme_with_class_style, styled_line_to_highlighted_html, ClassStyle,
    ClassedHTMLGenerator, IncludeBackground,
};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

pub use notedeck_types::{HeadingItem, Rendered, WordStats};

use notedeck_types::page;

/// Text and background colours; the editor imports the same file.
const COLOR_CSS: &str = include_str!("../../ui/nd-colors.css");

const CLASS_STYLE: ClassStyle = ClassStyle::Spaced;
const MAX_HIGHLIGHT_BYTES: usize = 512 * 1024;
const MAX_HIGHLIGHT_LINES: usize = 10_000;

fn syntax_set() -> &'static SyntaxSet {
    static SS: OnceLock<SyntaxSet> = OnceLock::new();
    SS.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn theme_set() -> &'static ThemeSet {
    static TS: OnceLock<ThemeSet> = OnceLock::new();
    TS.get_or_init(ThemeSet::load_defaults)
}

fn pick_theme(theme: &str) -> &'static Theme {
    let ts = theme_set();
    if theme == "dark" {
        ts.themes
            .get("base16-eighties.dark")
            .or_else(|| ts.themes.get("base16-ocean.dark"))
            .or_else(|| ts.themes.values().next())
            .expect("syntect has default themes")
    } else {
        ts.themes
            .get("InspiredGitHub")
            .or_else(|| ts.themes.get("base16-ocean.light"))
            .or_else(|| ts.themes.values().next())
            .expect("syntect has default themes")
    }
}

fn map_lang_token(raw: &str) -> &str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "rs" | "rust" => "rs",
        "py" | "python" | "pyw" => "py",
        "js" | "mjs" | "cjs" | "javascript" | "jsx" => "js",
        "ts" | "mts" | "cts" | "typescript" | "tsx" => "js",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "yml" | "yaml" => "yaml",
        "sql" => "sql",
        "sh" | "bash" | "zsh" | "shell" | "console" => "sh",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "c++" => "cpp",
        "html" | "htm" | "xhtml" | "svg" => "html",
        "css" | "scss" | "less" => "css",
        "xml" => "xml",
        "md" | "markdown" | "mdown" | "mkd" => "md",
        "go" | "golang" => "go",
        "java" => "java",
        "lua" => "lua",
        "rb" | "ruby" => "rb",
        "php" => "php",
        "cs" | "csharp" => "cs",
        "ini" | "cfg" | "conf" => "ini",
        "diff" | "patch" => "diff",
        "tex" | "latex" => "tex",
        _ => raw,
    }
}

fn find_syntax<'a>(ss: &'a SyntaxSet, token: &str, text: &str) -> &'a SyntaxReference {
    let mapped = map_lang_token(token);
    if !mapped.is_empty() {
        if let Some(s) = ss.find_syntax_by_token(mapped) {
            return s;
        }
        if let Some(s) = ss.find_syntax_by_extension(mapped) {
            return s;
        }
        // Helpful fallbacks for languages absent from Sublime's minimal default pack.
        let fallback = match mapped {
            "toml" | "ini" | "cfg" | "conf" => Some("INI"),
            "yml" | "yaml" => Some("YAML"),
            "json" => Some("JSON"),
            "sh" => Some("Bourne Again Shell (bash)"),
            "cpp" => Some("C++"),
            "cs" => Some("C#"),
            _ => None,
        };
        if let Some(name) = fallback {
            if let Some(s) = ss.find_syntax_by_name(name) {
                return s;
            }
        }
    }
    if !token.is_empty() {
        if let Some(s) = ss.find_syntax_by_token(token) {
            return s;
        }
        if let Some(s) = ss.find_syntax_by_extension(token) {
            return s;
        }
    }
    ss.find_syntax_by_first_line(text)
        .unwrap_or_else(|| ss.find_syntax_plain_text())
}

fn write_escaped(out: &mut dyn Write, s: &str) -> io::Result<()> {
    for b in s.bytes() {
        match b {
            b'<' => out.write_all(b"&lt;")?,
            b'>' => out.write_all(b"&gt;")?,
            b'&' => out.write_all(b"&amp;")?,
            b'"' => out.write_all(b"&quot;")?,
            _ => out.write_all(&[b])?,
        }
    }
    Ok(())
}

fn push_escaped(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}

fn push_attr_escaped(out: &mut String, s: &str) {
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

/// Render validated `icon`, `cover`, and `cover_pos` from front matter as a Reading View header.
/// Presets use CSS classes generated from `page::COVER_PRESETS` (no inline styles); image covers
/// accept only `page::is_safe_cover_path`-validated relative paths with HTML-escaped attributes.
fn render_page_header(text: &str) -> String {
    let header = page::parse_header(text);
    if header.is_empty() {
        return String::new();
    }
    let mut out = String::from("<header class=\"nd-page-header");
    if header.cover.is_some() {
        out.push_str(" has-cover");
    }
    if header.icon.is_some() {
        out.push_str(" has-icon");
    }
    out.push_str("\">");
    match &header.cover {
        Some(page::Cover::Preset { id, .. }) => {
            out.push_str("<div class=\"nd-page-cover nd-page-cover-preset\" data-cover=\"");
            push_attr_escaped(&mut out, id);
            out.push_str("\" aria-hidden=\"true\"></div>");
        }
        Some(page::Cover::Image(rel)) => {
            out.push_str("<div class=\"nd-page-cover nd-page-cover-img\"><img class=\"nd-page-cover-el\" src=\"");
            push_attr_escaped(&mut out, rel);
            out.push_str(&format!("\" alt=\"\" style=\"object-position:center {}%\"></div>", header.cover_pos));
        }
        None => {}
    }
    if let Some(icon) = &header.icon {
        out.push_str("<div class=\"nd-page-icon\" aria-hidden=\"true\">");
        push_escaped(&mut out, icon);
        out.push_str("</div>");
    }
    out.push_str("</header>\n");
    out
}

struct SyntectAdapter;

impl SyntaxHighlighterAdapter for SyntectAdapter {
    fn write_highlighted(
        &self,
        output: &mut dyn Write,
        lang: Option<&str>,
        code: &str,
    ) -> io::Result<()> {
        let lang_str = lang.unwrap_or("").trim();
        if code.len() > MAX_HIGHLIGHT_BYTES || lang_str.is_empty() {
            return write_escaped(output, code);
        }
        let ss = syntax_set();
        let syntax = find_syntax(ss, lang_str, code);
        if syntax.name == "Plain Text" {
            return write_escaped(output, code);
        }
        let mut gen = ClassedHTMLGenerator::new_with_class_style(syntax, ss, CLASS_STYLE);
        for line in LinesWithEndings::from(code) {
            if gen.parse_html_for_line_which_includes_newline(line).is_err() {
                return write_escaped(output, code);
            }
        }
        let html = gen.finalize();
        output.write_all(html.as_bytes())
    }

    fn write_pre_tag(
        &self,
        output: &mut dyn Write,
        mut attributes: HashMap<String, String>,
    ) -> io::Result<()> {
        let entry = attributes.entry("class".to_string()).or_default();
        if !entry.is_empty() {
            entry.push(' ');
        }
        entry.push_str("nd-hl");
        write_tag(output, "pre", &attributes)
    }

    fn write_code_tag(
        &self,
        output: &mut dyn Write,
        attributes: HashMap<String, String>,
    ) -> io::Result<()> {
        write_tag(output, "code", &attributes)
    }
}

fn write_tag(
    output: &mut dyn Write,
    tag: &str,
    attributes: &HashMap<String, String>,
) -> io::Result<()> {
    output.write_all(b"<")?;
    output.write_all(tag.as_bytes())?;
    let mut keys: Vec<&String> = attributes.keys().collect();
    keys.sort();
    for k in keys {
        output.write_all(b" ")?;
        output.write_all(k.as_bytes())?;
        output.write_all(b"=\"")?;
        write_escaped(output, &attributes[k])?;
        output.write_all(b"\"")?;
    }
    output.write_all(b">")
}

pub(crate) fn options() -> Options<'static> {
    let mut o = Options::default();
    o.extension.strikethrough = true;
    o.extension.table = true;
    o.extension.autolink = true;
    o.extension.tasklist = true;
    o.extension.footnotes = true;
    o.extension.superscript = true;
    o.extension.header_ids = Some(String::new());
    o.extension.front_matter_delimiter = Some("---".into());
    // $…$ / $$…$$ and ```math become <span data-math-style>; KaTeX renders them in the preview frame.
    o.extension.math_dollars = true;
    o.extension.math_code = true;
    // [[note]] and [[note#heading|label]]; `enrich` turns them into marked links.
    o.extension.wikilinks_title_after_pipe = true;
    o.parse.smart = true;
    // Raw HTML is allowed: notes are shown in a sandboxed frame.
    o.render.unsafe_ = true;
    // data-sourcepos lets the preview and the editor scroll to the same line.
    o.render.sourcepos = true;
    o
}

pub fn render(text: &str) -> String {
    render_full(text).html
}

/// Render Markdown for the app's own page, which has no sandbox: HTML in it is shown as text and
/// `javascript:` links are dropped. A frame in there could read every library.
pub fn render_inert(text: &str) -> String {
    let mut o = options();
    o.render.unsafe_ = false;
    o.render.escape = true;
    render_with(text, &o, false, false).html
}

/// The text of a synced copy, which is drawn in the app's own page (no sandbox): drawn as
/// Markdown, with HTML of the note shown as text and nothing in it that runs or navigates.
pub fn render_copy(text: &str) -> String {
    let mut o = options();
    o.render.sourcepos = false;
    o.extension.header_ids = None;
    let html = render_with(text, &o, false, true).html;
    // A second wall behind `neuter`: only what is listed here is left.
    ammonia::Builder::default()
        .add_tags(["input", "svg", "path", "circle", "section", "mark", "details", "summary", "nav", "u"])
        .add_generic_attributes(["class", "data-math-style", "data-wikilink", "data-embed", "aria-disabled"])
        .add_tag_attributes("input", ["type", "checked", "disabled", "data-line"])
        .add_tag_attributes("svg", ["viewBox", "aria-hidden"])
        .add_tag_attributes("path", ["d"])
        .add_tag_attributes("circle", ["cx", "cy", "r"])
        .add_tag_attributes("details", ["open"])
        .add_tag_attributes("ol", ["start"])
        .add_url_schemes(["tel"])
        .link_rel(None)
        .clean(&html)
        .to_string()
}

/// Take what could run or navigate out of a parsed note: HTML other than the formatting tags
/// becomes text, and script links lose their address.
fn neuter<'a>(root: &'a AstNode<'a>) {
    let dangerous = |url: &str| {
        let url: String = url.chars().filter(|c| !c.is_ascii_control() && *c != ' ').collect::<String>().to_ascii_lowercase();
        ["javascript:", "vbscript:", "data:", "file:"].iter().any(|s| url.starts_with(s))
    };
    for node in root.descendants() {
        let mut data = node.data.borrow_mut();
        let next = match &mut data.value {
            NodeValue::HtmlInline(html) if !page::is_format_tag(html) => Some(NodeValue::Text(html.clone())),
            NodeValue::HtmlBlock(block) if !page::only_format_tags(&block.literal) => {
                let mut literal = String::from("<pre>");
                push_escaped(&mut literal, &block.literal);
                literal.push_str("</pre>\n");
                Some(NodeValue::HtmlBlock(comrak::nodes::NodeHtmlBlock { block_type: 6, literal }))
            }
            NodeValue::Link(link) | NodeValue::Image(link) => {
                if dangerous(&link.url) {
                    link.url.clear();
                }
                None
            }
            _ => None,
        };
        if let Some(next) = next {
            data.value = next;
        }
    }
}

/// Take the block id off the end of a paragraph or heading. A line that was only the id goes.
fn hide_block_id<'a>(block: &'a AstNode<'a>) {
    // The text nodes the last line ends in (comrak splits text at a caret).
    let mut tail: Vec<&'a AstNode<'a>> = Vec::new();
    for child in block.children() {
        match &child.data.borrow().value {
            NodeValue::Text(_) => tail.push(child),
            _ => tail.clear(),
        }
    }
    let mut text = String::new();
    for node in &tail {
        if let NodeValue::Text(t) = &node.data.borrow().value {
            text.push_str(t);
        }
    }
    let Some((before, _)) = page::split_block_id(&text) else { return };
    // Right after a mark (`**a**^x`) there is no space: not an id.
    let glued = before.is_empty() && !text.starts_with([' ', '\t']) && tail.first().and_then(|f| f.previous_sibling()).is_some_and(|p| {
        !matches!(p.data.borrow().value, NodeValue::SoftBreak | NodeValue::LineBreak)
    });
    if glued {
        return;
    }
    let mut keep = before.len();
    for node in &tail {
        if let NodeValue::Text(t) = &mut node.data.borrow_mut().value {
            let mut end = keep.min(t.len());
            while !t.is_char_boundary(end) {
                end -= 1;
            }
            keep -= end;
            t.truncate(end);
        }
    }
    let empty = |n: &'a AstNode<'a>| matches!(&n.data.borrow().value, NodeValue::Text(t) if t.is_empty());
    if block.children().all(|c| empty(c) || matches!(c.data.borrow().value, NodeValue::SoftBreak | NodeValue::LineBreak)) {
        block.detach();
    }
}

/// Block ids are not shown. With `cards`, buttons and bookmarks are drawn too.
fn draw_blocks<'a>(arena: &'a Arena<AstNode<'a>>, root: &'a AstNode<'a>, cards: bool) {
    let block = |html: String, start: LineColumn| -> &'a AstNode<'a> {
        let value = NodeValue::HtmlBlock(comrak::nodes::NodeHtmlBlock { block_type: 6, literal: html });
        arena.alloc(AstNode::new(RefCell::new(Ast::new(value, start))))
    };
    for node in root.descendants().collect::<Vec<_>>() {
        let start = node.data.borrow().sourcepos.start;
        let value = node.data.borrow().value.clone();
        match value {
            NodeValue::Paragraph | NodeValue::Heading(_) => hide_block_id(node),
            NodeValue::CodeBlock(cb) if cards && cb.fenced && cb.info.split_whitespace().next() == Some(page::BUTTON_INFO) => {
                let Some(button) = page::parse_button(&cb.literal) else { continue };
                let mut html = format!("<div class=\"nd-button-block\" data-sourcepos=\"{0}:1-{0}:1\"><span class=\"nd-button\" aria-disabled=\"true\">", start.line);
                if !button.icon.is_empty() {
                    push_escaped(&mut html, &button.icon);
                    html.push(' ');
                }
                push_escaped(&mut html, &button.label);
                html.push_str("</span></div>\n");
                node.insert_before(block(html, start));
                node.detach();
            }
            NodeValue::HtmlBlock(b) if cards && b.literal.trim() == page::BOOKMARK => draw_bookmark(node, &block),
            _ => {}
        }
    }
}

/// `<div class="nd-bookmark">`, a paragraph with one web link, paragraphs of description and
/// `</div>` as a card. Any other form stays as it is.
fn draw_bookmark<'a>(open: &'a AstNode<'a>, block: &dyn Fn(String, LineColumn) -> &'a AstNode<'a>) {
    let Some(first) = open.next_sibling() else { return };
    if !matches!(first.data.borrow().value, NodeValue::Paragraph) {
        return;
    }
    let Some(link) = first.first_child().filter(|l| l.next_sibling().is_none()) else { return };
    let url = match &link.data.borrow().value {
        NodeValue::Link(l) => l.url.clone(),
        _ => return,
    };
    let Some(host) = reqwest::Url::parse(&url).ok().filter(|u| matches!(u.scheme(), "http" | "https")).and_then(|u| u.host_str().map(String::from)) else {
        return;
    };
    let mut parts = vec![first];
    let mut description = String::new();
    let mut next = first.next_sibling();
    loop {
        let Some(node) = next else { return };
        next = node.next_sibling();
        parts.push(node);
        match &node.data.borrow().value {
            NodeValue::Paragraph => {
                if !description.is_empty() {
                    description.push(' ');
                }
                collect_text(node, &mut description);
            }
            NodeValue::HtmlBlock(b) if b.literal.trim() == "</div>" => break,
            _ => return,
        }
    }
    let mut title = String::new();
    collect_text(link, &mut title);
    let start = open.data.borrow().sourcepos.start;
    let mut html = format!("<div class=\"nd-bookmark\" data-sourcepos=\"{0}:1-{0}:1\"><a class=\"nd-bookmark-card\" href=\"", start.line);
    push_escaped(&mut html, &url);
    html.push_str("\"><span class=\"nd-bookmark-title\">");
    push_escaped(&mut html, if title.trim().is_empty() { &url } else { &title });
    html.push_str("</span>");
    if !description.trim().is_empty() {
        html.push_str("<span class=\"nd-bookmark-desc\">");
        push_escaped(&mut html, &description);
        html.push_str("</span>");
    }
    html.push_str("<span class=\"nd-bookmark-host\">");
    push_escaped(&mut html, &host);
    html.push_str("</span></a></div>\n");
    open.insert_before(block(html, start));
    open.detach();
    parts.into_iter().for_each(|p| p.detach());
}

/// Everything in a note that runs, or is fetched or pulled in, when the note is shown.
fn active_parts(text: &str) -> Vec<String> {
    let arena = Arena::new();
    let root = parse_document(&arena, strip_front_matter(text), &options());
    let mut out = Vec::new();
    for node in root.descendants() {
        let part = match &node.data.borrow().value {
            // The tags pages are saved with run and load nothing.
            NodeValue::HtmlInline(html) => (!page::is_format_tag(html)).then(|| html.clone()),
            NodeValue::HtmlBlock(block) => {
                if page::only_format_tags(&block.literal) {
                    // The title of a toggle heading is drawn as Markdown.
                    if let Some(toggle) = toggle_heading(&block.literal) {
                        out.extend(active_parts(toggle.title));
                    }
                    None
                } else {
                    Some(block.literal.clone())
                }
            }
            NodeValue::Image(link) => Some(format!("image {}", link.url)),
            NodeValue::Link(link) => {
                let url = link.url.trim().to_ascii_lowercase();
                ["javascript:", "vbscript:", "data:"].iter().any(|s| url.starts_with(s)).then(|| format!("link {url}"))
            }
            // `![[embeds]]`, which `split_marks` finds in text.
            NodeValue::Text(text) if text.contains("![[") => Some(format!("embed {text}")),
            NodeValue::CodeBlock(cb) if cb.info.trim_start().to_ascii_lowercase().starts_with("html-live") => Some(cb.literal.clone()),
            _ => None,
        };
        out.extend(part);
    }
    out
}

/// Whether `new` runs or loads something that `old` did not: asked before text from outside is
/// written into a note.
pub fn adds_active_content(old: &str, new: &str) -> bool {
    let mut had = active_parts(old);
    active_parts(new).into_iter().any(|part| match had.iter().position(|h| *h == part) {
        Some(i) => {
            had.swap_remove(i);
            false
        }
        None => true,
    })
}

/// Render Markdown and, from the same parse, its outline and word statistics.
pub fn render_full(text: &str) -> Rendered {
    render_with(text, &options(), true, false)
}

/// `live_blocks`: for a preview frame. `copy`: see `render_copy`. Neither: `render_inert`.
fn render_with(text: &str, o: &Options, live_blocks: bool, copy: bool) -> Rendered {
    let adapter = SyntectAdapter;
    let mut plugins = Plugins::default();
    plugins.render.codefence_syntax_highlighter = Some(&adapter);

    // Front matter is replaced by blank lines, so that source lines in the HTML and the outline
    // are lines of the file.
    let body = strip_front_matter(text);
    let padded;
    let source = if body.len() < text.len() {
        let lines = text[..text.len() - body.len()].matches('\n').count();
        padded = format!("{}{body}", "\n".repeat(lines));
        padded.as_str()
    } else {
        text
    };

    // For the app's own page: the exact formatting tags stay tags, all other HTML stays text.
    // Each is put in after drawing, for a mark with a number that the text can't guess.
    let secret = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0u8);
    let mark = |i: usize| format!("\u{e000}{secret:016x}-{i}\u{e001}");
    let arena = Arena::new();
    let root = parse_document(&arena, source, o);
    let mut tags = Vec::new();
    if !live_blocks && !copy {
        for node in root.descendants() {
            let mut data = node.data.borrow_mut();
            let tag = match &data.value {
                NodeValue::HtmlInline(html) if page::is_format_tag(html) => html.clone(),
                NodeValue::HtmlBlock(block) if page::only_format_tags(&block.literal) => block.literal.clone(),
                _ => continue,
            };
            data.value = NodeValue::Text(mark(tags.len()));
            tags.push(tag);
        }
    }
    if copy {
        neuter(root);
    }
    // For the app's page without a sandbox (`render_inert`) buttons and bookmarks stay source.
    draw_blocks(&arena, root, live_blocks || copy);
    enrich(&arena, root);

    // comrak anchorizes every heading in document order; doing the same with a fresh
    // Anchorizer reproduces its ids exactly, including the -1, -2 suffixes of duplicates.
    let mut anchorizer = Anchorizer::new();
    // Toggle headings are HTML to comrak, so their ids are a series of their own.
    let mut toggles = Anchorizer::new();
    let mut outline = Vec::new();
    for node in root.descendants() {
        let mut live_html: Option<String> = None;
        {
            let data = node.data.borrow();
            match &data.value {
                NodeValue::CodeBlock(cb)
                    if live_blocks && cb
                        .info
                        .split_whitespace()
                        .next()
                        .map(|lang| lang.eq_ignore_ascii_case("html-live"))
                        .unwrap_or(false) =>
                {
                    let mut escaped = String::with_capacity(cb.literal.len());
                    for ch in cb.literal.chars() {
                        match ch {
                            '<' => escaped.push_str("&lt;"),
                            '>' => escaped.push_str("&gt;"),
                            '&' => escaped.push_str("&amp;"),
                            '"' => escaped.push_str("&quot;"),
                            _ => escaped.push(ch),
                        }
                    }
                    live_html = Some(format!(
                        "<div class=\"nd-html-live\" data-nd-html-live=\"{escaped}\"><pre class=\"nd-html-live-src\"><code>{escaped}</code></pre></div>\n"
                    ));
                }
                // ```mermaid: the frame's bridge draws it; the source stays for errors.
                NodeValue::CodeBlock(cb) if live_blocks && is_mermaid(&cb.info) => {
                    let pos = data.sourcepos;
                    let mut html = format!(
                        "<div class=\"nd-mermaid\" data-sourcepos=\"{}:{}-{}:{}\"><pre class=\"nd-mermaid-src\"><code>",
                        pos.start.line, pos.start.column, pos.end.line, pos.end.column
                    );
                    push_escaped(&mut html, &cb.literal);
                    html.push_str("</code></pre></div>\n");
                    live_html = Some(html);
                }
                NodeValue::HtmlBlock(block) if live_blocks => {
                    if let Some(toggle) = toggle_heading(&block.literal) {
                        let (words, shown) = heading_title(toggle.title, o);
                        let slug = format!("toggle-{}", toggles.anchorize(words.clone()));
                        let line = data.sourcepos.start.line;
                        let level = toggle.level;
                        live_html = Some(format!(
                            "{}<summary><h{level} id=\"{slug}\" data-sourcepos=\"{line}:1-{line}:1\">{shown}</h{level}></summary>\n",
                            toggle.open
                        ));
                        outline.push(HeadingItem { level, text: words, slug, line: line.saturating_sub(1), index: outline.len() });
                    }
                }
                NodeValue::Heading(h) => {
                    let mut raw = String::new();
                    collect_text(node, &mut raw);
                    let slug = anchorizer.anchorize(raw.clone());
                    if h.level <= 4 {
                        outline.push(HeadingItem {
                            level: h.level,
                            text: raw.trim().to_string(),
                            slug,
                            line: data.sourcepos.start.line.saturating_sub(1),
                            index: outline.len(),
                        });
                    }
                }
                _ => {}
            }
        }
        if let Some(literal) = live_html {
            node.data.borrow_mut().value = NodeValue::HtmlBlock(comrak::nodes::NodeHtmlBlock {
                block_type: 6,
                literal,
            });
        }
    }
    let mut out = Vec::with_capacity(text.len() * 2);
    let mut html = match format_html_with_plugins(root, o, &mut out, &plugins) {
        Ok(()) => String::from_utf8(out).unwrap_or_default(),
        Err(_) => markdown_to_html_with_plugins(source, o, &plugins),
    };
    for (i, tag) in tags.iter().enumerate() {
        html = html.replace(&mark(i), tag);
    }
    if live_blocks && html.contains(page::TOC) {
        // The title of a page is its name, not a part of it.
        let title = usize::from(page::is_page(text) && page::title(text).is_some() && outline.first().is_some_and(|h| h.level == 1));
        html = html.replace(page::TOC, &contents(&outline[title..]));
    }
    if live_blocks {
        let settings = page::parse_settings(text);
        let header_html = render_page_header(text);
        if !header_html.is_empty() {
            html.insert_str(0, &header_html);
        }
        let classes = settings.css_classes();
        if !classes.is_empty() {
            let class_attr = classes.join(" ");
            let badge = if settings.locked {
                "<div class=\"nd-page-lock-badge\" data-locked=\"true\"><svg viewBox=\"0 0 16 16\" width=\"12\" height=\"12\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><rect x=\"3.5\" y=\"7\" width=\"9\" height=\"6.5\" rx=\"1.5\"/><path d=\"M5.5 7V5a2.5 2.5 0 0 1 5 0v2\"/></svg><span>Locked</span></div>\n"
            } else {
                ""
            };
            html = format!("<div class=\"nd-page-body {class_attr}\">{badge}{html}</div>");
        }
    }
    Rendered { html, outline, stats: word_stats(text, true) }
}

struct ToggleHeading<'a> {
    open: &'a str,
    level: u8,
    title: &'a str,
}

/// An HTML block that is the first line of a toggle heading, `<details><summary><h2>…`.
fn toggle_heading(literal: &str) -> Option<ToggleHeading<'_>> {
    let rest = literal.trim();
    let (open, rest) = match rest.strip_prefix("<details>") {
        Some(rest) => ("<details>", rest),
        None => ("<details open>", rest.strip_prefix("<details open>")?),
    };
    let rest = rest.trim_start().strip_prefix("<summary><h")?.strip_suffix("></summary>")?;
    let level = rest.chars().next()?.to_digit(10).filter(|n| (1..=3).contains(n))? as u8;
    let title = rest[1..].strip_prefix('>')?.strip_suffix(format!("</h{level}").as_str())?;
    (!title.contains('\n')).then_some(ToggleHeading { open, level, title })
}

/// The words of a toggle heading's title, and the title drawn.
fn heading_title(title: &str, o: &Options) -> (String, String) {
    let mut o = o.clone();
    o.render.sourcepos = false;
    o.extension.header_ids = None;
    let arena = Arena::new();
    let root = parse_document(&arena, title, &o);
    let mut words = String::new();
    collect_text(root, &mut words);
    let paragraph = root.first_child().filter(|c| matches!(c.data.borrow().value, NodeValue::Paragraph) && c.next_sibling().is_none());
    let shown = paragraph.and_then(|_| {
        let mut out = Vec::new();
        comrak::format_html(root, &o, &mut out).ok()?;
        let html = String::from_utf8(out).ok()?;
        Some(html.trim_end().strip_prefix("<p>")?.strip_suffix("</p>")?.to_string())
    });
    let shown = shown.unwrap_or_else(|| {
        let mut out = String::new();
        push_escaped(&mut out, title);
        out
    });
    (words.trim().to_string(), shown)
}

/// The list that fills a table of contents block.
fn contents(headings: &[HeadingItem]) -> String {
    let top = headings.iter().map(|h| h.level).min().unwrap_or(1);
    let mut out = String::from("<nav class=\"nd-toc\"><ul>");
    for h in headings {
        out.push_str(&format!("<li class=\"lvl-{}\"><a href=\"#", h.level - top + 1));
        push_escaped(&mut out, &h.slug);
        out.push_str("\">");
        push_escaped(&mut out, &h.text);
        out.push_str("</a></li>");
    }
    out.push_str("</ul></nav>");
    out
}

/// Whether a code fence's info string names a Mermaid diagram.
fn is_mermaid(info: &str) -> bool {
    info.split_whitespace().next().is_some_and(|l| l.eq_ignore_ascii_case("mermaid"))
}

/// Icon markup of a callout (Lucide paths, MIT); `editor/src/live-preview.js` has the same set.
fn callout_icon(kind: &str) -> &'static str {
    match kind {
        "tip" => r#"<path d="M9 18h6M10 22h4M15.1 14c.2-1 .7-1.7 1.4-2.5A6 6 0 1 0 6 8c0 1.3.5 2.6 1.5 3.5.8.8 1.2 1.5 1.4 2.5"/>"#,
        "important" => r#"<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2Z"/><path d="M12 7v3M12 13h.01"/>"#,
        "warning" => r#"<path d="m21.7 18-8-14a2 2 0 0 0-3.4 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.7-3Z"/><path d="M12 9v4M12 17h.01"/>"#,
        "caution" => r#"<path d="M7.9 2h8.2L22 7.9v8.2L16.1 22H7.9L2 16.1V7.9Z"/><path d="M12 8v4M12 16h.01"/>"#,
        _ => r#"<circle cx="12" cy="12" r="10"/><path d="M12 16v-4M12 8h.01"/>"#,
    }
}

/// The five looks of a callout. Other names people use (Obsidian's) share the closest one.
fn callout_kind(name: &str) -> &'static str {
    match name {
        "tip" | "hint" | "success" | "check" | "done" => "tip",
        "important" | "question" | "help" | "faq" => "important",
        "warning" | "attention" => "warning",
        "caution" | "danger" | "error" | "failure" | "fail" | "missing" | "bug" => "caution",
        _ => "note",
    }
}

/// `[!type]`, `[!type]-` (folded) or `[!type]+` at the start of a quote: (type, fold sign, length).
fn callout_marker(text: &str) -> Option<(String, Option<char>, usize)> {
    let rest = text.strip_prefix("[!")?;
    let end = rest.find(']')?;
    let name = &rest[..end];
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let mut len = 2 + end + 1;
    let fold = text[len..].chars().next().filter(|c| matches!(c, '-' | '+'));
    if fold.is_some() {
        len += 1;
    }
    Some((name.to_ascii_lowercase(), fold, len))
}

/// Split text at `==highlights==` and `![[embeds]]` (comrak reads the latter as text).
fn split_marks(text: &str) -> Vec<NodeValue> {
    let mut parts = Vec::new();
    let mut rest = text;
    let mut from = 0; // where to look for the next mark in `rest`
    loop {
        let (hl, em) = (rest[from..].find("=="), rest[from..].find("![["));
        let Some(at) = hl.into_iter().chain(em).min().map(|p| p + from) else { break };
        let embed = Some(at - from) == em;
        let (open, close) = if embed { (3, "]]") } else { (2, "==") };
        let inner = &rest[at + open..];
        let body = inner.find(close).map(|n| &inner[..n]).filter(|b| {
            !b.trim().is_empty() && (embed || !b.starts_with([' ', '=']) && !b.ends_with(' '))
        });
        let Some(body) = body else {
            from = at + open;
            continue;
        };
        if at > 0 {
            parts.push(NodeValue::Text(rest[..at].to_string()));
        }
        if embed {
            let (target, label) = body.split_once('|').unwrap_or((body, body));
            let mut html = String::from("<a class=\"nd-embed\" href=\"#\" data-embed=\"");
            push_escaped(&mut html, target.trim());
            html.push_str("\">");
            push_escaped(&mut html, label.trim());
            html.push_str("</a>");
            parts.push(NodeValue::HtmlInline(html));
        } else {
            parts.push(NodeValue::HtmlInline("<mark>".into()));
            parts.push(NodeValue::Text(body.to_string()));
            parts.push(NodeValue::HtmlInline("</mark>".into()));
        }
        rest = &inner[body.len() + 2..];
        from = 0;
    }
    if !rest.is_empty() || parts.is_empty() {
        parts.push(NodeValue::Text(rest.to_string()));
    }
    parts
}

/// Add what Markdown notes have beyond CommonMark: callouts, wikilinks, embeds, highlights and
/// task checkboxes that know their source line. The preview's `frame-bridge.js` makes them work.
fn enrich<'a>(arena: &'a Arena<AstNode<'a>>, root: &'a AstNode<'a>) {
    let make = |value: NodeValue, start: LineColumn| -> &'a AstNode<'a> {
        arena.alloc(AstNode::new(RefCell::new(Ast::new(value, start))))
    };
    let block = |html: String, start: LineColumn| {
        make(NodeValue::HtmlBlock(comrak::nodes::NodeHtmlBlock { block_type: 6, literal: html }), start)
    };
    let nodes: Vec<&'a AstNode<'a>> = root.descendants().collect();
    for node in nodes {
        let start = node.data.borrow().sourcepos.start;
        let value = node.data.borrow().value.clone();
        match value {
            NodeValue::TaskItem(symbol) => {
                node.data.borrow_mut().value = NodeValue::Item(NodeList::default());
                let checked = if symbol.is_some() { " checked=\"\"" } else { "" };
                let html = format!("<input type=\"checkbox\" class=\"nd-task\" data-line=\"{}\"{checked} disabled=\"\"> ", start.line);
                let host = match node.first_child() {
                    Some(c) if matches!(c.data.borrow().value, NodeValue::Paragraph) => c,
                    _ => {
                        let p = make(NodeValue::Paragraph, start);
                        node.prepend(p);
                        p
                    }
                };
                hide_sync_id(host);
                host.prepend(make(NodeValue::HtmlInline(html), start));
            }
            NodeValue::WikiLink(link) => {
                let mut target = String::new();
                push_escaped(&mut target, &link.url);
                let open = format!("<a class=\"nd-wikilink\" href=\"#\" data-wikilink=\"{target}\">");
                node.insert_before(make(NodeValue::HtmlInline(open), start));
                // `[[Note#^id]]` without a label shows the name of the note only.
                if let Some(child) = node.first_child() {
                    if let NodeValue::Text(t) = &mut child.data.borrow_mut().value {
                        if let Some(at) = t.find("#^").filter(|_| *t == link.url) {
                            t.truncate(at);
                            if t.is_empty() {
                                t.push_str("block");
                            }
                        }
                    }
                }
                for c in node.children().collect::<Vec<_>>() {
                    node.insert_before(c);
                }
                node.insert_before(make(NodeValue::HtmlInline("</a>".into()), start));
                node.detach();
            }
            NodeValue::Text(text) if text.contains("==") || text.contains("![[") => {
                let parts = split_marks(&text);
                if !matches!(parts[..], [NodeValue::Text(_)]) {
                    for p in parts {
                        node.insert_before(make(p, start));
                    }
                    node.detach();
                }
            }
            NodeValue::BlockQuote => {
                let Some(first) = node.first_child().filter(|c| matches!(c.data.borrow().value, NodeValue::Paragraph)) else {
                    continue;
                };
                let Some(head) = first.first_child() else { continue };
                let marker = match &head.data.borrow().value {
                    NodeValue::Text(t) => callout_marker(t),
                    _ => None,
                };
                let Some((name, fold, len)) = marker else { continue };
                if let NodeValue::Text(t) = &mut head.data.borrow_mut().value {
                    *t = t[len..].trim_start().to_string();
                }
                // The rest of the first line is the title.
                let title = make(NodeValue::Paragraph, start);
                for c in first.children().collect::<Vec<_>>() {
                    if matches!(c.data.borrow().value, NodeValue::SoftBreak | NodeValue::LineBreak) {
                        c.detach();
                        break;
                    }
                    title.append(c);
                }
                if first.first_child().is_none() {
                    first.detach();
                }
                let mut shown = String::new();
                collect_text(title, &mut shown);
                if shown.trim().is_empty() && title.children().count() <= 1 {
                    let mut label = name.clone();
                    label[..1].make_ascii_uppercase();
                    title.append(make(NodeValue::Text(label), start));
                }
                let kind = callout_kind(&name);
                let (tag, head_tag, open) = match fold {
                    Some('-') => ("details", "summary", ""),
                    Some(_) => ("details", "summary", " open"),
                    None => ("div", "div", ""),
                };
                let icon = callout_icon(kind);
                node.insert_before(block(
                    format!("<{tag} class=\"nd-callout nd-callout-{kind}\"{open}><{head_tag} class=\"nd-callout-title\"><svg class=\"nd-callout-icon\" viewBox=\"0 0 24 24\" aria-hidden=\"true\">{icon}</svg>\n"),
                    start,
                ));
                node.insert_before(title);
                node.insert_before(block(format!("</{head_tag}>\n"), start));
                for c in node.children().collect::<Vec<_>>() {
                    node.insert_before(c);
                }
                node.insert_before(block(format!("</{tag}>\n"), start));
                node.detach();
            }
            _ => {}
        }
    }
}

/// Take the ID that links a task to Google (` ^gt-xxxxxx`) off the end of its first line.
fn hide_sync_id<'a>(paragraph: &'a AstNode<'a>) {
    // The text nodes the first line ends in (comrak splits text at a caret).
    let mut tail: Vec<&'a AstNode<'a>> = Vec::new();
    for child in paragraph.children() {
        match &child.data.borrow().value {
            NodeValue::SoftBreak | NodeValue::LineBreak => break,
            NodeValue::Text(_) => tail.push(child),
            _ => tail.clear(),
        }
    }
    let mut text = String::new();
    for node in &tail {
        if let NodeValue::Text(t) = &node.data.borrow().value {
            text.push_str(t);
        }
    }
    let line = text.trim_end();
    let Some(at) = line.rfind("^gt-") else { return };
    let id = &line[at + 4..];
    let ours = id.len() == 6 && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    // A space before it, or nothing at all on the line but it.
    let alone = at == 0 && paragraph.first_child().is_some_and(|c| tail.first().is_some_and(|f| c.same_node(f)));
    if !ours || !(alone || line[..at].ends_with([' ', '\t'])) {
        return;
    }
    let mut keep = line[..at].trim_end().len();
    // The block's own id, stored before it, is not shown either.
    if let Some((text, _)) = page::split_block_id(&line[..keep]).filter(|(_, own)| !page::is_sync_id(own)) {
        keep = text.len();
    }
    for node in tail {
        if let NodeValue::Text(t) = &mut node.data.borrow_mut().value {
            let mut end = keep.min(t.len());
            while !t.is_char_boundary(end) {
                end -= 1;
            }
            keep -= end;
            t.truncate(end);
        }
    }
}

/// Text of a heading, as comrak collects it for header ids.
fn collect_text<'a>(node: &'a AstNode<'a>, out: &mut String) {
    match &node.data.borrow().value {
        NodeValue::Text(t) => out.push_str(t),
        NodeValue::Code(c) => out.push_str(&c.literal),
        NodeValue::Math(m) => out.push_str(&m.literal),
        NodeValue::LineBreak | NodeValue::SoftBreak => out.push(' '),
        _ => {
            for n in node.children() {
                collect_text(n, out);
            }
        }
    }
}

/// Words (whitespace separated), characters and reading time at 200 words a minute.
/// For Markdown a leading YAML front matter block is not counted.
pub fn word_stats(text: &str, markdown: bool) -> WordStats {
    let body = if markdown { strip_front_matter(text) } else { text };
    let words = body.split_whitespace().count();
    // UTF-16 units, like String.length in the UI.
    let chars = body.encode_utf16().count();
    let reading_mins = if words == 0 { 0 } else { words.div_ceil(200) };
    WordStats { words, chars, reading_mins }
}

pub(crate) fn strip_front_matter(text: &str) -> &str {
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rest = trimmed.strip_prefix("---\r\n").or_else(|| trimmed.strip_prefix("---\n"));
    let Some(rest) = rest else { return text };
    let mut pos = 0;
    for line in rest.split_inclusive('\n') {
        pos += line.len();
        let clean = line.trim_end_matches(['\r', '\n']);
        if (clean == "---" || clean == "...") && line.ends_with('\n') {
            return &rest[pos..];
        }
    }
    text
}

/// The lines (1-based) of `text` that the reading view shows as task checkboxes: not in code,
/// HTML blocks, comments or front matter. `text` must not start with a BOM.
pub(crate) fn task_lines(text: &str) -> Vec<usize> {
    let body = strip_front_matter(text);
    let skipped = text[..text.len() - body.len()].matches('\n').count();
    let padded = format!("{}{body}", "\n".repeat(skipped));
    let arena = Arena::new();
    let root = parse_document(&arena, &padded, &options());
    root.descendants()
        .filter_map(|n| {
            let data = n.data.borrow();
            matches!(data.value, NodeValue::TaskItem(_)).then_some(data.sourcepos.start.line)
        })
        .collect()
}

/// Scope syntect's generated CSS rules under a theme selector so Light/Dark switches instantly.
///
/// syntect emits multi-line rules (`sel {` / declarations / `}`), so this parses whole rules
/// rather than lines: every block must keep its declarations and closing brace, otherwise the
/// browser sees deeply nested unclosed rules (CSS nesting) and selector matching can hang.
fn scoped_syntect_css(scope: &str, theme: &Theme) -> String {
    let Ok(raw) = css_for_theme_with_class_style(theme, CLASS_STYLE) else {
        return String::new();
    };
    scope_css_rules(scope, &raw)
}

fn scope_css_rules(scope: &str, raw: &str) -> String {
    let css = strip_css_comments(raw);
    let mut out = String::with_capacity(css.len() + 2048);
    let mut rest = css.as_str();
    while let Some(open) = rest.find('{') {
        let sel = rest[..open].trim();
        let Some(close_rel) = rest[open..].find('}') else { break };
        let body = rest[open + 1..open + close_rel].trim();
        rest = &rest[open + close_rel + 1..];
        // Skip bare `.code` background override so our surface color stays clean.
        if sel.is_empty() || sel == ".code" {
            continue;
        }
        for (i, part) in sel.split(',').enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(scope);
            out.push(' ');
            out.push_str(part.trim());
        }
        out.push_str(" { ");
        out.push_str(body);
        out.push_str(" }\n");
    }
    out
}

fn strip_css_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn cover_preset_css() -> String {
    let mut out = String::new();
    for (id, bg) in page::COVER_PRESETS {
        out.push_str(".nd-page-cover-preset[data-cover=\"");
        out.push_str(id);
        out.push_str("\"] { background: ");
        out.push_str(bg);
        out.push_str("; }\n");
    }
    out
}

pub fn page_css() -> &'static str {
    static CSS: OnceLock<String> = OnceLock::new();
    CSS.get_or_init(|| {
        let light = scoped_syntect_css("pre.nd-hl", pick_theme("light"));
        let dark = scoped_syntect_css("html[data-theme=dark] pre.nd-hl", pick_theme("dark"));
        let presets = cover_preset_css();
        format!("{BASE_CSS}\n{COLOR_CSS}\n{BLOCK_CSS}\n{presets}\n{light}\n{dark}\n{SYNTAX_OVERRIDE_CSS}")
    })
    .as_str()
}

/// Highlight standalone source code with line numbers and inline syntect colors.
pub fn highlight_code(path: &str, text: &str, theme: &str) -> String {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let ss = syntax_set();
    let syntax = find_syntax(ss, &ext, text);
    let th = pick_theme(theme);

    let line_count = text.lines().count().max(1);
    let use_highlight = text.len() <= MAX_HIGHLIGHT_BYTES
        && line_count <= MAX_HIGHLIGHT_LINES
        && syntax.name != "Plain Text";

    let (bg, fg) = if theme == "dark" {
        ("var(--bg, #000000)", "var(--fg, #eceef2)")
    } else {
        ("var(--bg, #ffffff)", "var(--fg, #171717)")
    };
    let ln_width = line_count.to_string().len().max(2);
    let ln_style = format!(
        "display:inline-block;width:{ln_width}ch;text-align:right;margin-right:1.25em;opacity:.45;user-select:none;-webkit-user-select:none"
    );

    let mut out = String::with_capacity(text.len().saturating_mul(2) + 256);
    out.push_str("<pre class=\"code-hl\" data-lang=\"");
    push_escaped(&mut out, &syntax.name);
    out.push_str("\" style=\"margin:0;padding:1em 1.25em;overflow:auto;background:");
    out.push_str(bg);
    out.push_str(";color:");
    out.push_str(fg);
    out.push_str(";font:var(--editor-font,14px)/1.55 ui-monospace,'JetBrains Mono','Cascadia Code','DejaVu Sans Mono',monospace\"><code class=\"code-table\" style=\"display:block;font:inherit;background:none;padding:0\">");

    let mut h = if use_highlight {
        Some(HighlightLines::new(syntax, th))
    } else {
        None
    };

    for (idx, line) in LinesWithEndings::from(text).enumerate() {
        out.push_str("<span class=\"code-line\" style=\"display:block\"><span class=\"code-ln\" style=\"");
        out.push_str(&ln_style);
        out.push_str("\">");
        out.push_str(&(idx + 1).to_string());
        out.push_str("</span><span class=\"code-src\">");

        let rendered = h.as_mut().and_then(|hl| {
            let ranges = hl.highlight_line(line, ss).ok()?;
            styled_line_to_highlighted_html(&ranges, IncludeBackground::No).ok()
        });
        match rendered {
            Some(html) => out.push_str(&html),
            None => push_escaped(&mut out, line),
        }
        out.push_str("</span></span>");
    }

    if text.is_empty() {
        out.push_str("<span class=\"code-line\" style=\"display:block\"><span class=\"code-ln\" style=\"");
        out.push_str(&ln_style);
        out.push_str("\">1</span><span class=\"code-src\"></span></span>");
    }

    out.push_str("</code></pre>");
    out
}

const BASE_CSS: &str = r#"
:root { color-scheme: light; --fg:#171717; --bg:#ffffff; --muted:#525252; --border:#e5e5e5; --code:#f4f4f5; --nd-code-bg:#f7f6f3; --nd-code-border:rgba(15,23,42,0.08); --nd-code-fg:#24292f; --nd-inline-code-bg:rgba(135,131,120,0.15); --nd-inline-code-fg:#d44040; --link:#2563eb; --accent:#2563eb; --mark:#fef08a; --check:url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Cpath d='M3.5 8.5l3 3 6-6.5' stroke='white' stroke-width='2.2' fill='none' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E"); }
html[data-theme=dark] { color-scheme: dark; --fg:#eceef2; --bg:#000000; --muted:#9ea6b2; --border:#26282b; --code:#111214; --nd-code-bg:#20232a; --nd-code-border:rgba(255,255,255,0.08); --nd-code-fg:#e4e7ee; --nd-inline-code-bg:rgba(135,131,120,0.22); --nd-inline-code-fg:#ff7b72; --link:#5eb894; --accent:#5eb894; --mark:#6e581a; --check:url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Cpath d='M3.5 8.5l3 3 6-6.5' stroke='%23111815' stroke-width='2.2' fill='none' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E"); }
html { background: var(--bg); }
body { color: var(--fg); background: var(--bg); font: 15px/1.66 "Plus Jakarta Sans", system-ui, -apple-system, "Segoe UI", Ubuntu, Cantarell, sans-serif;
       box-sizing: border-box; max-width: 800px; margin: 0 auto; padding: 1.2rem 40px 6rem; overflow-wrap: break-word; }
h1,h2,h3,h4 { line-height: 1.25; margin: 1.6em 0 .6em; }
h1 { font-size: 1.67em; font-weight: 700; letter-spacing: -.02em; margin: .4em 0 .56em; }
h2 { font-size: 1.27em; margin: 1.4em 0 .6em; }
h3 { font-size: 1.1em; }
a { color: var(--link); text-decoration: underline; text-decoration-color: var(--muted); text-underline-offset: 2px; }
a:hover { text-decoration-color: currentColor; }
code, pre { font-family: ui-monospace, "JetBrains Mono", "Cascadia Code", "DejaVu Sans Mono", monospace; font-size: .9em; }
code { background: var(--nd-inline-code-bg); color: var(--nd-inline-code-fg); padding: .16em .38em; border-radius: 4px; font-size: .87em; }
pre { background: var(--nd-code-bg); color: var(--nd-code-fg); border: 1px solid var(--nd-code-border); padding: 1.05em 1.2em; border-radius: 10px; overflow: auto; line-height: 1.55; }
pre code { background: none; color: inherit; padding: 0; border-radius: 0; font-size: 1em; }
.nd-code-block { position: relative; margin: 1em 0; border-radius: 10px; border: 1px solid var(--nd-code-border); background: var(--nd-code-bg); overflow: hidden; }
.nd-code-block > pre { margin: 0; border: 0; border-radius: 0; background: transparent; padding: 2.35em 1.2em 1.05em; }
.nd-code-block.is-wrapped > pre, pre.is-wrapped { white-space: pre-wrap; overflow-wrap: anywhere; word-break: break-word; }
.nd-code-toolbar { position: absolute; top: 8px; right: 8px; z-index: 2; display: inline-flex; align-items: center; gap: 2px; padding: 2px 4px; border-radius: 7px; border: 1px solid var(--nd-code-border); background: color-mix(in srgb, var(--nd-code-bg) 82%, var(--fg) 6%); backdrop-filter: blur(6px); font-family: "Plus Jakarta Sans", system-ui, -apple-system, "Segoe UI", sans-serif; font-size: 11.5px; line-height: 1.2; color: var(--muted); opacity: .82; transition: opacity .15s ease; }
.nd-code-block:hover .nd-code-toolbar, .nd-code-block:focus-within .nd-code-toolbar { opacity: 1; }
.nd-code-lang { padding: 2px 7px; font-weight: 500; user-select: none; white-space: nowrap; }
.nd-code-btn { display: inline-flex; align-items: center; gap: 4px; padding: 3px 7px; border: 0; border-radius: 5px; background: transparent; color: var(--muted); font: inherit; font-weight: 500; cursor: pointer; white-space: nowrap; }
.nd-code-btn:hover { background: color-mix(in srgb, var(--fg) 9%, transparent); color: var(--fg); }
.nd-code-btn:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
.nd-code-btn.is-active { background: color-mix(in srgb, var(--accent) 18%, transparent); color: var(--accent); }
.nd-code-btn.is-copied { color: #16a34a; }
html[data-theme=dark] .nd-code-btn.is-copied { color: #4ade80; }
.nd-code-btn svg { width: 13px; height: 13px; flex: none; fill: none; stroke: currentColor; stroke-width: 1.8; stroke-linecap: round; stroke-linejoin: round; }
.nd-page-header { margin: 0 0 .85rem; }
.nd-page-header.has-cover { margin-bottom: 1rem; }
.nd-page-cover { width: 100%; height: 220px; border-radius: 10px; overflow: hidden; border: 1px solid var(--border); background: var(--code); }
.nd-page-cover-el { display: block; width: 100%; height: 100%; object-fit: cover; }
.nd-page-icon { font-size: 56px; line-height: 1.15; margin-top: .25rem; user-select: none; }
.nd-page-header.has-cover .nd-page-icon { position: relative; z-index: 1; margin: -36px 0 0 14px; display: inline-block; filter: drop-shadow(0 2px 6px rgba(0, 0, 0, .18)); }
body:has(> .nd-page-body.nd-full-width) { max-width: none; }
.nd-page-body.nd-font-serif { font-family: Georgia, "Iowan Old Style", "Palatino Linotype", Palatino, Cambria, "Times New Roman", serif; }
.nd-page-body.nd-font-mono { font-family: ui-monospace, "JetBrains Mono", "Cascadia Code", "DejaVu Sans Mono", Menlo, monospace; }
.nd-page-body.nd-small-text { font-size: 13px; line-height: 1.58; }
.nd-page-body.nd-locked input.nd-task { pointer-events: none; opacity: 0.65; }
.nd-page-lock-badge { display: inline-flex; align-items: center; gap: 5px; margin: 0 0 .6rem; padding: 3px 9px; border-radius: 999px; border: 1px solid var(--border); background: var(--code); color: var(--muted); font-family: "Plus Jakarta Sans", system-ui, -apple-system, "Segoe UI", sans-serif; font-size: 12px; font-weight: 500; user-select: none; }
@media print { .nd-code-toolbar { display: none; } .nd-code-block > pre { padding: 1em; white-space: pre-wrap; } .nd-page-cover { height: 140px; border-radius: 6px; } .nd-page-lock-badge { display: none; } }
blockquote { margin: 0; padding: 0 1em; color: var(--muted); border-left: .25em solid var(--border); }
table { border-collapse: collapse; display: block; overflow: auto; }
th, td { border-bottom: 1px solid var(--border); padding: 7px 10px; }
th { font-weight: 600; color: var(--muted); background: var(--code); }
th:not([align]) { text-align: left; }
img { max-width: 100%; }
hr { border: 0; border-top: 1px solid var(--border); margin: 2em 0; }
ul.contains-task-list, li:has(> input[type=checkbox]) { list-style: none; }
ul:has(> li > input[type=checkbox]) { padding-left: 1.2em; }
li input[type=checkbox] { appearance: none; width: 1em; height: 1em; margin: 0 .45em 0 -1.3em; vertical-align: -.15em;
  border: 1.5px solid var(--muted); border-radius: 4px; background: var(--bg); }
li input[type=checkbox]:checked { background: var(--accent) var(--check) center/100% no-repeat; border-color: var(--accent); }
li input.nd-task:not(:disabled) { cursor: pointer; }
li input.nd-task:not(:disabled):hover { border-color: var(--fg); }
li input.nd-task:focus-visible, a:focus-visible, summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
mark { background: var(--mark); color: inherit; border-radius: 3px; padding: .05em .15em; }
.nd-callout { --c: var(--accent); margin: 1em 0; padding: .7em 1em; border-left: 3px solid var(--c); border-radius: 0 6px 6px 0; background: var(--code); }
.nd-callout-tip { --c: #16a34a; }
.nd-callout-important { --c: #9333ea; }
.nd-callout-warning { --c: #d97706; }
.nd-callout-caution { --c: #dc2626; }
html[data-theme=dark] .nd-callout-tip { --c: #4ade80; }
html[data-theme=dark] .nd-callout-important { --c: #c084fc; }
html[data-theme=dark] .nd-callout-warning { --c: #fbbf24; }
html[data-theme=dark] .nd-callout-caution { --c: #f87171; }
.nd-callout-title { display: flex; align-items: center; gap: .5em; font-weight: 600; color: var(--c); }
.nd-callout-title p { margin: 0; }
summary.nd-callout-title { cursor: pointer; list-style: none; }
summary.nd-callout-title::after { content: "\203A"; margin-left: auto; font-size: 1.2em; line-height: 1; transition: transform .12s ease; }
details[open] > summary.nd-callout-title::after { transform: rotate(90deg); }
.nd-callout-icon { width: 1.1em; height: 1.1em; flex: none; fill: none; stroke: currentColor; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; }
.nd-callout > :not(.nd-callout-title) { margin: .45em 0 0; }
.nd-wikilink { color: var(--accent); text-decoration-color: color-mix(in srgb, var(--accent) 40%, transparent); }
.nd-wikilink.missing { color: var(--muted); text-decoration-style: dashed; }
.nd-embed { display: inline-block; max-width: 100%; }
.nd-embed-card { display: block; margin: .6em 0; border: 1px solid var(--border); border-radius: 8px; overflow: auto; max-height: 24rem; color: inherit; text-decoration: none; }
.nd-embed-card > header { position: sticky; top: 0; left: 0; padding: .4em .8em; font-size: .85em; color: var(--muted); background: var(--code); border-bottom: 1px solid var(--border); cursor: pointer; }
.nd-embed-card > header:hover { color: var(--fg); }
.nd-embed-card table { margin: 0; font-size: .9em; }
.nd-embed-card .nd-embed-sheet-name { display: none; }
.nd-embed-card > div, .nd-embed-card > pre { margin: 0; padding: .6em .8em; border-radius: 0; }
html[data-nd-md]:not([data-nd-math-done]) [data-math-style] { visibility: hidden; }
.nd-embed-img { cursor: pointer; }
html[data-nd-wide] body { max-width: none; }
.katex-display, .nd-math-block { overflow-x: auto; overflow-y: hidden; }
.nd-math-block { margin: 1em 0; text-align: center; }
.nd-mermaid { position: relative; margin: 1em 0; text-align: center; overflow-x: auto; }
.nd-mermaid-src { text-align: left; }
.nd-mermaid svg { max-width: 100%; height: auto; }
.nd-mermaid-error { text-align: left; color: var(--muted); font-size: .9em; margin: 0 0 .4em; }
.nd-mermaid-menu { position: absolute; top: 0; right: 0; font: inherit; font-size: .8em; color: var(--muted); background: var(--bg); border: 1px solid var(--border); border-radius: 6px; padding: .15em .6em; cursor: pointer; opacity: 0; }
.nd-mermaid:hover .nd-mermaid-menu, .nd-mermaid-menu:focus-visible { opacity: 1; }
img.nd-diagram { display: block; margin: 0 auto; max-width: 100%; height: auto; }
"#;

/// Underline, coloured blocks, table of contents, breadcrumb, toggle headings and players.
const BLOCK_CSS: &str = r#"
u { text-underline-offset: 2px; }
div[class*="nd-bg-"] { padding: .5em .8em; margin: 1em 0; border-radius: 6px; }
div[class*="nd-c-"] > :first-child, div[class*="nd-bg-"] > :first-child { margin-top: 0; }
div[class*="nd-c-"] > :last-child, div[class*="nd-bg-"] > :last-child { margin-bottom: 0; }
[class*="nd-c-"] blockquote, [class*="nd-c-"] th, [class*="nd-c-"] li { color: inherit; }
nav.nd-toc ul { list-style: none; margin: 1em 0; padding: 0; }
nav.nd-toc li { margin: .2em 0; }
nav.nd-toc li.lvl-2 { padding-left: 24px; }
nav.nd-toc li.lvl-3 { padding-left: 48px; }
nav.nd-toc li.lvl-4 { padding-left: 72px; }
nav.nd-toc a { color: var(--muted); }
nav.nd-breadcrumb { display: flex; flex-wrap: wrap; gap: .45em; margin: .6em 0; font-size: .9em; color: var(--muted); }
.nd-crumb-sep { opacity: .6; }
summary > h1, summary > h2, summary > h3 { display: inline; margin: 0; }
summary { cursor: pointer; }
.nd-embed-card.nd-media, .nd-embed-card.nd-file { max-height: none; overflow: visible; }
.nd-media video { display: block; max-width: 100%; max-height: 70vh; margin: 0 auto; }
.nd-media audio { display: block; width: 420px; max-width: 100%; }
.nd-file-info { display: block; padding: .5em .8em; font-size: .9em; color: var(--muted); cursor: pointer; }
.nd-flash { background: color-mix(in srgb, var(--accent) 22%, transparent); border-radius: 4px; transition: background .3s ease; }
.nd-button-block { margin: 1em 0; }
.nd-button { display: inline-block; padding: .3em .9em; border: 1px solid var(--border); border-radius: 7px; color: var(--muted); background: var(--code); font-weight: 600; cursor: default; }
.nd-bookmark { margin: 1em 0; }
a.nd-bookmark-card { display: block; padding: .7em 1em; border: 1px solid var(--border); border-radius: 8px; color: inherit; text-decoration: none; }
a.nd-bookmark-card:hover { background: var(--code); }
.nd-bookmark-card > span { display: block; overflow: hidden; text-overflow: ellipsis; }
.nd-bookmark-title { font-weight: 600; }
.nd-bookmark-desc { font-size: .9em; color: var(--muted); margin-top: .2em; }
.nd-bookmark-host { font-size: .82em; color: var(--muted); margin-top: .35em; }
/* A copy of a block of another note (`![[Note#^id]]`). */
.nd-synced { display: block; position: relative; border: 1px solid transparent; border-radius: 6px; padding: 0 .5em; margin: .6em -.5em; }
.nd-synced:hover, .nd-synced:focus-within { border-color: var(--border); }
.nd-synced-body .nd-synced { margin: 0; padding: 0; border: 0; }
.nd-embed-missing { color: var(--muted); font-style: italic; }
.nd-synced-body > :first-child { margin-top: .2em; }
.nd-synced-body > :last-child { margin-bottom: .2em; }
.nd-synced-bar { position: absolute; top: -.8em; right: .5em; font-size: .78em; background: var(--bg); border: 1px solid var(--border); border-radius: 5px; padding: 0 .5em; opacity: 0; }
.nd-synced:hover .nd-synced-bar, .nd-synced:focus-within .nd-synced-bar { opacity: 1; }
.nd-comment { background: rgba(230, 160, 20, .14); border-bottom: 2px solid rgba(214, 140, 0, .75); cursor: pointer; }
.nd-comment.is-active { background: rgba(230, 160, 20, .36); border-bottom-color: rgb(214, 140, 0); }
.nd-comment-block { box-shadow: 3px 0 0 rgba(214, 140, 0, .6); cursor: pointer; }
.nd-comment-block.is-active { box-shadow: 3px 0 0 rgb(214, 140, 0); background: rgba(230, 160, 20, .12); }
@media print { .nd-comment, .nd-comment-block, .nd-comment-block.is-active { background: none; border: 0; box-shadow: none; } }
@media print {
  .nd-button-block, .nd-synced-bar { display: none; }
  .nd-synced:hover { border-color: transparent; }
}
/* Columns stand side by side, and one below another where the page is narrow. */
div.nd-columns { display: flex; align-items: flex-start; gap: 2em; margin: 1em 0; }
div.nd-column { flex: 1 1 0; min-width: 0; }
div.nd-column.nd-w-10 { flex: 0 1 10%; }
div.nd-column.nd-w-15 { flex: 0 1 15%; }
div.nd-column.nd-w-20 { flex: 0 1 20%; }
div.nd-column.nd-w-25 { flex: 0 1 25%; }
div.nd-column.nd-w-30 { flex: 0 1 30%; }
div.nd-column.nd-w-35 { flex: 0 1 35%; }
div.nd-column.nd-w-40 { flex: 0 1 40%; }
div.nd-column.nd-w-45 { flex: 0 1 45%; }
div.nd-column.nd-w-50 { flex: 0 1 50%; }
div.nd-column.nd-w-55 { flex: 0 1 55%; }
div.nd-column.nd-w-60 { flex: 0 1 60%; }
div.nd-column.nd-w-65 { flex: 0 1 65%; }
div.nd-column.nd-w-70 { flex: 0 1 70%; }
div.nd-column.nd-w-75 { flex: 0 1 75%; }
div.nd-column.nd-w-80 { flex: 0 1 80%; }
div.nd-column.nd-w-85 { flex: 0 1 85%; }
div.nd-column.nd-w-90 { flex: 0 1 90%; }
div.nd-column.nd-w-95 { flex: 0 1 95%; }
div.nd-column > :first-child { margin-top: 0; }
div.nd-column > :last-child { margin-bottom: 0; }
@media screen and (max-width: 679px) {
  div.nd-columns { flex-direction: column; align-items: stretch; gap: .8em; }
  div.nd-column.nd-column { flex: 0 0 auto; }
}
/* Tabs are toggles without the script of the preview; with it, one is shown under a strip. */
div.nd-tabs { margin: 1em 0; }
div.nd-tabs > details { margin: .4em 0; }
div.nd-tabs > details > summary { font-weight: 600; }
.nd-tablist { display: flex; flex-wrap: wrap; gap: 2px; border-bottom: 1px solid var(--border); margin-bottom: .6em; }
.nd-tablist button { font: inherit; color: var(--muted); background: none; border: 0; border-bottom: 2px solid transparent; padding: .25em .8em; cursor: pointer; }
.nd-tablist button[aria-selected=true] { color: var(--fg); border-bottom-color: var(--accent); font-weight: 600; }
.nd-tablist button:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
@media screen {
  .nd-tabs-on > details > summary { display: none; }
  .nd-tabs-on > details:not(.nd-tab-on) { display: none; }
}
@media print {
  .nd-tabs-on > .nd-tablist { display: none; }
}
"#;

/* Notion-aligned syntax colors matching editor/src/index.js darkHighlight/lightHighlight. */
const SYNTAX_OVERRIDE_CSS: &str = r#"
pre.nd-hl { color: #24292f; }
pre.nd-hl .keyword, pre.nd-hl .storage.type, pre.nd-hl .storage.modifier { color: #7c3aed; }
pre.nd-hl .string, pre.nd-hl .markup.inserted { color: #0f7b45; }
pre.nd-hl .comment, pre.nd-hl .punctuation.definition.comment { color: #6e7781; font-style: italic; }
pre.nd-hl .constant, pre.nd-hl .constant.numeric, pre.nd-hl .constant.language, pre.nd-hl .constant.other { color: #c2410c; }
pre.nd-hl .entity.name.function, pre.nd-hl .support.function, pre.nd-hl .variable.function, pre.nd-hl .entity.name.label { color: #1d4ed8; }
pre.nd-hl .entity.name.type, pre.nd-hl .entity.name.class, pre.nd-hl .entity.name.struct, pre.nd-hl .entity.name.enum, pre.nd-hl .entity.name.trait, pre.nd-hl .entity.name.interface, pre.nd-hl .entity.name.namespace, pre.nd-hl .support.type, pre.nd-hl .support.class, pre.nd-hl .entity.other.inherited-class, pre.nd-hl .meta.annotation { color: #b45309; }
pre.nd-hl .entity.name.tag, pre.nd-hl .markup.deleted, pre.nd-hl .support.macro, pre.nd-hl .variable.other.member { color: #cf222e; }
pre.nd-hl .keyword.operator, pre.nd-hl .constant.character.escape, pre.nd-hl .string.regexp, pre.nd-hl .entity.other.attribute-name, pre.nd-hl .markup.underline.link { color: #0e7490; }
pre.nd-hl .invalid { color: #cf222e; }
html[data-theme=dark] pre.nd-hl { color: #e4e7ee; }
html[data-theme=dark] pre.nd-hl .keyword, html[data-theme=dark] pre.nd-hl .storage.type, html[data-theme=dark] pre.nd-hl .storage.modifier { color: #b794f6; }
html[data-theme=dark] pre.nd-hl .string, html[data-theme=dark] pre.nd-hl .markup.inserted { color: #7ee29a; }
html[data-theme=dark] pre.nd-hl .comment, html[data-theme=dark] pre.nd-hl .punctuation.definition.comment { color: #858e9e; font-style: italic; }
html[data-theme=dark] pre.nd-hl .constant, html[data-theme=dark] pre.nd-hl .constant.numeric, html[data-theme=dark] pre.nd-hl .constant.language, html[data-theme=dark] pre.nd-hl .constant.other { color: #ff9e68; }
html[data-theme=dark] pre.nd-hl .entity.name.function, html[data-theme=dark] pre.nd-hl .support.function, html[data-theme=dark] pre.nd-hl .variable.function, html[data-theme=dark] pre.nd-hl .entity.name.label { color: #79b8ff; }
html[data-theme=dark] pre.nd-hl .entity.name.type, html[data-theme=dark] pre.nd-hl .entity.name.class, html[data-theme=dark] pre.nd-hl .entity.name.struct, html[data-theme=dark] pre.nd-hl .entity.name.enum, html[data-theme=dark] pre.nd-hl .entity.name.trait, html[data-theme=dark] pre.nd-hl .entity.name.interface, html[data-theme=dark] pre.nd-hl .entity.name.namespace, html[data-theme=dark] pre.nd-hl .support.type, html[data-theme=dark] pre.nd-hl .support.class, html[data-theme=dark] pre.nd-hl .entity.other.inherited-class, html[data-theme=dark] pre.nd-hl .meta.annotation { color: #f6c177; }
html[data-theme=dark] pre.nd-hl .entity.name.tag, html[data-theme=dark] pre.nd-hl .markup.deleted, html[data-theme=dark] pre.nd-hl .support.macro, html[data-theme=dark] pre.nd-hl .variable.other.member { color: #f28b82; }
html[data-theme=dark] pre.nd-hl .keyword.operator, html[data-theme=dark] pre.nd-hl .constant.character.escape, html[data-theme=dark] pre.nd-hl .string.regexp, html[data-theme=dark] pre.nd-hl .entity.other.attribute-name, html[data-theme=dark] pre.nd-hl .markup.underline.link { color: #7dd3e8; }
html[data-theme=dark] pre.nd-hl .invalid { color: #ff6b6b; }
"#;

pub fn page(body_html: &str, theme: &str, base: Option<&str>) -> String {
    let base_tag = base.map(|b| format!("<base href=\"{b}\">")).unwrap_or_default();
    let theme = if theme == "dark" { "dark" } else { "light" };
    let css = page_css();
    // The bridge (without a token) only typesets math, draws diagrams, makes tabs work and wires
    // fenced code block toolbars; it loads KaTeX and Mermaid from /__nd/vendor/.
    let math = if body_html.contains("data-math-style")
        || body_html.contains("class=\"nd-mermaid\"")
        || body_html.contains("class=\"nd-tabs\"")
        || body_html.contains("nd-hl")
    {
        "<script src=\"/__nd/frame-bridge.js\"></script>"
    } else {
        ""
    };
    format!(
        "<!DOCTYPE html><html data-theme=\"{theme}\"><head><meta charset=\"utf-8\">{base_tag}<style>{css}</style></head><body>{body_html}{math}</body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(class: &str, text: &str) -> String {
        format!("<div class=\"{class}\">\n\n{text}\n\n</div>")
    }

    /// The saved form of columns and tabs (`editor/src/containers.js`): the blank lines inside the
    /// tags make the reading view draw each pane's text as Markdown.
    #[test]
    fn columns_and_tabs_are_read_as_markdown_in_each_pane() {
        let md = format!(
            "<div class=\"nd-columns\">\n\n{}\n\n{}\n\n{}\n\n</div>\n\n<div class=\"nd-tabs\">\n\n<details>\n<summary>A &lt;b&gt;</summary>\n\n## In a tab\n\n- [ ] task\n\n</details>\n\n</div>\n\nAfter **all**.\n",
            column("nd-column nd-w-40", "## Head\n\n- one\n- two"),
            column("nd-column", "```js\n</div>\n```\n\n| a |\n| - |\n| 1 |"),
            column("nd-column", ""),
        );
        let r = render_full(&md);
        for part in ["<div class=\"nd-columns\">", "<div class=\"nd-column nd-w-40\">", "<h2", "<ul", "<pre", "<table", "<strong", "<div class=\"nd-tabs\">", "<summary>A &lt;b&gt;</summary>", "class=\"nd-task\""] {
            assert!(r.html.contains(part), "{part} in {}", r.html);
        }
        // The `</div>` in the code is text, so the tags still pair up.
        assert_eq!(r.html.matches("<div class=\"nd-column").count(), 4, "{}", r.html);
        assert_eq!(r.html.matches("</div>").count(), 5, "{}", r.html);
        // Headings in columns and tabs are in the outline.
        assert_eq!(r.outline.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(), ["Head", "In a tab"]);
        // The page has the script that makes tabs work, and nothing inline.
        let page = page(&r.html, "light", None);
        assert!(page.contains("/__nd/frame-bridge.js") && !page.contains("onclick"), "{page}");
        // The tags are harmless: they are tags in the app's own page too, and ask nothing.
        assert!(render_inert(&md).contains("<div class=\"nd-column nd-w-40\">"));
        assert!(!adds_active_content("", &md));
    }

    #[test]
    fn nothing_hides_in_the_tags_of_columns_and_tabs() {
        for md in [
            "<div class=\"nd-columns\" onclick=\"x()\">\n\na\n\n</div>\n",
            "<div class=\"nd-column nd-w-40 other\">\n\na\n\n</div>\n",
            "<div class=\"nd-column nd-w-7\">\n\na\n\n</div>\n",
            "<div class=\"nd-column nd-w-100\">\n\na\n\n</div>\n",
            "<div class=\"nd-column\" style=\"background:url(http://a.b)\">\n\na\n\n</div>\n",
            "<div class=\"nd-tabs\">\n<img src=x onerror=y>\n</div>\n",
            "<details>\n<summary><img src=http://a.b></summary>\n\nx\n\n</details>\n",
            "<div class=\"nd-tabs\">\n\n<details>\n<summary>n</summary><script>x()</script>\n\n</details>\n\n</div>\n",
        ] {
            assert!(adds_active_content("", md), "{md}");
            let inert = render_inert(md);
            for tag in ["<img", "<script", "onclick=\"x", "style=\"background", "<div class=\"nd-column nd-w-7", "<div class=\"nd-column nd-w-100", "nd-w-40 other\">"] {
                assert!(!inert.contains(tag), "{tag} from {md}: {inert}");
            }
        }
    }

    /// The marks that stand for tags while a page is drawn can't be written by the text itself.
    #[test]
    fn text_cannot_put_a_tag_into_an_attribute() {
        let md = "</div>\" onmouseover=\"alert(1)\" x=\"\n\n[a](http://b \"&#xE000;0&#xE001;\") ![a](http://b/&#xE000;0&#xE001;) &#xE000;0&#xE001; `\u{e000}0\u{e001}`\n";
        let html = render_inert(md);
        assert_eq!(html.matches("onmouseover").count(), 1, "{html}");
        assert_eq!(html.matches("</div>").count(), 1, "{html}");
    }

    #[test]
    fn markdown_for_the_app_page_has_no_live_html() {
        let html = render_inert(
            "# T\n\n<iframe src=\"notefile://localhost/1/x.html\"></iframe>\n\na <img src=x onerror=y> **b** [l](javascript:alert(1)) \
             [w](https://e.org)\n\n```html-live\n<iframe></iframe>\n```\n\n| a |\n|---|\n| <form action=x> |\n",
        );
        for tag in ["<iframe", "<img", "<form", "javascript:", "data-nd-html-live"] {
            assert!(!html.contains(tag), "{tag} in {html}");
        }
        assert!(html.contains("&lt;iframe") && html.contains("<strong>b</strong>") && html.contains("href=\"https://e.org\""), "{html}");
        assert!(render("<b>x</b>").contains("<b>x</b>"), "sandboxed previews keep HTML");
    }

    #[test]
    fn math_becomes_marked_spans_but_prices_stay_text() {
        let html = render("Inline $x^2$ and\n\n$$\\int_0^1 f$$\n\n```math\na+b\n```\n");
        assert!(html.contains(r#"data-math-style="inline">x^2<"#), "{html}");
        assert!(html.contains(r#"data-math-style="display">\int_0^1 f<"#), "{html}");
        assert!(html.matches("data-math-style=\"display\"").count() >= 2, "{html}");
        assert!(page(&html, "light", None).contains("/__nd/frame-bridge.js"));
        assert!(!page("<p>x</p>", "light", None).contains("<script"));
        for text in [
            "It costs $5 and $10 today.",
            "Between $5-$10 per item.",
            "From US$20 to US$30.",
            "| a | b |\n|---|---|\n| $5 | $10 |\n",
            "Save $3 now, $4 later",
        ] {
            let html = render(text);
            assert!(!html.contains("data-math-style"), "{text:?} -> {html}");
        }
    }

    #[test]
    fn callouts_render_with_title_and_body() {
        let html = render("> [!tip] Useful **bold** title\n> Body [[Note]].\n>\n> - item\n");
        assert!(html.contains(r#"class="nd-callout nd-callout-tip""#), "{html}");
        assert!(html.contains("Useful <strong>bold</strong> title</p>"), "{html}");
        assert!(html.contains(r#"data-wikilink="Note""#), "{html}");
        assert!(html.contains("item"), "{html}");
        assert!(!html.contains("[!tip]") && !html.contains("<blockquote"), "{html}");
        assert_eq!(html.matches("<div").count(), html.matches("</div>").count(), "{html}");

        let html = render("> [!WARNING]\n> Careful.\n");
        assert!(html.contains("nd-callout-warning") && html.contains(">Warning</p>") && html.contains("Careful."), "{html}");
        // Folded, nested and unknown types.
        let html = render("> [!bug]- Later\n> hidden\n> > [!note]\n> > inner\n");
        assert!(html.contains("<details class=\"nd-callout nd-callout-caution\"><summary"), "{html}");
        assert!(html.contains("nd-callout-note") && html.contains("</details>"), "{html}");
        assert!(render("> [!custom]\n> x\n").contains(">Custom</p>"));
        // Ordinary quotes stay quotes.
        for md in ["> quote\n", "> [link](x) y\n", "> [!] y\n", "text [!note] y\n"] {
            assert!(!render(md).contains("nd-callout"), "{md}");
        }
    }

    #[test]
    fn wikilinks_and_embeds_are_marked_and_escaped() {
        let html = render("See [[Grant proposal]], [[a/b#Part 2|label]] and ![[pic.png]]. `[[code]]`\n");
        assert!(html.contains(r##"<a class="nd-wikilink" href="#" data-wikilink="Grant proposal">Grant proposal</a>"##), "{html}");
        assert!(html.contains(r#"data-wikilink="a/b#Part 2">label</a>"#), "{html}");
        assert!(html.contains(r##"and <a class="nd-embed" href="#" data-embed="pic.png">pic.png</a>."##), "{html}");
        assert!(html.contains("[[code]]</code>"), "{html}");
        let html = render("[[x\" onclick=\"y<b>]]\n");
        assert!(!html.contains("onclick=\"y"), "{html}");
        let html = render("| a |\n|---|\n| [[Note\\|N]] |\n");
        assert!(html.contains(r#"data-wikilink="Note">N</a>"#), "{html}");
        // Heading text and ids keep the label.
        let r = render_full("# See [[Note|the note]]\n");
        assert_eq!((r.outline[0].text.as_str(), r.outline[0].slug.as_str()), ("See the note", "see-the-note"));
        assert!(r.html.contains("id=\"see-the-note\""), "{}", r.html);
    }

    #[test]
    fn tasks_know_their_line_in_the_file() {
        let md = "---\ntitle: x\n---\n# T\n\n- [ ] one\n  - [x] two\n- plain\n\n1. [X] three\n";
        let html = render(md);
        let lines: Vec<&str> = md.lines().collect();
        let mut found = Vec::new();
        for part in html.split("data-line=\"").skip(1) {
            let n: usize = part.split('"').next().unwrap().parse().unwrap();
            assert!(lines[n - 1].contains(['[']), "line {n}: {:?}", lines[n - 1]);
            found.push((n, part.split('>').next().unwrap().contains("checked")));
        }
        assert_eq!(found, [(6, false), (7, true), (10, true)], "{html}");
    }

    #[test]
    fn highlights_need_a_pair_of_marks() {
        assert!(render("a ==b c== d\n").contains("a <mark>b c</mark> d"));
        for md in ["a == b == c\n", "x ==y\n", "`==a==`\n", "a ==== b\n"] {
            assert!(!render(md).contains("<mark>"), "{md}");
        }
    }

    #[test]
    fn outline_slugs_match_html_ids() {
        let md = "---\ntitle: x\n---\n# Intro *one*\n\ntext\n\n## Intro one\n\n```\n# not a heading\n```\n\n##### Deep\n\n### `code` & [link](http://x)\n";
        let r = render_full(md);
        let slugs: Vec<&str> = r.outline.iter().map(|h| h.slug.as_str()).collect();
        assert_eq!(slugs, ["intro-one", "intro-one-1", "code--link"], "{:?}", r.outline);
        for h in &r.outline {
            assert!(r.html.contains(&format!("id=\"{}\"", h.slug)), "{} not in {}", h.slug, r.html);
        }
        assert_eq!(r.outline[0].text, "Intro one");
        assert_eq!(r.outline[0].level, 1);
        let lines: Vec<&str> = md.lines().collect();
        for h in &r.outline {
            assert!(lines[h.line].starts_with('#'), "line {} is {:?}", h.line, lines[h.line]);
        }
        assert_eq!(r.outline.iter().map(|h| h.index).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(r.html, render(md));
    }

    #[test]
    fn word_stats_skip_front_matter() {
        let s = word_stats("---\ntitle: a b c\n---\none two  three\n", true);
        assert_eq!((s.words, s.reading_mins), (3, 1));
        assert_eq!(s.chars, "one two  three\n".len());
        assert_eq!(word_stats("---\nx\n", true).words, 2);
        assert_eq!(word_stats("", false), WordStats::default());
        assert_eq!(word_stats(&"w ".repeat(401), false).reading_mins, 3);
        assert_eq!(word_stats("héllo 🙂", false).chars, 8);
    }

    #[test]
    fn markdown_fenced_code_uses_syntect_classes() {
        let md = "```rust\nfn main() { let x = 42; }\n```\n";
        let html = render(md);
        assert!(html.contains("nd-hl"), "expected nd-hl class on pre: {html}");
        assert!(html.contains("<span class=\""), "expected syntect spans: {html}");
        assert!(html.contains("main"));
    }

    #[test]
    fn mermaid_blocks_are_marked_and_escaped() {
        let md = "---\nt: 1\n---\n\n```Mermaid\nflowchart LR\n  A[\"<img src=x onerror=1>\"] --> B\n```\n";
        let html = render(md);
        assert!(html.contains("<div class=\"nd-mermaid\" data-sourcepos=\"5:1-8:3\">"), "{html}");
        assert!(html.contains("&lt;img src=x onerror=1&gt;"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(page(&html, "light", None).contains("/__nd/frame-bridge.js"));
        // The app's own page has no sandbox: plain code there.
        assert!(!render_inert(md).contains("nd-mermaid"));
        // Another language that only starts with the word stays code.
        assert!(!render("```mermaidx\nx\n```\n").contains("nd-mermaid"));
        assert!(render("~~~mermaid\r\ngraph TD; é-->ü\r\n~~~\r\n").contains("é--&gt;ü"));
    }

    #[test]
    fn page_css_includes_light_and_dark_highlight_rules() {
        let css = page_css();
        assert!(css.contains("pre.nd-hl"));
        assert!(css.contains("html[data-theme=dark] pre.nd-hl"));
    }

    #[test]
    fn html_live_code_block_renders_escaped_placeholder() {
        let md = "```html-live\n<div id=\"app\">hi</div><script>alert(\"x\")</script>\n```\n";
        let html = render(md);
        assert!(html.contains("class=\"nd-html-live\""), "missing placeholder: {html}");
        assert!(html.contains("data-nd-html-live=\""), "missing data attr: {html}");
        assert!(!html.contains("<script>"), "raw script tag must not be emitted: {html}");
        assert!(html.contains("&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;"));
    }

    #[test]
    fn page_css_rules_are_balanced_and_keep_declarations() {
        let css = page_css();
        assert_eq!(css.matches('{').count(), css.matches('}').count(), "unbalanced braces");
        assert!(css.contains("pre.nd-hl .comment {"));
        assert!(css.contains("color:"));
        let scoped = scope_css_rules("pre.x", "/* c */\n.a,\n.b {\n color: red;\n}\n.code { background: #fff; }\n");
        assert_eq!(scoped, "pre.x .a, pre.x .b { color: red; }\n");
    }

    #[test]
    fn highlight_code_emits_line_numbers_and_inline_styles() {
        let html = highlight_code("src/main.rs", "fn hello() {\n    println!(\"hi\");\n}\n", "dark");
        assert!(html.contains("data-lang=\"Rust\""));
        assert!(html.contains("code-ln"));
        assert!(html.contains("style=\"color:"));
        assert!(html.contains("hello"));
    }

    #[test]
    fn highlight_code_escapes_html_for_plain_text() {
        let html = highlight_code("notes.txt", "<script>alert(1)</script>\n", "light");
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn a_blocks_own_id_before_the_sync_id_is_hidden_too() {
        for note in ["- [ ] pay rent ^k3f9a2 ^gt-ab12cd", "- [ ] pay rent ^k3f9a2 ^gt-ab12cd\n  more", "pay rent ^k3f9a2 ^gt-ab12cd"] {
            let html = render(note);
            assert!(html.contains("pay rent") && !html.contains("k3f9a2"), "{note}: {html}");
        }
    }

    #[test]
    fn the_google_id_of_a_task_is_not_shown() {
        for md in [
            "- [ ] pay rent ^gt-ab12cd",
            "- [x] pay rent ^gt-ab12cd  \nnext",
            "- [ ] pay rent ^gt-ab12cd\n  more text",
            "- [ ] x^2 and y^3 pay rent ^gt-ab12cd",
            "- [ ] **pay** rent ^gt-ab12cd",
            "- [ ] ==pay== rent ^gt-ab12cd",
            "> - [ ] pay rent 📅 2026-01-02 ^gt-ab12cd",
            "- [ ] ^gt-ab12cd",
            // Block ids in general are not shown either.
            "pay rent ^gt-ab12cd",
            "- pay rent ^gt-ab12cd",
            "- [ ] pay rent ^gt-AB12CD",
            "- [ ] pay rent ^mine-12",
            "- [ ] first rent\n  second ^gt-ab12cd",
        ] {
            let html = render(md);
            assert!(!html.to_lowercase().contains("ab12cd") && !html.contains("mine-12"), "{md:?}: {html}");
            assert!(md.contains("rent") == html.contains("rent"), "{md:?}: {html}");
        }
        for md in [
            "- [ ] `pay rent ^gt-ab12cd`",
            "```\n- [ ] pay rent ^gt-ab12cd\n```",
            "- [ ] pay ^gt-ab12cd rent",
            "- [ ] pay rent^gt-ab12cd",
        ] {
            let html = render(md);
            assert!(html.to_lowercase().contains("12"), "{md:?}: {html}");
        }
        assert!(!render_inert("- [ ] a ^gt-ab12cd").contains("ab12cd"));
    }

    #[test]
    fn block_ids_buttons_and_bookmarks_are_drawn() {
        let html = render("# T ^h1\n\ntext **b** ^p1\n\n| a |\n|---|\n\n^t1\n\n[[Note#^abc]] and ![[Note#^abc]] x^2\n");
        for gone in ["^h1", "^p1", "^t1"] {
            assert!(!html.contains(gone), "{gone}: {html}");
        }
        assert!(html.contains("data-wikilink=\"Note#^abc\">Note</a>") && html.contains("data-embed=\"Note#^abc\"") && html.contains("id=\"t\""), "{html}");

        let button = "```nd-button\nlabel: Add <b>\nicon: \u{2705}\n---\n<script>x</script>\n```";
        let html = render(button);
        assert!(html.contains("<span class=\"nd-button\" aria-disabled=\"true\">\u{2705} Add &lt;b&gt;</span>") && !html.contains("script"), "{html}");
        assert!(render("```nd-button\nlabel: a\n```").contains("<pre"), "a broken button is source");
        assert!(!adds_active_content("", button));

        let mark = "<div class=\"nd-bookmark\">\n\n[A \\!\\[\\[secret\\]\\] \\<b\\>](https://example.com/a%28b%29)\n\nDesc \\=\\=no\\=\\= \\#tag\n\n</div>\n";
        let html = render(mark);
        assert!(html.contains("<a class=\"nd-bookmark-card\" href=\"https://example.com/a%28b%29\">"), "{html}");
        assert!(html.contains("A ![[secret]] &lt;b&gt;") && html.contains("Desc ==no== #tag") && html.contains(">example.com</span>"), "{html}");
        assert!(!html.contains("data-embed") && !html.contains("<mark"), "{html}");
        assert!(!adds_active_content("", mark));
        assert!(crate::indexer::extract_markdown_links_and_tags("n.md", mark).1.is_empty());
        // Only a web address makes a card, and the app's page without a sandbox keeps the source.
        assert!(!render(&mark.replace("https://example.com/a%28b%29", "javascript:x")).contains("nd-bookmark-card"));
        assert!(render_inert(mark).contains("<div class=\"nd-bookmark\">"));
        assert!(render_copy(mark).contains("nd-bookmark-card"));
    }

    #[test]
    fn a_copy_for_the_app_page_runs_nothing() {
        let md = "<img src=x onerror=alert(1)>\n\nan <script>a</script> <u>u</u> [l](JavaScript:alert(1)) ![i](data:text/html,x) ==m== - [ ]\n\n- [x] done\n\n> [!NOTE]\n> c\n\n<iframe src=x></iframe>\n\n```html-live\n<script>\n```\n\n$x$ [[W]]\n";
        let html = render_copy(md);
        for no in ["<script", "<img src=x", "<iframe", "javascript:", "JavaScript:", "data:text", "onerror=\"", "data-nd-html-live"] {
            assert!(!html.contains(no), "{no}: {html}");
        }
        for yes in ["<u>u</u>", "<mark>m</mark>", "nd-callout", "type=\"checkbox\"", "data-math-style", "data-wikilink=\"W\""] {
            assert!(html.contains(yes), "{yes}: {html}");
        }
    }

    #[test]
    fn underline_colours_and_coloured_blocks_are_drawn() {
        let md = "<u>a</u> <span class=\"nd-c-red nd-bg-blue\">**b**</span>\n\n<div class=\"nd-bg-red\">\n\n## Head\n\n- item\n\n</div>\n";
        let html = render(md);
        for part in ["<u>a</u>", "<span class=\"nd-c-red nd-bg-blue\"><strong", "<div class=\"nd-bg-red\">", "<h2", "<li", "</div>"] {
            assert!(html.contains(part), "{part}: {html}");
        }
    }

    #[test]
    fn a_table_of_contents_lists_the_headings_and_toggle_headings() {
        let md = "---\neditor: page\n---\n\n# Title\n\n<nav class=\"nd-toc\"></nav>\n\n## One\n\n<details><summary><h3>Two **bold** <u>u</u></h3></summary>\n\nin\n\n</details>\n\n## Three <x>\n";
        let r = render_full(md);
        let texts: Vec<_> = r.outline.iter().map(|h| (h.level, h.text.as_str())).collect();
        assert_eq!(texts[..3], [(1, "Title"), (2, "One"), (3, "Two bold u")]);
        assert!(r.html.contains("<h3 id=\"toggle-two-bold-u\" data-sourcepos=\"11:1-11:1\">Two <strong>bold</strong> <u>u</u></h3></summary>"), "{}", r.html);
        let toc = &r.html[r.html.find("<nav class=\"nd-toc\">").unwrap()..r.html.find("</nav>").unwrap()];
        assert!(toc.contains("<li class=\"lvl-1\"><a href=\"#one\">One</a></li><li class=\"lvl-2\"><a href=\"#toggle-two-bold-u\">"), "{toc}");
        assert!(!toc.contains("Title"), "{toc}");
        // An ordinary toggle stays as it is.
        assert!(render("<details>\n<summary>S</summary>\n\nx\n\n</details>\n").contains("<summary>S</summary>"));
    }

    #[test]
    fn the_app_page_takes_only_the_exact_tags() {
        let good = render_inert("<u>a</u> <span class=\"nd-c-red\">b</span>\n\n<div class=\"nd-bg-red\">\n\nc\n\n</div>\n");
        assert!(good.contains("<u>a</u> <span class=\"nd-c-red\">b</span>") && good.contains("<div class=\"nd-bg-red\">") && good.contains("</div>"), "{good}");
        for bad in [
            "<span class=\"nd-c-red\" onclick=\"x()\">b</span>",
            "<span class=\"nd-c-red\" style=\"a\">b</span>",
            "<span class=\"other\">b</span>",
            "<span class=\"nd-c-red other\">b</span>",
            "<u onmouseover=\"x()\">b</u>",
            "<div class=\"nd-bg-red\" id=\"app\">\n\nc\n\n</div>",
            "<div class=\"nd-bg-red\"><script>x()</script></div>",
            "<nav class=\"nd-toc\"><img src=x onerror=y></nav>",
            "<details open>\n<summary onclick=x>S</summary>\n</details>",
            "<<u>script>x",
            "<div class=\"nd-c-red\">\n<iframe src=a></iframe>",
        ] {
            let html = render_inert(bad);
            for tag in ["<span class=\"nd-c-red\" ", "<span class=\"other", "<span class=\"nd-c-red other", "<u on", "<div class=\"nd-bg-red\" ", "<script", "<img", "<iframe", "onclick=\"x", "<details open", "<summary on"] {
                assert!(!html.contains(tag), "{bad}: {html}");
            }
        }
        // Unclosed and nested tags, and the private marks used on the way, can't make anything.
        let odd = render_inert("\u{e000}0\u{e001} <span class=\"nd-c-red\"><span class=\"nd-bg-red\">x\n\n<span onclick=y>z</span>");
        assert!(odd.contains("<span class=\"nd-c-red\"><span class=\"nd-bg-red\">x") && !odd.contains("<span onclick"), "{odd}");
    }

    #[test]
    fn formatting_tags_are_not_active_content() {
        let new = "<u>a</u> <span class=\"nd-c-red\">b</span>\n\n<div class=\"nd-bg-red\">\n\n<nav class=\"nd-toc\"></nav>\n\n<details><summary><h2>T</h2></summary>\n\n</details>\n\n</div>\n";
        assert!(!adds_active_content("", new));
        for bad in [
            "<span class=\"nd-c-red\" onclick=\"x\">b</span>",
            "<span class=\"nd-c-red\">b<img src=x></span>",
            "<div class=\"evil\">\n\n</div>",
            "<div class=\"nd-c-red\">\n<script>x</script>",
            "<details><summary><h2>![a](http://t.example/p.png)</h2></summary>",
            "<details><summary><h2><img src=x></h2></summary>",
            "<details><summary><h2>[a](javascript:x)</h2></summary>",
            "<u onclick=x>",
        ] {
            assert!(adds_active_content("", bad), "{bad}");
        }
    }

    #[test]
    fn the_editor_and_rendered_notes_share_the_colours() {
        for color in page::COLORS {
            for rule in [format!(".nd-c-{color} {{"), format!(".nd-bg-{color} {{")] {
                assert!(page_css().contains(&rule), "{rule}");
            }
            // Once for the light theme and once for the dark one.
            assert_eq!(COLOR_CSS.matches(&format!("--ndc-{color}:")).count(), 2);
        }
        assert!(include_str!("../../editor/src/editor.css").starts_with("@import \"../../ui/nd-colors.css\";"));
    }

    /// What a page writes into toggles and table cells is drawn by the reading view.
    #[test]
    fn toggles_with_blocks_and_cells_of_a_page() {
        let md = "---\neditor: page\n---\n\n<details>\n<summary>Plain</summary>\n\n- item\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\n<details><summary><h2>Inner</h2></summary>\n\n**deep**\n\n</details>\n\n</details>\n";
        let html = render(md);
        for part in ["<summary>Plain</summary>", "<li", "<table", "<strong", "<h2 id=\"toggle-inner\""] {
            assert!(html.contains(part), "{part}: {html}");
        }
        assert_eq!(html.matches("</details>").count(), 2, "{html}");

        let cells = "| h<br>two | b |\n| :--- | --: |\n| <span class=\"nd-c-red\">red</span> | `x\\|y` |\n| [[Note\\|alias]] | a\\|b |\n";
        for html in [render(cells), render_inert(cells)] {
            assert_eq!(html.matches("<td").count(), 4, "{html}");
            assert!(html.contains("h<br>two") && html.contains("<span class=\"nd-c-red\">red</span>"), "{html}");
            assert!(html.contains("x|y</code>") && html.contains("a|b"), "{html}");
        }
        assert!(render(cells).contains("data-wikilink=\"Note\">alias</a>"), "{}", render(cells));
        assert!(!adds_active_content("", cells));
        // A line break is nothing more than that.
        assert!(adds_active_content("", "a<br onclick=x>b\n"));
    }

    #[test]
    fn page_header_renders_presets_and_safe_images_and_hides_raw_keys() {
        let md_preset = "---\neditor: page\nicon: \"\u{1f680}\"\ncover: gradient:ocean\ncover_pos: 25\n---\n\n# Launch\n";
        assert!(page::is_page(md_preset));
        let html = render(md_preset);
        assert!(html.contains("class=\"nd-page-header has-cover has-icon\""), "{html}");
        assert!(html.contains("data-cover=\"gradient:ocean\""), "{html}");
        assert!(html.contains("class=\"nd-page-icon\" aria-hidden=\"true\">\u{1f680}</div>"), "{html}");
        assert!(!html.contains("gradient:ocean</"), "{html}");
        assert!(!html.contains("cover_pos"), "{html}");
        // Presets have CSS rules from the shared list and no inline styles on preset divs.
        assert!(!html.contains("style=\"background"), "{html}");
        for (id, css) in page::COVER_PRESETS {
            assert!(page_css().contains(&format!("[data-cover=\"{id}\"] {{ background: {css}; }}")), "{id}");
        }

        let md_img = "---\neditor: page\ncover: assets/my%20cover.png\ncover_pos: 180\n---\n\n# Pic\n";
        let html = render(md_img);
        assert!(html.contains("<img class=\"nd-page-cover-el\" src=\"assets/my%20cover.png\" alt=\"\" style=\"object-position:center 100%\">"), "{html}");
        assert!(!html.contains("cover_pos"), "{html}");

        // Apostrophes in valid filenames are safely attribute-escaped.
        let md_apos = "---\neditor: page\ncover: \"assets/bob's.png\"\n---\n# Pic\n";
        assert!(render(md_apos).contains("src=\"assets/bob&#39;s.png\""));

        // Unsafe covers are dropped; raw front matter never leaks.
        for bad in ["../secret.png", "https://evil.example/a.png", "javascript:alert(1)//.png", "data:image/png;base64,abc.png", "/etc/a.png", "assets/a\\\"onerror=alert(1).png", "assets/<svg>.png"] {
            let md = format!("---\neditor: page\ncover: \"{bad}\"\n---\n# Safe\n");
            let html = render(&md);
            assert!(!html.contains("nd-page-cover"), "{bad}: {html}");
            assert!(!html.contains("onerror="), "{bad}: {html}");
        }

        // Unsandboxed renderers never emit cover image tags.
        assert!(!render_inert(md_img).contains("nd-page-header"));
        assert!(!render_copy(md_img).contains("nd-page-header"));

        // Rendered page with fenced code loads frame-bridge.js and has no inline event handlers.
        let code_html = render("```rust\nfn x() {}\n```\n");
        let doc = page(&code_html, "dark", None);
        assert!(doc.contains("/__nd/frame-bridge.js"), "{doc}");
        assert!(!doc.contains("onclick="), "{doc}");
    }

    #[test]
    fn page_css_includes_notion_syntax_and_inline_code_tokens() {
        let css = page_css();
        for needle in [
            "--nd-code-bg:#f7f6f3",
            "--nd-code-bg:#20232a",
            "--nd-inline-code-fg:#d44040",
            "--nd-inline-code-fg:#ff7b72",
            "#7c3aed",
            "#b794f6",
            "#0f7b45",
            "#7ee29a",
            "#6e7781",
            "#858e9e",
            "#c2410c",
            "#ff9e68",
            ".nd-code-toolbar",
            ".nd-page-cover",
            ".nd-font-serif",
            ".nd-font-mono",
            ".nd-small-text",
            ".nd-full-width",
            ".nd-locked",
            ".nd-page-lock-badge",
        ] {
            assert!(css.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn page_settings_apply_classes_badge_and_hide_raw_keys() {
        let md = "---\neditor: page\nfont: serif\nsmall_text: true\nfull_width: true\nlocked: true\n---\n\n# Styled\n\nBody text.\n";
        let html = render(md);
        assert!(html.contains("nd-page-body nd-font-serif nd-small-text nd-full-width nd-locked"), "{html}");
        assert!(html.contains("class=\"nd-page-lock-badge\""), "{html}");
        assert!(html.contains("<h1>") || html.contains("Styled"), "{html}");
        for raw in ["small_text", "full_width", "locked: true", "font: serif"] {
            assert!(!html.contains(raw), "raw front matter leaked ({raw}): {html}");
        }

        let md_mono = "\u{feff}---\r\neditor: page\r\nfont: mono\r\n...\r\n\n# Mono\n";
        let html_mono = render(md_mono);
        assert!(html_mono.contains("nd-page-body nd-font-mono"), "{html_mono}");
        assert!(!html_mono.contains("nd-page-lock-badge"), "{html_mono}");
        assert!(!html_mono.contains("font: mono"), "{html_mono}");

        let md_default = "---\neditor: page\nfont: sans\nsmall_text: false\nfull_width: false\nlocked: false\n---\n\n# Default\n";
        let html_default = render(md_default);
        assert!(!html_default.contains("nd-page-body"), "{html_default}");
        assert!(!html_default.contains("nd-font-serif") && !html_default.contains("nd-font-mono"), "{html_default}");
        assert!(!html_default.contains("small_text") && !html_default.contains("full_width") && !html_default.contains("locked"), "{html_default}");

        // Unsandboxed renderers never wrap with page-body or emit lock badge.
        assert!(!render_inert(md).contains("nd-page-body"));
        assert!(!render_copy(md).contains("nd-page-body"));
        assert!(!render_inert(md).contains("nd-page-lock-badge"));
        assert!(!render_copy(md).contains("nd-page-lock-badge"));
    }
}
