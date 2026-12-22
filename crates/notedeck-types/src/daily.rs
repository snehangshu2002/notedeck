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
}

/// Fill in `{{date}}`, `{{time}}`, `{{title}}` and remove `{{cursor}}`. Anything else stays as
/// text. Also returns where the first `{{cursor}}` was, counted as the editor counts: UTF-16
/// units, with every line break as one.
pub fn expand(template: &str, vars: &Vars) -> (String, Option<usize>) {
    let mut out = String::with_capacity(template.len());
    let mut cursor = None;
    let mut rest = template;
    while let Some(at) = rest.find("{{") {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = [("{{date}}", vars.date), ("{{time}}", vars.time), ("{{title}}", vars.title), ("{{cursor}}", "")];
        match known.iter().find(|(name, _)| rest.starts_with(name)) {
            Some((name, value)) => {
                if *name == "{{cursor}}" && cursor.is_none() {
                    cursor = Some(editor_len(&out));
                }
                out.push_str(value);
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
        let v = Vars { date: "2026-03-05", time: "09:07", title: "Ünï 😀" };
        let (text, cursor) = expand("# {{title}}\r\n{{date}} {{time}}\r\n{{nope}} {{ date }} {x} {{\n- {{cursor}}!{{cursor}}", &v);
        assert_eq!(text, "# Ünï 😀\r\n2026-03-05 09:07\r\n{{nope}} {{ date }} {x} {{\n- !");
        // The emoji counts twice and CRLF once, as in the editor.
        assert_eq!(cursor, Some(editor_len("# Ünï 😀\n2026-03-05 09:07\n{{nope}} {{ date }} {x} {{\n- ")));
        assert_eq!(editor_len("😀\r\n"), 3);
        assert_eq!(expand("", &v), (String::new(), None));
        assert_eq!(expand("{{cursor}}", &v), (String::new(), Some(0)));
        assert_eq!(expand("{{{date}}}", &v).0, "{2026-03-05}");
        // A title that looks like a variable is not expanded again.
        let v = Vars { date: "d", time: "t", title: "{{date}}" };
        assert_eq!(expand("{{title}}", &v).0, "{{date}}");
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
