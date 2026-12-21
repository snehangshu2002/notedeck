//! Markdown rendering (CommonMark + GitHub extensions) via comrak with syntect highlighting,
//! plus standalone line-numbered code highlighting for text/code files.

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::OnceLock;

use comrak::adapters::SyntaxHighlighterAdapter;
use comrak::html::Anchorizer;
use comrak::nodes::{AstNode, NodeValue};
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

fn options() -> Options<'static> {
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
    o.parse.smart = true;
    // Raw HTML is allowed: notes are shown in a sandboxed frame.
    o.render.unsafe_ = true;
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
    render_with(text, &o, false).html
}

/// Render Markdown and, from the same parse, its outline and word statistics.
pub fn render_full(text: &str) -> Rendered {
    render_with(text, &options(), true)
}

fn render_with(text: &str, o: &Options, live_blocks: bool) -> Rendered {
    let adapter = SyntectAdapter;
    let mut plugins = Plugins::default();
    plugins.render.codefence_syntax_highlighter = Some(&adapter);

    let arena = Arena::new();
    let root = parse_document(&arena, text, o);

    // comrak anchorizes every heading in document order; doing the same with a fresh
    // Anchorizer reproduces its ids exactly, including the -1, -2 suffixes of duplicates.
    let mut anchorizer = Anchorizer::new();
    let mut outline = Vec::new();
    let mut fm_lines = 0;
    for node in root.descendants() {
        let mut live_html: Option<String> = None;
        {
            let data = node.data.borrow();
            match &data.value {
                NodeValue::FrontMatter(fm) => fm_lines = fm.lines().count(),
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
    // Front matter is cut before parsing, so source lines are relative to the body.
    if fm_lines > 0 {
        for h in &mut outline {
            h.line += fm_lines;
        }
    }

    let mut out = Vec::with_capacity(text.len() * 2);
    let html = match format_html_with_plugins(root, o, &mut out, &plugins) {
        Ok(()) => String::from_utf8(out).unwrap_or_default(),
        Err(_) => markdown_to_html_with_plugins(text, o, &plugins),
    };
    Rendered { html, outline, stats: word_stats(text, true) }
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

fn strip_front_matter(text: &str) -> &str {
    let rest = text.strip_prefix("---\r\n").or_else(|| text.strip_prefix("---\n"));
    let Some(rest) = rest else { return text };
    let mut pos = 0;
    for line in rest.split_inclusive('\n') {
        pos += line.len();
        if line.trim_end_matches(['\r', '\n']) == "---" && line.ends_with('\n') {
            return &rest[pos..];
        }
    }
    text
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

pub fn page_css() -> &'static str {
    static CSS: OnceLock<String> = OnceLock::new();
    CSS.get_or_init(|| {
        let light = scoped_syntect_css("pre.nd-hl", pick_theme("light"));
        let dark = scoped_syntect_css("html[data-theme=dark] pre.nd-hl", pick_theme("dark"));
        format!("{BASE_CSS}\n{light}\n{dark}")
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
        ("var(--bg, #141415)", "var(--fg, #ededed)")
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
:root { color-scheme: light dark; --fg:#171717; --bg:#ffffff; --muted:#525252; --border:#e5e5e5; --code:#f4f4f5; --link:#171717; --check:url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Cpath d='M3.5 8.5l3 3 6-6.5' stroke='white' stroke-width='2.2' fill='none' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E"); }
html[data-theme=dark] { --fg:#ededed; --bg:#141415; --muted:#a3a3a3; --border:#2a2a2c; --code:#1c1c1e; --link:#ededed; --check:url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Cpath d='M3.5 8.5l3 3 6-6.5' stroke='%23141415' stroke-width='2.2' fill='none' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E"); }
html { background: var(--bg); }
body { color: var(--fg); background: var(--bg); font: 16px/1.65 system-ui, -apple-system, "Segoe UI", Ubuntu, Cantarell, sans-serif;
       max-width: 860px; margin: 0 auto; padding: 2rem 2.2rem 4rem; word-wrap: break-word; }
h1,h2,h3,h4 { line-height: 1.25; margin: 1.6em 0 .6em; }
h1 { font-size: 2em; border-bottom: 1px solid var(--border); padding-bottom: .3em; margin-top: .4em; }
h2 { font-size: 1.5em; border-bottom: 1px solid var(--border); padding-bottom: .3em; }
a { color: var(--link); text-decoration: underline; text-decoration-color: var(--muted); text-underline-offset: 2px; }
a:hover { text-decoration-color: currentColor; }
code, pre { font-family: ui-monospace, "JetBrains Mono", "Cascadia Code", "DejaVu Sans Mono", monospace; font-size: .9em; }
code { background: var(--code); padding: .15em .35em; border-radius: 5px; }
pre { background: var(--code); padding: 1em; border-radius: 8px; overflow: auto; }
pre code { background: none; padding: 0; }
blockquote { margin: 0; padding: 0 1em; color: var(--muted); border-left: .25em solid var(--border); }
table { border-collapse: collapse; display: block; overflow: auto; }
th, td { border: 1px solid var(--border); padding: 6px 13px; }
tr:nth-child(2n) { background: var(--code); }
img { max-width: 100%; }
hr { border: 0; border-top: 1px solid var(--border); margin: 2em 0; }
ul.contains-task-list, li:has(> input[type=checkbox]) { list-style: none; }
ul:has(> li > input[type=checkbox]) { padding-left: 1.2em; }
li input[type=checkbox] { appearance: none; width: 1em; height: 1em; margin: 0 .45em 0 -1.3em; vertical-align: -.15em;
  border: 1.5px solid var(--muted); border-radius: 4px; background: var(--bg); }
li input[type=checkbox]:checked { background: var(--fg) var(--check) center/100% no-repeat; border-color: var(--fg); }
.katex-display, .nd-math-block { overflow-x: auto; overflow-y: hidden; }
.nd-math-block { margin: 1em 0; text-align: center; }
"#;

pub fn page(body_html: &str, theme: &str, base: Option<&str>) -> String {
    let base_tag = base.map(|b| format!("<base href=\"{b}\">")).unwrap_or_default();
    let theme = if theme == "dark" { "dark" } else { "light" };
    let css = page_css();
    // The bridge (without a token) only typesets math; it loads KaTeX from /__nd/vendor/katex/.
    let math = if body_html.contains("data-math-style") { "<script src=\"/__nd/frame-bridge.js\"></script>" } else { "" };
    format!(
        "<!DOCTYPE html><html data-theme=\"{theme}\"><head><meta charset=\"utf-8\">{base_tag}<style>{css}</style></head><body>{body_html}{math}</body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
}

