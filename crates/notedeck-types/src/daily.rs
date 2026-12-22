//! Daily notes, templates and quick capture: the parts without files or clocks, shared by the
//! backend and the UI.

use serde::{Deserialize, Serialize};

/// A local date and time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    pub year: i32,
    /// 1-12
    pub month: u32,
    /// 1-31
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    /// 0 = Monday
    pub weekday: u32,
}

const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

impl Stamp {
    /// Midnight of a `YYYY-MM-DD` date; `None` if it isn't a real one.
    pub fn of_date(date: &str) -> Option<Stamp> {
        let day = crate::day_number(date)?;
        let part = |r| date.get(r).and_then(|p: &str| p.parse().ok());
        Some(Stamp { year: part(0..4)? as i32, month: part(5..7)?, day: part(8..10)?, hour: 0, minute: 0, weekday: crate::weekday(day) })
    }

    /// `YYYY-MM-DD`
    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// `HH:MM`
    pub fn time(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }
}

/// Format a date with `YYYY YY MMMM MMM MM DD dddd ddd` and the separators `- _ . , ( ) space`
/// and `/` (subfolders). Anything else is refused, so the result is always a safe relative
/// path on Linux and Windows.
pub fn format_date(format: &str, at: &Stamp) -> Result<String, String> {
    let month = MONTHS[(at.month.clamp(1, 12) - 1) as usize];
    let day = DAYS[(at.weekday % 7) as usize];
    let mut out = String::new();
    let mut rest = format;
    'next: while !rest.is_empty() {
        let tokens: [(&str, String); 8] = [
            ("YYYY", format!("{:04}", at.year)),
            ("YY", format!("{:02}", at.year.rem_euclid(100))),
            ("MMMM", month.to_string()),
            ("MMM", month[..3].to_string()),
            ("MM", format!("{:02}", at.month)),
            ("DD", format!("{:02}", at.day)),
            ("dddd", day.to_string()),
            ("ddd", day[..3].to_string()),
        ];
        for (token, value) in tokens {
            if let Some(r) = rest.strip_prefix(token) {
                out.push_str(&value);
                rest = r;
                continue 'next;
            }
        }
        let c = rest.chars().next().unwrap_or_default();
        if !"-_.,() /".contains(c) {
            return Err(format!("\u{201c}{c}\u{201d} can't be used in the file name format. Use YYYY, YY, MM, MMM, MMMM, DD, ddd, dddd and - _ . , ( ) /"));
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    check_rel(&out, "The file name")?;
    Ok(out)
}

/// A library-relative path made of ordinary names: nothing hidden, nothing that leaves the
/// library, nothing Windows refuses.
pub fn check_rel(rel: &str, what: &str) -> Result<(), String> {
    for part in rel.split('/') {
        let reserved = {
            let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
            matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit()))
        };
        if part.is_empty()
            || part.starts_with('.')
            || part.starts_with(' ')
            || part.ends_with('.')
            || part.ends_with(' ')
            || reserved
            || part.contains(|c: char| c.is_control() || "\\:*?\"<>|".contains(c))
        {
            return Err(format!("{what} isn't a usable name: \u{201c}{rel}\u{201d}"));
        }
    }
    Ok(())
}

/// What a template's variables stand for.
pub struct Vars<'a> {
    pub date: &'a str,
    pub time: &'a str,
    pub title: &'a str,
    /// Set for a meeting note. `{{start}}`, `{{end}}`, `{{location}}`, `{{attendees}}` and
    /// `{{event_link}}` then have values too, and `title`, `location` and `attendees`, which
    /// other people wrote, are escaped for where they land.
    pub meeting: Option<&'a Meeting<'a>>,
}

/// The variables only a meeting note has. `start`, `end` and `link` are made by NoteDeck.
#[derive(Clone, Copy, Default)]
pub struct Meeting<'a> {
    pub start: &'a str,
    pub end: &'a str,
    pub location: &'a str,
    /// The guests, already joined.
    pub attendees: &'a str,
    /// An `https` address that was checked (`link_value`), or "".
    pub link: &'a str,
}

/// Fill in `{{date}}`, `{{time}}`, `{{title}}` and remove `{{cursor}}`. Anything else stays as
/// text. Values are never expanded again. Also returns where the first `{{cursor}}` was, counted
/// as the editor counts: UTF-16 units, with every line break as one.
pub fn expand(template: &str, vars: &Vars) -> (String, Option<usize>) {
    let mut out = String::with_capacity(template.len());
    let mut cursor = None;
    let mut rest = template;
    let front = if vars.meeting.is_some() { front_matter(template).map_or(0, |f| f.close) } else { 0 };
    while let Some(at) = rest.find("{{") {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // (name, value, written by other people)
        let known = [("{{date}}", vars.date, false), ("{{time}}", vars.time, false), ("{{title}}", vars.title, true), ("{{cursor}}", "", false)];
        let meeting = vars.meeting.map(|m| {
            [("{{start}}", m.start, false), ("{{end}}", m.end, false), ("{{location}}", m.location, true), ("{{attendees}}", m.attendees, true), ("{{event_link}}", m.link, false)]
        });
        match known.iter().chain(meeting.iter().flatten()).find(|(name, ..)| rest.starts_with(name)) {
            Some(&(name, value, theirs)) => {
                if name == "{{cursor}}" && cursor.is_none() {
                    cursor = Some(editor_len(&out));
                }
                let pos = template.len() - rest.len();
                if !theirs || vars.meeting.is_none() {
                    out.push_str(value);
                } else if pos < front {
                    let before = line_before(template, pos);
                    let after = rest[name.len()..].split(['\r', '\n']).next().unwrap_or("");
                    out.push_str(&yaml_value(value, before, after));
                } else if in_html_tag(line_before(template, pos)) {
                    out.push_str(&attribute_value(value));
                } else {
                    out.push_str(&markdown_value(value));
                }
                rest = &rest[name.len()..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    (out, cursor)
}

/// What stands on a placeholder's line before it.
fn line_before(template: &str, pos: usize) -> &str {
    &template[template[..pos].rfind('\n').map_or(0, |i| i + 1)..pos]
}

/// Is this inside an HTML tag the template opened, as in `<span title="`?
fn in_html_tag(before: &str) -> bool {
    before.rfind('<').is_some_and(|i| !before[i..].contains('>') && before[i + 1..].starts_with(|c: char| c.is_ascii_alphabetic()))
}

/// For inside a tag: nothing that could end the attribute or start another, quoted or not.
fn attribute_value(value: &str) -> String {
    let mut out = String::new();
    for c in one_line(value).chars() {
        if "&<>\"'`= /".contains(c) {
            out.push_str(&format!("&#{};", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Where the front matter of a note is, by the rules the index reads it with.
pub struct FrontMatter {
    /// The first byte after the opening `---` line.
    pub open: usize,
    /// The first byte of the closing line.
    pub close: usize,
}

pub fn front_matter(text: &str) -> Option<FrontMatter> {
    let bom = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    let rest = &text[bom..];
    let first = if rest.starts_with("---\r\n") { 5 } else if rest.starts_with("---\n") { 4 } else { return None };
    let open = bom + first;
    let mut pos = open;
    for line in text[open..].split_inclusive('\n') {
        if matches!(line.trim_end_matches(['\r', '\n']), "---" | "...") {
            return Some(FrontMatter { open, close: pos });
        }
        pos += line.len();
    }
    None
}

/// Somebody else's text as one plain line: no line breaks, control or direction characters.
pub fn one_line(value: &str) -> String {
    let hidden = |c: char| {
        c.is_control() || c.is_whitespace() || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}')
    };
    value.split(hidden).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Would comrak make a link of a part of this by itself?
fn linkable(value: &str) -> bool {
    let at = value.char_indices().any(|(i, c)| {
        c == '@' && value[..i].chars().next_back().is_some_and(|c| !c.is_whitespace()) && value[i + 1..].chars().next().is_some_and(|c| !c.is_whitespace())
    });
    at || value.contains("://") || value.to_ascii_lowercase().contains("www.")
}

/// Somebody else's text for the body of a Markdown note: it shows as it is, and can't become
/// HTML, a link, a heading, a task, a tag, a wiki link, a block ID or front matter.
pub fn markdown_value(value: &str) -> String {
    let value = one_line(value);
    // An address can't be escaped against being linked; a code span keeps it exact.
    if linkable(&value) {
        let value = value.replace('<', "\u{2039}").replace('>', "\u{203a}").replace('|', "\u{a6}");
        let longest = value.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest + 1);
        let pad = if value.starts_with('`') || value.ends_with('`') { " " } else { "" };
        return format!("{fence}{pad}{value}{pad}{fence}");
    }
    let mut out = String::with_capacity(value.len());
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let mut last = ' ';
    for (i, c) in value.char_indices() {
        // Highlights, embeds and callouts are found after escapes are gone, so the pairs that
        // start them are kept apart by an invisible joiner.
        // A leading `[` as well: after `- `, `[ ]` is a task box even when it is escaped.
        if matches!((last, c), ('[', '[') | ('[', '!') | ('=', '=')) || i == 0 && c == '[' {
            out.push('\u{2060}');
        }
        last = c;
        match c {
            '<' => out.push_str("&lt;"),
            '>' if i == 0 => out.push_str("&gt;"),
            '&' => {
                let entity = value[i + 1..].split_once(';').is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c == '#' || c.is_ascii_alphanumeric()));
                out.push_str(if entity { "&amp;" } else { "&" });
            }
            // Not `\\``: the tag and link scanners would pair it with a later code span.
            '`' => out.push_str("&#96;"),
            '\\' | '*' | '_' | '[' | ']' | '#' | '~' | '^' | '$' | '|' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            // (`:--` under a paragraph would make a table of the two.)
            '-' | '+' | '=' | ':' if i == 0 => {
                out.push('\\');
                out.push(c);
            }
            '.' | ')' if i > 0 && i == digits => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// A YAML double-quoted string holding exactly `value` (made one line).
pub fn yaml_string(value: &str) -> String {
    format!("\"{}\"", one_line(value).replace('\\', "\\\\").replace('"', "\\\""))
}

/// Somebody else's text inside front matter, by what stands around it on its line.
fn yaml_value(value: &str, before: &str, after: &str) -> String {
    let value = one_line(value);
    // Inside the template's own quotes?
    let (mut quote, mut last, mut chars) = (None, None, before.chars().peekable());
    while let Some(c) = chars.next() {
        match quote {
            Some('"') if c == '\\' => {
                chars.next();
            }
            Some('\'') if c == '\'' && chars.peek() == Some(&'\'') => {
                chars.next();
            }
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '\'') && matches!(last, None | Some(':' | '-' | '[' | ',' | '{' | '?')) => quote = Some(c),
            None => {}
        }
        if !c.is_whitespace() {
            last = Some(c);
        }
    }
    match quote {
        Some('"') => value.replace('\\', "\\\\").replace('"', "\\\""),
        Some(_) => value.replace('\'', "''"),
        None => {
            let lead = before.trim_end();
            let starts = lead.is_empty()
                || (lead.ends_with([':', '-']) && before.ends_with([' ', '\t']))
                || lead.ends_with(['[', ',']);
            let rest = after.trim_start();
            let ends = rest.is_empty() || rest.starts_with([',', ']']) || (rest.starts_with('#') && after.starts_with([' ', '\t']));
            if starts && ends {
                yaml_string(&value)
            } else {
                // Part of a longer unquoted value: only what can't change its meaning stays.
                let plain: String = value.chars().map(|c| if "\"'[]{},&*!|>%@`#:\\".contains(c) { ' ' } else { c }).collect();
                one_line(&plain).trim_start_matches(['-', '?', ' ']).to_string()
            }
        }
    }
}

/// An address that can stand in a note as it is, also inside `(...)`: nothing in it ends a
/// Markdown link, a table cell or a line.
pub fn link_value(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.chars() {
        if c.is_control() || c.is_whitespace() || "\"'()[]{}<>|\\^`$*".contains(c) {
            let mut bytes = [0; 4];
            for b in c.encode_utf8(&mut bytes).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Longest title part of a meeting note's file name, in bytes: with the date, a number and
/// `.md` it stays well inside the 255 of every file system.
const MAX_TITLE_BYTES: usize = 120;

/// `YYYY-MM-DD Title` for the file of a meeting note, usable on Linux and Windows. The date in
/// front also keeps Windows' reserved names and hidden names away.
pub fn meeting_stem(date: &str, title: &str) -> String {
    let safe: String = one_line(title).chars().map(|c| if "\\/:*?\"<>|#^[]".contains(c) { ' ' } else { c }).collect();
    let safe = one_line(&safe);
    let mut end = safe.len().min(MAX_TITLE_BYTES);
    while !safe.is_char_boundary(end) {
        end -= 1;
    }
    let name = safe[..end].trim_matches([' ', '.']);
    format!("{date} {}", if name.is_empty() { "Meeting" } else { name })
}

/// Length of a text as CodeMirror counts positions.
pub fn editor_len(text: &str) -> usize {
    text.replace("\r\n", "\n").encode_utf16().count()
}

/// The line (or lines) a capture adds: `- HH:MM text`, further lines indented under it.
/// `None` when there is nothing to add.
pub fn capture_line(time: &str, text: &str) -> Option<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let clean: String = text.chars().filter(|c| *c == '\n' || *c == '\t' || !c.is_control()).collect();
    let mut lines = clean.trim().lines();
    let mut out = format!("- {time} {}", lines.next()?.trim_end());
    for l in lines {
        out.push('\n');
        if !l.trim().is_empty() {
            out.push_str("  ");
            out.push_str(l.trim_end());
        }
    }
    Some(out)
}

/// `content` with `line` added at the end. Keeps CRLF line endings, and a file without a final
/// newline stays without one.
pub fn append_line(content: &str, line: &str) -> String {
    let eol = if content.contains("\r\n") { "\r\n" } else { "\n" };
    let line = line.replace('\n', eol);
    if content.is_empty() {
        format!("{line}{eol}")
    } else if content.ends_with('\n') {
        format!("{content}{line}{eol}")
    } else {
        format!("{content}{eol}{line}")
    }
}

/// True when every line of `block` is a captured line or belongs to one.
fn is_captured(block: &str) -> bool {
    let starts = |l: &str| {
        let b = l.as_bytes();
        b.len() > 8 && l.starts_with("- ") && b[4] == b':' && b[7] == b' ' && [2, 3, 5, 6].iter().all(|&i| b[i].is_ascii_digit())
    };
    let mut lines = block.trim_end_matches('\n').split('\n');
    lines.next().is_some_and(starts) && lines.all(|l| l.is_empty() || l.starts_with("  ") || starts(l))
}

/// How often the whole lines of `block` occur in `text`.
pub fn count_lines(text: &str, block: &str) -> usize {
    let norm = |s: &str| format!("\n{}\n", s.replace("\r\n", "\n"));
    let (text, block) = (norm(text), norm(block));
    (0..text.len()).filter(|&i| text.as_bytes()[i..].starts_with(block.as_bytes())).count()
}

/// An editor started from `base` and now holds `mine`; the file holds `theirs`. When all that
/// happened to the file is that captured lines were added at its end, the editor's text with
/// those lines added too; else `None` (the user is asked as usual). Line breaks come out as
/// `\n`, as the editor counts them.
pub fn merge_capture(base: &str, theirs: &str, mine: &str) -> Option<String> {
    let norm = |s: &str| s.replace("\r\n", "\n");
    let (base, theirs, mine) = (norm(base), norm(theirs), norm(mine));
    let mut added = theirs.strip_prefix(&base)?;
    if !base.is_empty() && !base.ends_with('\n') {
        added = added.strip_prefix('\n')?;
    }
    let block = added.trim_end_matches('\n');
    if !is_captured(block) {
        return None;
    }
    // Already there (a co-editor added it first).
    if count_lines(&mine, block) > count_lines(&base, block) {
        return Some(mine);
    }
    let mut out = mine;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(block);
    if added.ends_with('\n') {
        out.push('\n');
    }
    Some(out)
}

// ------------------------------------------------------------------ IPC

/// A note that was opened or created for the user.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct NoteRef {
    pub root: u32,
    pub path: String,
    /// Where the template's `{{cursor}}` was, when the note has just been made from one.
    pub cursor: Option<usize>,
}

/// A template file of the templates folder.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Template {
    pub path: String,
    pub name: String,
}

/// A template with its variables filled in, to insert into an open note.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Expanded {
    pub text: String,
    pub cursor: Option<usize>,
}

/// What happened to captured lines: `path` when one was added, `error` when one is waiting.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct CaptureNotice {
    pub root: u32,
    pub path: String,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> Stamp {
        Stamp { year: 2026, month: 3, day: 5, hour: 9, minute: 7, weekday: 3 }
    }

    #[test]
    fn date_formats() {
        let f = |s| format_date(s, &at());
        assert_eq!(f("YYYY-MM-DD").unwrap(), "2026-03-05");
        assert_eq!(f("DD.MM.YY ddd").unwrap(), "05.03.26 Thu");
        assert_eq!(f("YYYY/MMMM/DD (dddd)").unwrap(), "2026/March/05 (Thursday)");
        assert_eq!(f("MMM DD, YYYY").unwrap(), "Mar 05, 2026");
        assert_eq!(at().date(), "2026-03-05");
        assert_eq!(at().time(), "09:07");
    }

    #[test]
    fn date_formats_stay_inside_the_folder() {
        for bad in ["", "../YYYY", "YYYY/../DD", "/YYYY", "YYYY/", "a", "YYYY:MM", "YYYY\\MM", ".YYYY", "DD.", "D", "Y", " DD", "YYYY*", "é"] {
            assert!(format_date(bad, &at()).is_err(), "{bad:?}");
        }
        for bad in ["CON", "a/nul.md", "com1", "a//b", ".git"] {
            assert!(check_rel(bad, "x").is_err(), "{bad}");
        }
        for good in ["Daily", "Journal/2026", "Entwürfe", "Inbox.md", "console"] {
            assert!(check_rel(good, "x").is_ok(), "{good}");
        }
    }

    #[test]
    fn template_variables() {
        let v = Vars { date: "2026-03-05", time: "09:07", title: "Ünï 😀", meeting: None };
        let (text, cursor) = expand("# {{title}}\r\n{{date}} {{time}}\r\n{{nope}} {{ date }} {x} {{\n- {{cursor}}!{{cursor}}", &v);
        assert_eq!(text, "# Ünï 😀\r\n2026-03-05 09:07\r\n{{nope}} {{ date }} {x} {{\n- !");
        // The emoji counts twice and CRLF once, as in the editor.
        assert_eq!(cursor, Some(editor_len("# Ünï 😀\n2026-03-05 09:07\n{{nope}} {{ date }} {x} {{\n- ")));
        assert_eq!(editor_len("😀\r\n"), 3);
        assert_eq!(expand("", &v), (String::new(), None));
        assert_eq!(expand("{{cursor}}", &v), (String::new(), Some(0)));
        assert_eq!(expand("{{{date}}}", &v).0, "{2026-03-05}");
        // A title that looks like a variable is not expanded again.
        let v = Vars { date: "d", time: "t", title: "{{date}}", meeting: None };
        assert_eq!(expand("{{title}}", &v).0, "{{date}}");
        // Outside a meeting note nothing is escaped and the meeting names are text.
        let v = Vars { date: "d", time: "t", title: "a [b] <c>", meeting: None };
        let same = "---\nt: {{title}}\n---\n{{title}} {{start}} {{end}} {{location}} {{attendees}} {{event_link}}";
        assert_eq!(expand(same, &v).0, "---\nt: a [b] <c>\n---\na [b] <c> {{start}} {{end}} {{location}} {{attendees}} {{event_link}}");
    }

    #[test]
    fn meeting_file_names() {
        let long = "é".repeat(200);
        for (title, name) in [
            ("Team sync", "Team sync"),
            ("a/b\\c:d*e?f\"g<h>i|j", "a b c d e f g h i j"),
            ("../../etc/passwd", "etc passwd"),
            ("  .hidden.  ", "hidden"),
            ("line\r\nbreak\ttab\u{7}\u{202e}x", "line break tab x"),
            ("CON", "CON"),
            ("#tag [x] ^y", "tag x y"),
            ("", "Meeting"),
            (" .. ", "Meeting"),
            ("???", "Meeting"),
            (long.as_str(), &long[..120]),
            ("Ünï 😀", "Ünï 😀"),
        ] {
            let got = meeting_stem("2026-12-22", title);
            assert_eq!(got, format!("2026-12-22 {name}"), "{title:?}");
            assert!(check_rel(&format!("Meetings/{got}.md"), "x").is_ok(), "{got:?}");
            assert!(got.len() + " 999.md".len() < 255);
        }
        // Cut at a character, and no dot or space is left at the end.
        let got = meeting_stem("2026-12-22", &format!("{}. tail", "a".repeat(119)));
        assert_eq!(got, format!("2026-12-22 {}", "a".repeat(119)));
    }

    #[test]
    fn front_matter_values_stay_values() {
        let title = "x\"'\\: #y [z]\n---\nevil: true";
        let meeting = Meeting { start: "2026-03-05 09:00", end: "2026-03-05 10:00", location: title, attendees: title, link: "" };
        let v = Vars { date: "d", time: "t", title, meeting: Some(&meeting) };
        let template = "---\na: {{title}}\nb: \"{{title}}\"\nc: '{{title}}'\nd: Meet {{title}} now\ne: [{{location}}, two]\nf:\n  - {{attendees}}\ng: {{start}}\nh: \"say \\\" {{title}}\"\n---\n";
        let (text, _) = expand(template, &v);
        let flat = one_line(title);
        let quoted = yaml_string(title);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), template.lines().count(), "{text}");
        assert_eq!(lines[1], format!("a: {quoted}"));
        assert_eq!(lines[2], format!("b: {quoted}"));
        assert_eq!(lines[3], format!("c: '{}'", flat.replace('\'', "''")));
        assert_eq!(lines[4], "d: Meet x y z --- evil true now");
        assert_eq!(lines[5], format!("e: [{quoted}, two]"));
        assert_eq!(lines[7], format!("  - {quoted}"));
        assert_eq!(lines[8], "g: 2026-03-05 09:00");
    }

    #[test]
    fn capture_lines() {
        assert_eq!(capture_line("09:07", "  buy milk  ").unwrap(), "- 09:07 buy milk");
        assert_eq!(capture_line("09:07", "one\r\ntwo\n\nthree\u{7}").unwrap(), "- 09:07 one\n  two\n\n  three");
        assert_eq!(capture_line("09:07", " \n\t "), None);
    }

    #[test]
    fn appending_keeps_the_file_style() {
        assert_eq!(append_line("", "- a"), "- a\n");
        assert_eq!(append_line("x\n", "- a"), "x\n- a\n");
        assert_eq!(append_line("x", "- a"), "x\n- a");
        assert_eq!(append_line("x\r\ny\r\n", "- a\n  b"), "x\r\ny\r\n- a\r\n  b\r\n");
        assert_eq!(append_line("x\r\ny", "- a"), "x\r\ny\r\n- a");
    }

    #[test]
    fn a_captured_line_and_typed_text_both_survive() {
        let line = "- 09:07 milk";
        // Typed at the end, in the middle, or everything deleted; with and without a final newline.
        for base in ["# Day\n", "# Day", "", "# Day\r\n"] {
            let theirs = append_line(base, line);
            for mine in ["# Day\ntyped", "typed\n# Day\n", "", "# Day"] {
                let merged = merge_capture(base, &theirs, mine).unwrap();
                assert!(merged.contains(line), "{base:?} {mine:?} {merged:?}");
                assert!(merged.starts_with(&mine.replace("\r\n", "\n")), "{base:?} {mine:?} {merged:?}");
                assert_eq!(merged.matches(line).count(), 1);
            }
        }
        assert_eq!(merge_capture("a\n", "a\n- 09:07 milk\n", "a\nb").unwrap(), "a\nb\n- 09:07 milk\n");
        // Two captures since the editor read the file.
        let two = append_line(&append_line("a\n", line), "- 09:08 eggs\n  brown");
        assert_eq!(merge_capture("a\n", &two, "b\n").unwrap(), "b\n- 09:07 milk\n- 09:08 eggs\n  brown\n");
    }

    #[test]
    fn a_line_that_is_already_there_is_not_added_twice() {
        let line = "- 09:07 milk";
        let theirs = append_line("a\n", line);
        assert_eq!(merge_capture("a\n", &theirs, "a\nx\n- 09:07 milk\n").unwrap(), "a\nx\n- 09:07 milk\n");
        // The same text captured again: the editor's base already has one.
        let again = append_line(&theirs, line);
        assert_eq!(merge_capture(&theirs, &again, &theirs).unwrap(), again);
        // A longer line that begins the same is not that line.
        assert!(merge_capture("a\n", &theirs, "a\n- 09:07 milkshake\n").unwrap().ends_with("milkshake\n- 09:07 milk\n"));
    }

    #[test]
    fn other_changes_are_left_to_the_user() {
        for theirs in ["a\n", "b\n- 09:07 x\n", "a\nplain line\n", "a\n- 09:07 x\nplain\n", "", "a"] {
            assert_eq!(merge_capture("a\n", theirs, "mine"), None, "{theirs:?}");
        }
        // The last line itself was made longer.
        assert_eq!(merge_capture("a", "a- 09:07 x", "mine"), None);
    }
}
