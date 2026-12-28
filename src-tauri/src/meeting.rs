//! Meeting notes: a Markdown note in the daily notes library for one calendar event. The note
//! says which event it is for in its front matter,
//!
//! ```yaml
//! google_event: "<calendar id>/<event id>"
//! ```
//!
//! (`%` and `/` inside either id are percent-encoded), so it is found again through the indexed
//! properties wherever it was moved or renamed to. Nothing is written to Google.

use std::sync::Mutex;

use notedeck_types::daily::{self, Meeting, NoteRef, Vars};
use notedeck_types::google::MeetingFound;
use notedeck_types::{Config, Root};

use crate::daily::{create_new, join, library, open, read_template, Libraries};
use crate::state::{safe_join, Db, Loc};
use crate::{db, indexer, remote};

type R<T> = Result<T, String>;

pub const PROPERTY: &str = "google_event";
/// Unrelated notes with the same date and title before NoteDeck gives up.
const MAX_SAME_NAME: u32 = 100;

/// An event as its note needs it. Days and times are local.
#[derive(Debug, Clone, Default)]
pub struct Event {
    pub calendar: String,
    pub id: String,
    pub title: String,
    pub start_day: String,
    /// The last day, for an all-day event.
    pub end_day: String,
    /// Minutes after midnight; `None` for an all-day event.
    pub times: Option<(u32, u32)>,
    pub location: String,
    pub guests: Vec<String>,
    /// An address at Google that was checked, or "".
    pub link: String,
}

/// What `google_event` holds for an event.
pub fn reference(calendar: &str, id: &str) -> String {
    let part = |s: &str| s.replace('%', "%25").replace('/', "%2F");
    format!("{}/{}", part(calendar), part(id))
}

fn links_to(bytes: &[u8], wanted: &str) -> bool {
    let text = String::from_utf8_lossy(bytes);
    indexer::parse_frontmatter(&text).0.iter().any(|p| p.key == PROPERTY && p.value == wanted)
}

/// The note of an event, looked up in the index of every library, the one meeting notes are made
/// in first. A note from another library is named as such: anybody who shares a library can put
/// one there.
pub fn find(config: &Config, libs: &Libraries, indexes: &[(Root, Db)], wanted: &str) -> R<Option<MeetingFound>> {
    let daily = library(config).map(|r| r.id).ok();
    let mut indexes: Vec<&(Root, Db)> = indexes.iter().collect();
    indexes.sort_by_key(|(r, _)| Some(r.id) != daily);
    for (root, index) in indexes {
        let paths = {
            let conn = index.lock().unwrap_or_else(|e| e.into_inner());
            db::paths_with_prop(&conn, PROPERTY, wanted).map_err(|e| e.to_string())?
        };
        if paths.is_empty() {
            continue;
        }
        let Ok(loc) = open(libs, root) else { continue };
        for path in paths {
            if !db::is_markdown(&path) {
                continue;
            }
            // The index can be behind: the file itself has to say so. An SSH library that
            // can't be reached is believed, and opening the note then says what is wrong.
            let still = match loc.read_opt(&path) {
                Ok(bytes) => bytes.is_some_and(|b| links_to(&b, wanted)),
                Err(_) => matches!(loc, Loc::Remote(_)),
            };
            if still {
                let other = (Some(root.id) != daily).then(|| root.name.clone());
                return Ok(Some(MeetingFound { note: NoteRef { root: root.id, path, cursor: None }, library: other }));
            }
        }
    }
    Ok(None)
}

fn clock(minutes: u32) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// The front matter of `text` with `google_event` set; also where text was put in (in the
/// editor's units) and how long it is, to move the cursor along.
fn with_reference(text: &str, value: &str) -> (String, usize, usize) {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let line = format!("{PROPERTY}: {}{eol}", daily::yaml_string(value));
    let Some(front) = daily::front_matter(text) else {
        let bom = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
        let block = format!("---{eol}{line}---{eol}");
        let out = format!("{}{block}{}", &text[..bom], &text[bom..]);
        return (out, daily::editor_len(&text[..bom]), daily::editor_len(&block));
    };
    // The template has the property already: its line, and what is indented under it, go.
    let mut out = String::with_capacity(text.len() + line.len());
    out.push_str(&text[..front.open]);
    out.push_str(&line);
    let mut skipping = false;
    for l in text[front.open..front.close].split_inclusive('\n') {
        skipping = l.starts_with(&format!("{PROPERTY}:")) || skipping && l.starts_with([' ', '\t']);
        if !skipping {
            out.push_str(l);
        }
    }
    out.push_str(&text[front.close..]);
    (out, daily::editor_len(&text[..front.open]), daily::editor_len(&line))
}

/// The text of the note, and where the cursor goes.
pub fn render(config: &Config, libs: &Libraries, event: &Event) -> R<(String, Option<usize>)> {
    let title = Some(daily::one_line(&event.title)).filter(|t| !t.is_empty()).unwrap_or_else(|| "Meeting".into());
    let (start, end) = match event.times {
        Some((a, b)) => (format!("{} {}", event.start_day, clock(a)), format!("{} {}", event.end_day, clock(b))),
        None => (event.start_day.clone(), event.end_day.clone()),
    };
    let guests = event.guests.iter().map(|g| daily::one_line(g)).filter(|g| !g.is_empty()).collect::<Vec<_>>();
    let link = daily::link_value(&event.link);
    let wanted = reference(&event.calendar, &event.id);
    let (text, cursor) = if config.meeting_template.is_empty() {
        let when = match event.times {
            Some((a, b)) if event.start_day == event.end_day => format!("{} {} \u{2013} {}", event.start_day, clock(a), clock(b)),
            Some(_) => format!("{start} \u{2013} {end}"),
            None if event.start_day == event.end_day => format!("{start}, all day"),
            None => format!("{start} \u{2013} {end}, all day"),
        };
        let mut text = format!("# {}\n\n- When: {when}\n", daily::markdown_value(&title));
        if !daily::one_line(&event.location).is_empty() {
            text.push_str(&format!("- Where: {}\n", daily::markdown_value(&event.location)));
        }
        if !guests.is_empty() {
            let names: Vec<String> = guests.iter().map(|g| daily::markdown_value(g)).collect();
            text.push_str(&format!("- Guests: {}\n", names.join(", ")));
        }
        if !link.is_empty() {
            text.push_str(&format!("- [Open in Google Calendar]({link})\n"));
        }
        text.push_str("\n## Notes\n\n");
        let cursor = daily::editor_len(&text);
        (text, Some(cursor))
    } else {
        if !db::is_markdown(&config.meeting_template) {
            return Err("The meeting note template has to be a Markdown file. Choose one in Settings \u{203a} Google".into());
        }
        let template = read_template(config, libs, &config.meeting_template)?;
        let attendees = guests.join(", ");
        let meeting = Meeting { start: &start, end: &end, location: &event.location, attendees: &attendees, link: &link };
        let time = event.times.map_or_else(String::new, |(a, _)| clock(a));
        daily::expand(&template, &Vars { date: &event.start_day, time: &time, title: &title, meeting: Some(&meeting) })
    };
    let (text, at, added) = with_reference(&text, &wanted);
    // The link is what makes the note findable, so it has to read back as it was meant.
    if !links_to(text.as_bytes(), &wanted) {
        return Err("The front matter of the meeting note template isn't valid YAML, so the note can't be linked to the event".into());
    }
    Ok((text, cursor.map(|c| if c >= at { c + added } else { c })))
}

/// Put a note that was just made into the index, so that the next look finds it.
fn index_now(loc: &Loc, index: &Db, path: &str) {
    match loc {
        Loc::Local(dir) => {
            if let Ok(abs) = safe_join(dir, path) {
                indexer::index_file(dir, index, &abs);
            }
        }
        Loc::Remote(r) => remote::index_one(r, index, path),
        // Meeting notes are made in folders only.
        Loc::One(..) => {}
    }
}

/// The note of an event: the one there is, or a new one. Never replaces a file.
pub fn create(config: &Config, libs: &Libraries, indexes: &[(Root, Db)], event: &Event) -> R<NoteRef> {
    // One at a time, so that two clicks or two windows make one note. (Another process is
    // covered by the look at a file that has the name already.)
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let wanted = reference(&event.calendar, &event.id);
    if let Some(found) = find(config, libs, indexes, &wanted)?.filter(|f| f.library.is_none()) {
        return Ok(found.note);
    }
    let root = library(config)?;
    let loc = open(libs, root)?;
    let folder = config.meeting_folder.trim_matches('/');
    if !folder.is_empty() {
        daily::check_rel(folder, "The meeting notes folder")?;
    }
    let stem = daily::meeting_stem(&event.start_day, &event.title);
    let (text, cursor) = render(config, libs, event)?;
    for n in 1..=MAX_SAME_NAME {
        let name = if n == 1 { format!("{stem}.md") } else { format!("{stem} {n}.md") };
        daily::check_rel(&name, "The file name")?;
        let path = join(folder, &name);
        let mut there = loc.read_opt(&path)?;
        let mut made = false;
        if there.is_none() {
            made = create_new(&loc, &path, text.as_bytes())?;
            if !made {
                there = loc.read_opt(&path)?;
            }
        }
        if made || there.is_some_and(|b| links_to(&b, &wanted)) {
            if let Some((_, index)) = indexes.iter().find(|(r, _)| r.id == root.id) {
                index_now(&loc, index, &path);
            }
            return Ok(NoteRef { root: root.id, path, cursor: cursor.filter(|_| made) });
        }
    }
    Err(format!("There are too many notes called \u{201c}{stem}\u{201d}"))
}

#[cfg(test)]
mod tests;
