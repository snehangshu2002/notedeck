//! An event's description as plain text. Google allows HTML in it (and Google Calendar writes
//! it). The result is only ever shown as text; this is about making it readable.

/// Longer descriptions are cut.
const MAX_CHARS: usize = 8000;

/// Tags that start a new line.
const BLOCK: [&str; 16] =
    ["br", "p", "div", "li", "ul", "ol", "tr", "table", "h1", "h2", "h3", "h4", "h5", "h6", "blockquote", "pre"];
/// Tags that are only removed. Anything else that looks like a tag stays as written, so that
/// plain text such as `<john@example.com>` or `a <b and c> d` is not eaten.
const INLINE: [&str; 20] = [
    "a", "b", "i", "u", "em", "strong", "span", "font", "s", "strike", "sub", "sup", "code", "html", "body", "head", "hr", "img", "td", "th",
];
/// Their content goes too.
const HIDDEN: [&str; 4] = ["script", "style", "title", "template"];

struct Tag<'a> {
    name: String,
    closing: bool,
    attributes: &'a str,
    /// Bytes of the whole tag.
    len: usize,
}

/// The tag at the start of `s` (which begins with `<`).
fn tag(s: &str) -> Option<Tag<'_>> {
    let mut rest = &s[1..];
    let closing = rest.starts_with('/');
    if closing {
        rest = &rest[1..];
    }
    let n = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
    let name = rest[..n].to_ascii_lowercase();
    let after = &rest[n..];
    if name.is_empty() || !(after.starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>')) {
        return None;
    }
    // A `>` inside a quoted value does not end the tag.
    let mut quote = None;
    for (i, c) in after.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if c == q => quote = None,
            (None, '>') => return Some(Tag { name, closing, attributes: &after[..i], len: s.len() - after.len() + i + 1 }),
            _ => {}
        }
    }
    None
}

fn attribute(attributes: &str, name: &str) -> Option<String> {
    let lower = attributes.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(name).map(|i| i + from) {
        from = at + name.len();
        if at > 0 && !lower.as_bytes()[at - 1].is_ascii_whitespace() {
            continue;
        }
        let Some(value) = attributes[from..].trim_start().strip_prefix('=').map(str::trim_start) else { continue };
        let value = match value.chars().next() {
            Some(q @ ('"' | '\'')) => value[1..].split(q).next(),
            _ => value.split_whitespace().next(),
        };
        return value.map(decode);
    }
    None
}

/// The entity at the start of `s` (which begins with `&`), and its length.
fn entity(s: &str) -> Option<(char, usize)> {
    let end = s.bytes().take(12).position(|b| b == b';')?;
    let name = &s[1..end];
    let c = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '\u{2013}',
        "mdash" => '\u{2014}',
        "hellip" => '\u{2026}',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "ldquo" => '\u{201c}',
        "rdquo" => '\u{201d}',
        "bull" => '\u{2022}',
        _ => {
            let number = name.strip_prefix('#')?;
            let n = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(n)?
        }
    };
    Some((c, end + 1))
}

fn decode(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let (c, len) = entity(rest).unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
}

pub fn to_text(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    // The open link: its address and where its text began.
    let mut link: Option<(String, usize)> = None;
    while let Some(i) = rest.find(['<', '&']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        if rest.starts_with('&') {
            let (c, len) = entity(rest).unwrap_or(('&', 1));
            out.push(c);
            rest = &rest[len..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |end| &after[end + 3..]);
            continue;
        }
        let known = |t: &Tag| [&BLOCK[..], &INLINE[..], &HIDDEN[..]].iter().any(|set| set.contains(&t.name.as_str()));
        let Some(found) = tag(rest).filter(known) else {
            out.push('<');
            rest = &rest[1..];
            continue;
        };
        rest = &rest[found.len..];
        let name = found.name.as_str();
        if HIDDEN.contains(&name) && !found.closing {
            let end = rest.to_ascii_lowercase().find(&format!("</{name}"));
            rest = end.map_or("", |end| &rest[end..]);
        } else if name == "a" && !found.closing {
            link = attribute(found.attributes, "href").map(|href| (href, out.len()));
        } else if name == "a" {
            if let Some((href, from)) = link.take() {
                let web = ["http://", "https://", "mailto:"].iter().any(|s| href.starts_with(s));
                let text = out[from..].trim();
                let same = text == href || href.strip_prefix("mailto:") == Some(text) || text.trim_end_matches('/') == href.trim_end_matches('/');
                if web && !same {
                    let shown = if text.is_empty() { href } else { format!(" ({href})") };
                    out.push_str(&shown);
                }
            }
        } else if name == "li" && !found.closing {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("\u{2022} ");
        } else if BLOCK.contains(&name) && (name == "br" || !out.ends_with('\n')) {
            out.push('\n');
        }
    }
    out.push_str(rest);
    // At most one empty line in a row, and no control characters.
    let mut lines: Vec<String> = Vec::new();
    for line in out.replace("\r\n", "\n").split('\n') {
        let line: String = line.chars().filter(|c| !c.is_control() || *c == '\t').collect();
        let line = line.trim_end().to_string();
        if line.is_empty() && lines.last().is_none_or(String::is_empty) {
            continue;
        }
        lines.push(line);
    }
    let text = lines.join("\n").trim_end().to_string();
    match text.char_indices().nth(MAX_CHARS) {
        Some((i, _)) => format!("{}\u{2026}", &text[..i]),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::to_text;

    #[test]
    fn html_becomes_readable_text() {
        assert_eq!(to_text("<p>Hello <b>there</b></p><ul><li>one</li><li>two</li></ul>"), "Hello there\n\u{2022} one\n\u{2022} two");
        assert_eq!(to_text("a<br>b<br/><br><br>c"), "a\nb\n\nc");
        assert_eq!(to_text("Fish &amp; chips &lt;3 &#233;&#x41; &nbsp;&unknown; & done"), "Fish & chips <3 \u{e9}A  &unknown; & done");
        assert_eq!(
            to_text("<a href=\"https://example.com/x?a=1&amp;b=2\">the doc</a> <a href='https://e.org/'>https://e.org/</a>"),
            "the doc (https://example.com/x?a=1&b=2) https://e.org/"
        );
        // Plain text is left as it is.
        let plain = "Ask <john@example.com> if a < b\nand <Bob> too";
        assert_eq!(to_text(plain), plain);
    }

    #[test]
    fn scripts_and_dangerous_links_leave_nothing() {
        let text = to_text(
            "<script>alert(1)</script><style>p{}</style>x<img src=x onerror=\"alert(2)\"><!-- hidden -->\
             <a href=\"javascript:alert(3)\" title=\"a>b\">click</a><SCRIPT type=a>bad()",
        );
        assert_eq!(text, "xclick");
        // Whatever an entity spells stays text.
        assert_eq!(to_text("&lt;script&gt;"), "<script>");
        assert!(to_text(&"y".repeat(9000)).chars().count() == 8001);
    }
}
