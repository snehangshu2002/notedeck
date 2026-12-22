//! LaTeX editor key handling and toolbar snippets (ui/latex.js `LATEX_TOOLS`, `applyTex`,
//! `handleEditKeys`, `lineStartOffset`, `lineOf`). OWNER: pdf-latex agent.
//!
//! The text logic is pure: it works on UTF-16 code units (like `textarea.selectionStart`) and
//! returns an `Edit` for the caller to apply with `setRangeText`.

/// What a `\ref`, `\cite`, `\input` or the like in `line` points to, for the command around UTF-16
/// column `col`: ("ref" | "cite" | "file", name).
pub fn target_at(line: &str, col: usize) -> Option<(&'static str, String)> {
    // Byte offset of the column.
    let mut units = 0;
    let at = line.char_indices().find(|(_, c)| { let here = units >= col; units += c.len_utf16(); here }).map_or(line.len(), |(i, _)| i);
    let mut from = 0;
    while let Some(pos) = line[from..].find('\\').map(|p| p + from) {
        let name_len = line[pos + 1..].bytes().take_while(u8::is_ascii_alphabetic).count();
        let cmd = &line[pos + 1..pos + 1 + name_len];
        from = pos + 1 + name_len.max(line[pos + 1..].chars().next().map_or(0, char::len_utf8));
        let kind = match cmd {
            "ref" | "eqref" | "autoref" | "cref" | "Cref" | "pageref" | "nameref" | "vref" | "hyperref" => "ref",
            "input" | "include" | "subfile" | "includegraphics" | "bibliography" | "addbibresource" | "import" | "subimport" => "file",
            c if c.to_ascii_lowercase().contains("cite") => "cite",
            _ => continue,
        };
        let mut i = pos + 1 + name_len;
        if line[i..].starts_with('*') {
            i += 1;
        }
        let mut arg = None;
        // Optional arguments first; `\hyperref[label]{text}` has its target there.
        while let Some(open) = line[i..].chars().next().filter(|c| matches!(c, '[' | '{')) {
            let end = line[i..].find(if open == '[' { ']' } else { '}' }).map(|e| e + i)?;
            if open == '{' || cmd == "hyperref" {
                arg = Some((i + 1, end));
                i = end + 1;
                // `\import{dir/}{file}`
                if cmd.ends_with("import") && line[i..].starts_with('{') {
                    let dir = line[arg?.0..arg?.1].trim();
                    let e = line[i..].find('}')? + i;
                    if (pos..=e).contains(&at) {
                        return Some((kind, format!("{}/{}", dir.trim_end_matches('/'), line[i + 1..e].trim())));
                    }
                    arg = None;
                }
                break;
            }
            i = end + 1;
        }
        let Some((a, b)) = arg else { continue };
        if !(pos..=b).contains(&at) {
            continue;
        }
        // Of several keys, the one under the pointer; the first when on the command itself.
        let mut start = a;
        let mut hit = None;
        for key in line[a..b].split(',') {
            if hit.is_none() || at >= start {
                hit = Some(key.trim());
            }
            start += key.len() + 1;
        }
        return hit.filter(|k| !k.is_empty()).map(|k| (kind, k.to_string()));
    }
    None
}

/// A toolbar button. `before`/`after` wrap the selection (or `ph`); `block` starts on a fresh line.
pub struct Tool {
    pub sep: bool,
    pub icon: Option<&'static str>,
    pub text: Option<&'static str>,
    pub title: &'static str,
    pub key: Option<char>,
    pub before: &'static str,
    pub after: &'static str,
    pub ph: &'static str,
    pub block: bool,
}

const fn tool(icon: Option<&'static str>, text: Option<&'static str>, title: &'static str, key: Option<char>, before: &'static str, after: &'static str, ph: &'static str, block: bool) -> Tool {
    Tool { sep: false, icon, text, title, key, before, after, ph, block }
}

const SEP: Tool = Tool { sep: true, icon: None, text: None, title: "", key: None, before: "", after: "", ph: "", block: false };

pub const LATEX_TOOLS: &[Tool] = &[
    tool(Some("bold"), None, "Bold (Ctrl+B)", Some('b'), "\\textbf{", "}", "bold", false),
    tool(Some("italic"), None, "Italic (Ctrl+I)", Some('i'), "\\textit{", "}", "italic", false),
    tool(Some("heading"), None, "Section", None, "\\section{", "}", "Title", true),
    tool(Some("list"), None, "Bullet list", None, "\\begin{itemize}\n  \\item ", "\n\\end{itemize}", "", true),
    SEP,
    tool(None, Some("x²"), "Inline math (Ctrl+M)", Some('m'), "$", "$", "x^2", false),
    tool(None, Some("∑"), "Equation", None, "\\begin{equation}\n  ", "\n  \\label{eq:}\n\\end{equation}", "E = mc^2", true),
    tool(Some("image"), None, "Figure", None, "\\begin{figure}[ht]\n  \\centering\n  \\includegraphics[width=0.7\\linewidth]{", "}\n  \\caption{Caption}\n  \\label{fig:}\n\\end{figure}", "image.png", true),
    tool(Some("sheet"), None, "Table", None, "\\begin{table}[ht]\n  \\centering\n  \\begin{tabular}{lll}\n    \\hline\n    ", " & B & C \\\\\n    \\hline\n    1 & 2 & 3 \\\\\n    \\hline\n  \\end{tabular}\n  \\caption{Caption}\n  \\label{tab:}\n\\end{table}", "A", true),
    SEP,
    tool(Some("quote"), None, "Citation", None, "\\cite{", "}", "key", false),
    tool(Some("link"), None, "Reference", None, "\\ref{", "}", "label", false),
];

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// How the caret ends up after `Edit::text` replaced `start..end`.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Caret {
    /// `setRangeText(..., "end")`: after the inserted text.
    End,
    /// `setRangeText(..., "start")`: before the inserted text.
    Start,
}

#[derive(Debug, PartialEq)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub caret: Caret,
    /// `setSelectionRange` applied afterwards.
    pub select: Option<(usize, usize)>,
}

#[derive(Debug, PartialEq)]
pub enum KeyAction {
    /// Not handled: let the browser type the key.
    None,
    /// Only the caret moved (typing over an auto-inserted closer).
    Move(usize),
    Edit(Edit),
}

/// Result of a toolbar snippet: the edit, with the inserted selection.
pub fn apply_tool(v: &[u16], s: usize, e: usize, t: &Tool) -> Edit {
    let sel: String = if s != e { String::from_utf16_lossy(&v[s..e]) } else { t.ph.to_string() };
    let lead = if t.block && s > 0 && v[s - 1] != b'\n' as u16 { "\n" } else { "" };
    let text = format!("{lead}{}{sel}{}", t.before, t.after);
    let a = s + lead.len() + utf16_len(t.before);
    Edit { start: s, end: e, text, caret: Caret::End, select: Some((a, a + utf16_len(&sel))) }
}

fn ch(v: &[u16], i: usize) -> Option<char> {
    v.get(i).and_then(|u| char::from_u32(*u as u32))
}

fn pair_of(c: char) -> Option<char> {
    match c {
        '{' => Some('}'),
        '[' => Some(']'),
        '$' => Some('$'),
        _ => None,
    }
}

fn slice(v: &[u16], a: usize, b: usize) -> String {
    if a >= b || a >= v.len() {
        return String::new();
    }
    String::from_utf16_lossy(&v[a..b.min(v.len())])
}

fn is_js_space(c: char) -> bool {
    c.is_whitespace()
}

/// 1-based line `line` -> UTF-16 offset of its first character (text length when past the end).
pub fn line_start_offset(text: &[u16], line: u32) -> usize {
    let mut off = 0;
    let mut i = 1;
    while i < line {
        match text[off..].iter().position(|u| *u == b'\n' as u16) {
            Some(p) => off += p + 1,
            None => return text.len(),
        }
        i += 1;
    }
    off
}

/// 1-based line of a UTF-16 offset.
pub fn line_of(text: &[u16], offset: usize) -> u32 {
    1 + text[..offset.min(text.len())].iter().filter(|u| **u == b'\n' as u16).count() as u32
}

/// `\begin{env}[..]{..}` at the end of `line_text` (regex `\\begin\{([^}]+)\}(?:\[[^\]]*\]|\{[^}]*\})*\s*$`).
fn begin_env_at_end(line_text: &str) -> Option<String> {
    let chars: Vec<char> = line_text.chars().collect();
    let pat: Vec<char> = "\\begin{".chars().collect();
    let mut i = 0;
    while i + pat.len() <= chars.len() {
        if chars[i..i + pat.len()] == pat[..] {
            let ns = i + pat.len();
            let mut j = ns;
            while j < chars.len() && chars[j] != '}' {
                j += 1;
            }
            if j < chars.len() && j > ns {
                let name: String = chars[ns..j].iter().collect();
                let mut k = j + 1;
                loop {
                    let close = match chars.get(k) {
                        Some('[') => ']',
                        Some('{') => '}',
                        _ => break,
                    };
                    let mut m = k + 1;
                    while m < chars.len() && chars[m] != close {
                        m += 1;
                    }
                    if m >= chars.len() {
                        break;
                    }
                    k = m + 1;
                }
                if chars[k..].iter().all(|c| is_js_space(*c)) {
                    return Some(name);
                }
            }
        }
        i += 1;
    }
    None
}

/// `/^\s*\\item\b/`
fn starts_with_item(line_text: &str) -> bool {
    let t = line_text.trim_start();
    match t.strip_prefix("\\item") {
        Some(rest) => !rest.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_'),
        None => false,
    }
}

/// Port of `handleEditKeys`: auto-closing pairs, type-over, pair deletion, Enter inside
/// environments and lists, Tab as two spaces. `key` is `KeyboardEvent.key`; any of ctrl/meta/alt
/// leaves the key alone.
pub fn handle_edit_key(key: &str, mods: bool, v: &[u16], s: usize, en: usize) -> KeyAction {
    if mods {
        return KeyAction::None;
    }
    let next = ch(v, s);
    let prev = if s > 0 { ch(v, s - 1) } else { None };
    if key == "Tab" {
        return KeyAction::Edit(Edit { start: s, end: en, text: "  ".into(), caret: Caret::End, select: None });
    }
    let mut kc = key.chars();
    let key_char = match (kc.next(), kc.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    };
    // Type over an auto-inserted closer.
    if let Some(k) = key_char {
        if matches!(k, '}' | ']' | '$') && s == en && next == Some(k) && prev != Some('\\') {
            let odd_dollars = v[..s].iter().filter(|u| **u == b'$' as u16).count() % 2 == 1;
            if k != '$' || odd_dollars {
                return KeyAction::Move(s + 1);
            }
        }
        if let Some(close) = pair_of(k) {
            if prev != Some('\\') {
                if s != en {
                    let sel = slice(v, s, en);
                    return KeyAction::Edit(Edit {
                        start: s,
                        end: en,
                        text: format!("{k}{sel}{close}"),
                        caret: Caret::End,
                        select: Some((s + 1, en + 1)),
                    });
                }
                // Only auto-close before whitespace / closers / end of text.
                let ok = match next {
                    None => true,
                    Some(n) => is_js_space(n) || matches!(n, '}' | ')' | ']' | '$' | ',' | '.'),
                };
                if ok {
                    if k == '$' && prev.is_some_and(|p| p.is_ascii_alphanumeric() || p == '_') {
                        return KeyAction::None;
                    }
                    return KeyAction::Edit(Edit { start: s, end: en, text: format!("{k}{close}"), caret: Caret::End, select: Some((s + 1, s + 1)) });
                }
                return KeyAction::None;
            }
        }
    }
    if key == "Backspace" && s == en && s > 0 {
        if let (Some(p), Some(n)) = (prev, next) {
            if pair_of(p) == Some(n) && (s < 2 || ch(v, s - 2) != Some('\\')) {
                return KeyAction::Edit(Edit { start: s - 1, end: s + 1, text: String::new(), caret: Caret::End, select: None });
            }
        }
    }
    if key == "Enter" && s == en {
        // lastIndexOf("\n", s - 1) + 1
        let from = s.saturating_sub(1);
        let ls = if v.is_empty() {
            0
        } else {
            (0..=from.min(v.len() - 1)).rev().find(|i| v[*i] == b'\n' as u16).map_or(0, |i| i + 1)
        };
        let line_text = slice(v, ls, s);
        let indent: String = line_text.chars().take_while(|c| is_js_space(*c)).collect();
        let line_end = v[s.min(v.len())..].iter().position(|u| *u == b'\n' as u16).map_or(v.len(), |p| s + p);
        if let Some(env) = begin_env_at_end(&line_text) {
            if s == line_end {
                let rest = slice(v, s, v.len());
                let opens = rest.matches(&format!("\\begin{{{env}}}")).count();
                let closes = rest.matches(&format!("\\end{{{env}}}")).count();
                let inner = if env == "itemize" || env == "enumerate" { format!("{indent}  \\item ") } else { format!("{indent}  ") };
                if closes > opens {
                    return KeyAction::Edit(Edit { start: s, end: s, text: format!("\n{inner}"), caret: Caret::End, select: None });
                }
                let c = s + 1 + utf16_len(&inner);
                return KeyAction::Edit(Edit {
                    start: s,
                    end: s,
                    text: format!("\n{inner}\n{indent}\\end{{{env}}}"),
                    caret: Caret::Start,
                    select: Some((c, c)),
                });
            }
        }
        if !indent.is_empty() {
            let item = if starts_with_item(&line_text) && line_text.trim() != "\\item" { "\\item " } else { "" };
            return KeyAction::Edit(Edit { start: s, end: s, text: format!("\n{indent}{item}"), caret: Caret::End, select: None });
        }
    }
    KeyAction::None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn auto_close_brace_at_end() {
        let v = u("ab");
        match handle_edit_key("{", false, &v, 2, 2) {
            KeyAction::Edit(e) => {
                assert_eq!(e.text, "{}");
                assert_eq!(e.select, Some((3, 3)));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn type_over_closer_and_backspace_pair() {
        let v = u("{}");
        assert_eq!(handle_edit_key("}", false, &v, 1, 1), KeyAction::Move(2));
        match handle_edit_key("Backspace", false, &v, 1, 1) {
            KeyAction::Edit(e) => assert_eq!((e.start, e.end, e.text.as_str()), (0, 2, "")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn dollar_after_word_is_not_paired() {
        let v = u("a");
        assert_eq!(handle_edit_key("$", false, &v, 1, 1), KeyAction::None);
    }

    #[test]
    fn enter_after_begin_adds_end() {
        let v = u("\\begin{itemize}");
        match handle_edit_key("Enter", false, &v, v.len(), v.len()) {
            KeyAction::Edit(e) => {
                assert_eq!(e.text, "\n  \\item \n\\end{itemize}");
                assert_eq!(e.caret, Caret::Start);
                assert_eq!(e.select, Some((v.len() + 1 + 8, v.len() + 1 + 8)));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn enter_after_closed_env_only_indents() {
        let t = "\\begin{itemize}\n\\end{itemize}";
        let v = u(t);
        let s = "\\begin{itemize}".len();
        match handle_edit_key("Enter", false, &v, s, s) {
            KeyAction::Edit(e) => assert_eq!(e.text, "\n  \\item "),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn enter_keeps_indent_and_item() {
        let v = u("  \\item foo");
        match handle_edit_key("Enter", false, &v, v.len(), v.len()) {
            KeyAction::Edit(e) => assert_eq!(e.text, "\n  \\item "),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn begin_with_options_matches() {
        assert_eq!(begin_env_at_end("\\begin{figure}[ht]").as_deref(), Some("figure"));
        assert_eq!(begin_env_at_end("\\begin{tabular}{lll}  ").as_deref(), Some("tabular"));
        assert_eq!(begin_env_at_end("\\begin{figure} text"), None);
    }

    #[test]
    fn tool_wraps_selection_with_lead_newline() {
        let v = u("ab");
        let t = &LATEX_TOOLS[2]; // section, block
        let e = apply_tool(&v, 2, 2, t);
        assert_eq!(e.text, "\n\\section{Title}");
        assert_eq!(e.select, Some((2 + 1 + 9, 2 + 1 + 9 + 5)));
    }

    #[test]
    fn finds_what_a_command_points_to() {
        let l = "Sée \\ref{fig:a} and \\cite[p.~3]{knuth, lamport}, \\include{chapters/two}.";
        let at = |s: &str| target_at(l, l[..l.find(s).unwrap()].encode_utf16().count());
        assert_eq!(at("ref{"), Some(("ref", "fig:a".into())));
        assert_eq!(at("cite"), Some(("cite", "knuth".into())));
        assert_eq!(at("nuth"), Some(("cite", "knuth".into())));
        assert_eq!(at("port}"), Some(("cite", "lamport".into())));
        assert_eq!(at("two}"), Some(("file", "chapters/two".into())));
        assert_eq!(at(" and"), None);
        assert_eq!(target_at("\\import{parts/}{one}", 18), Some(("file", "parts/one".into())));
        assert_eq!(target_at("\\hyperref[sec:x]{here}", 12), Some(("ref", "sec:x".into())));
        assert_eq!(target_at("a \\\\ b", 3), None);
    }

    #[test]
    fn line_helpers() {
        let v = u("a\nbb\nc");
        assert_eq!(line_start_offset(&v, 1), 0);
        assert_eq!(line_start_offset(&v, 2), 2);
        assert_eq!(line_start_offset(&v, 3), 5);
        assert_eq!(line_start_offset(&v, 9), v.len());
        assert_eq!(line_of(&v, 3), 2);
    }
}
