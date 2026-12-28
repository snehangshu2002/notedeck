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
    let mut text = title.to_string();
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
        ];
        for (from, to) in cases {
            assert_eq!(file_stem(from).as_deref(), Some(to), "{from:?}");
        }
        assert_eq!(file_stem(" ??? "), None);
        assert_eq!(file_stem(&"é".repeat(300)).unwrap().chars().count(), MAX_NAME);
    }
}
