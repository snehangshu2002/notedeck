//! Task lines (`- [ ]`, `- [x]`) of Markdown notes: reading them, keeping them in each
//! library's index, listing them, and changing exactly the line that was asked for.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

use notedeck_types::{
    page,
    add_days, daily::Stamp, day_number, Bucket, CalendarData, Config, DailyNote, Root, Task, TaskChange, TaskFilter, TaskItem,
    TaskList, TaskRef, TASK_LIMIT,
};
use rusqlite::{params, Connection, OptionalExtension};
use tauri::{AppHandle, Manager};

use crate::commands::blocking;
use crate::commands::{keeper, tell_history};
use crate::state::{AppState, Db, Loc};
use crate::{daily, db, fsutil, indexer, markdown, unsaved};

type R<T> = Result<T, String>;

/// Longer notes are not looked at for tasks.
const MAX_BYTES: u64 = 10 * 1024 * 1024;

// ------------------------------------------------------------------ reading lines

/// (start, end without line ending) of every line, splitting where Markdown does.
fn line_spans(text: &str) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let (mut spans, mut start, mut i) = (Vec::new(), 0, 0);
    while i < b.len() {
        if b[i] == b'\n' || b[i] == b'\r' {
            spans.push((start, i));
            i += if b[i] == b'\r' && b.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
            start = i;
        } else {
            i += 1;
        }
    }
    if start < b.len() {
        spans.push((start, b.len()));
    }
    spans
}

/// Where the state character of a task line is, and whether it is ticked.
fn marker(line: &str) -> Option<(usize, bool)> {
    // A BOM is only ever in front of the first line.
    let rest = line.trim_start_matches('\u{feff}').trim_start_matches([' ', '\t', '>']);
    let after = match rest.strip_prefix(['-', '*', '+']) {
        Some(r) => r,
        None => {
            let r = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            if r.len() == rest.len() {
                return None;
            }
            r.strip_prefix(['.', ')'])?
        }
    };
    let boxed = after.trim_start_matches([' ', '\t']);
    if boxed.len() == after.len() {
        return None;
    }
    let inner = boxed.strip_prefix('[')?;
    let checked = match inner.as_bytes().first()? {
        b' ' => false,
        b'x' | b'X' => true,
        _ => return None,
    };
    let tail = inner[1..].strip_prefix(']')?;
    (tail.is_empty() || tail.starts_with([' ', '\t'])).then(|| (line.len() - inner.len(), checked))
}

/// `body` with inline code and HTML comments blanked, byte for byte, so that nothing in them is
/// read as a date.
fn mask(body: &str) -> String {
    let mut out = body.as_bytes().to_vec();
    let mut i = 0;
    while i < out.len() {
        let end = if out[i] == b'`' {
            let ticks = body[i..].bytes().take_while(|&c| c == b'`').count();
            let mut j = i + ticks;
            let mut end = None;
            while j < out.len() {
                let run = body.as_bytes()[j..].iter().take_while(|&&c| c == b'`').count();
                if run == ticks {
                    end = Some(j + run);
                    break;
                }
                j += run.max(1);
            }
            match end {
                Some(e) => e,
                None => {
                    i += ticks;
                    continue;
                }
            }
        } else if body.as_bytes()[i..].starts_with(b"<!--") {
            body[i + 4..].find("-->").map_or(out.len(), |p| i + 4 + p + 3)
        } else {
            i += 1;
            continue;
        };
        out[i..end].fill(b' ');
        i = end;
    }
    String::from_utf8(out).unwrap_or_else(|_| body.to_string())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Due,
    Scheduled,
    Done,
}

/// A date written in a task, such as `📅 2026-01-02` or `due:2026-01-02`.
#[derive(Debug)]
struct Token {
    kind: Kind,
    start: usize,
    date: usize,
}

impl Token {
    fn end(&self) -> usize {
        self.date + 10
    }
}

fn date_shaped(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 10
        && b[..10].iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
        && !b.get(10).is_some_and(|c| c.is_ascii_digit() || *c == b'-')
}

/// The dates in a masked task body, in order. The dates need not be real ones.
fn tokens(masked: &str) -> Vec<Token> {
    let mut found = Vec::new();
    let mut before = None;
    for (start, c) in masked.char_indices() {
        let kind = match c {
            '\u{1f4c5}' => Some((Kind::Due, c.len_utf8())),
            '\u{23f3}' => Some((Kind::Scheduled, c.len_utf8())),
            '\u{2705}' => Some((Kind::Done, c.len_utf8())),
            'd' if masked[start..].starts_with("due:") && before.is_none_or(|p: char| p.is_whitespace() || p == '(' || p == '[') => {
                Some((Kind::Due, 4))
            }
            _ => None,
        };
        before = Some(c);
        let Some((kind, len)) = kind else { continue };
        let mut date = start + len;
        if c != 'd' {
            if masked[date..].starts_with('\u{fe0f}') {
                date += '\u{fe0f}'.len_utf8();
            }
            date = masked.len() - masked[date..].trim_start_matches([' ', '\t']).len();
        }
        if date_shaped(&masked[date..]) {
            found.push(Token { kind, start, date });
        }
    }
    found
}

/// Where the block ids at the end of a line start, at the space before them: a sync id may
/// follow the block's own (` ^abc ^gt-ab12cd`).
fn block_id(line: &str) -> Option<usize> {
    let last = last_id(line)?;
    if block_of(line).is_some_and(page::is_sync_id) {
        if let Some((text, _)) = page::split_block_id(&line[..last]).filter(|(_, own)| !page::is_sync_id(own)) {
            return Some(text.len());
        }
    }
    Some(last)
}

/// Where the last block id (` ^abc`) of a line starts.
fn last_id(line: &str) -> Option<usize> {
    let line = line.trim_end();
    let caret = line.rfind('^')?;
    let id = &line[caret + 1..];
    let ok = !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') && line[..caret].ends_with([' ', '\t']);
    ok.then(|| line[..caret].trim_end().len())
}

/// The last block id of a whole line, without its `^`: the sync's where two are there.
pub fn block_of(line: &str) -> Option<&str> {
    let end = last_id(line)?;
    line[end..].trim().strip_prefix('^')
}

/// A task's text without the backslash of a hard line break after it.
pub fn plain_text(text: &str) -> &str {
    text.strip_suffix('\\').map_or(text, str::trim_end)
}

/// What a task says. A line with nothing but a block ID says nothing.
pub fn text_of(task: &Task) -> &str {
    let text = plain_text(&task.text);
    let only_id = text.strip_prefix('^').is_some_and(|id| task.raw.trim_end().ends_with(&format!("] ^{id}")));
    if only_id { "" } else { text }
}

/// Titles NoteDeck can write into a line and read back unchanged.
pub fn title_problem(title: &str) -> Option<&'static str> {
    if title.is_empty() {
        Some("The task has no text")
    } else if title.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        Some("The title has more than one line")
    } else if title.split_whitespace().collect::<Vec<_>>().join(" ") != title {
        Some("The title has extra spaces")
    } else if title.contains(['\u{1f4c5}', '\u{23f3}', '\u{2705}']) || title.contains("due:") {
        Some("The title contains a date mark, which would be read as a date")
    } else if title.contains("^gt-") || block_id(&format!(" {title}")).is_some() || title.ends_with('\\') {
        Some("The title ends like a block ID")
    } else {
        None
    }
}

/// What follows the checkbox.
fn body(line: &str, state: usize) -> &str {
    line[state + 2..].trim()
}

/// What two tasks must share to be taken for each other: everything but the checkbox state and
/// the done date.
fn identity(line: &str, state: usize) -> String {
    let body = body(line, state);
    let mut out = body.to_string();
    for t in tokens(&mask(body)).iter().rev().filter(|t| t.kind == Kind::Done) {
        out.replace_range(t.start..t.end(), "");
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn read_task(path: &str, number: usize, line: &str) -> Option<Task> {
    let (state, checked) = marker(line)?;
    let body = body(line, state);
    let dates = tokens(&mask(body));
    let date = |kind| {
        dates.iter().filter(|t| t.kind == kind).map(|t| &body[t.date..t.end()]).find(|d| day_number(d).is_some()).map(str::to_string)
    };
    let mut text = body[..block_id(body).unwrap_or(body.len())].to_string();
    let kept = text.len();
    for t in dates.iter().rev().filter(|t| t.end() <= kept) {
        text.replace_range(t.start..t.end(), "");
    }
    let (_, tags) = indexer::extract_markdown_links_and_tags(path, body);
    Some(Task {
        line: number as u32,
        raw: line.trim_start_matches('\u{feff}').to_string(),
        text: text.split_whitespace().collect::<Vec<_>>().join(" "),
        checked,
        due: date(Kind::Due),
        scheduled: date(Kind::Scheduled),
        done: date(Kind::Done),
        tags,
    })
}

/// The tasks of a note, each with how many of them share its identity.
pub fn parse(path: &str, text: &str) -> Vec<(Task, u32)> {
    // Most notes have none: don't parse those a second time.
    if !["[ ]", "[x]", "[X]"].iter().any(|b| text.contains(b)) {
        return Vec::new();
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let spans = line_spans(text);
    let found: Vec<(Task, String)> = markdown::task_lines(text)
        .into_iter()
        .filter_map(|n| {
            let &(start, end) = spans.get(n.checked_sub(1)?)?;
            let line = &text[start..end];
            let task = read_task(path, n, line)?;
            Some((task, identity(line, marker(line)?.0)))
        })
        .collect();
    let mut counts: HashMap<&str, u32> = HashMap::new();
    for (_, id) in &found {
        *counts.entry(id).or_default() += 1;
    }
    let twins: Vec<u32> = found.iter().map(|(_, id)| counts[id.as_str()]).collect();
    found.into_iter().map(|(t, _)| t).zip(twins).collect()
}

// ------------------------------------------------------------------ changing a line

const GONE: &str = "The task's line was changed or removed, so nothing was changed. The list has been loaded again.";
const UNSURE: &str = "The note changed and it is not certain which line is this task, so nothing was changed. Open the note, or try again from the reloaded list.";

/// The line number that `wanted` stands for in `tasks`, read from a file in `version`.
pub(crate) fn find(tasks: &[(Task, u32)], version: &str, wanted: &TaskRef) -> R<u32> {
    if version == wanted.version {
        // The very file the line was read from: its number is exact.
        return tasks.iter().find(|(t, _)| t.line == wanted.line && t.raw == wanted.raw).map(|(t, _)| t.line).ok_or_else(|| GONE.into());
    }
    let Some((state, _)) = marker(&wanted.raw) else { return Err(GONE.into()) };
    let id = identity(&wanted.raw, state);
    let same: Vec<&Task> = tasks
        .iter()
        .map(|(t, _)| t)
        .filter(|t| marker(&t.raw).is_some_and(|(s, _)| identity(&t.raw, s) == id))
        .collect();
    match same[..] {
        // With a twin now or then, one may have taken the other's place.
        [t] if wanted.twins == 1 && t.raw == wanted.raw => Ok(t.line),
        [] => Err(GONE.into()),
        [_] if wanted.twins == 1 => Err(GONE.into()),
        _ => Err(UNSURE.into()),
    }
}

/// The line with the change made. Only the bytes that have to differ do.
fn change_line(line: &str, change: &TaskChange) -> R<String> {
    let (state, checked) = marker(line).ok_or_else(|| GONE.to_string())?;
    let mut out = line.to_string();
    match change {
        TaskChange::Checked(on) => {
            if *on == checked {
                return Err(if checked { "The task is already ticked." } else { "The task is not ticked." }.into());
            }
            out.replace_range(state..state + 1, if *on { "x" } else { " " });
        }
        TaskChange::Due(date) => {
            if date.as_deref().is_some_and(|d| day_number(d).is_none()) {
                return Err("That is not a date. Write it as YYYY-MM-DD.".into());
            }
            let after = state + 2;
            let due: Vec<Token> = tokens(&mask(&line[after..])).into_iter().filter(|t| t.kind == Kind::Due).collect();
            match (&due[..], date) {
                ([], None) => return Err("The task has no due date.".into()),
                ([], Some(date)) => {
                    // Before a block id, a trailing hard break or trailing spaces.
                    let mut at = block_id(line).unwrap_or_else(|| line.trim_end().len());
                    if line[..at].ends_with('\\') {
                        at = line[..at - 1].trim_end().len();
                    }
                    out.insert_str(at, &format!(" \u{1f4c5} {date}"));
                }
                ([t], Some(date)) => out.replace_range(after + t.date..after + t.end(), date),
                ([t], None) => {
                    let (mut start, mut end) = (after + t.start, after + t.end());
                    if line[..start].ends_with(' ') && !line[..start - 1].ends_with(']') {
                        start -= 1;
                    } else if line[end..].starts_with(' ') {
                        end += 1;
                    }
                    out.replace_range(start..end, "");
                }
                _ => return Err("The line has more than one due date. Change it in the note.".into()),
            }
        }
        TaskChange::Title(title) => {
            if let Some(problem) = title_problem(title) {
                return Err(format!("{problem}."));
            }
            let (start, end) = title_span(line, state)?;
            // An empty task gets its text right after the checkbox.
            let pad_before = if line[..start].ends_with(']') { " " } else { "" };
            let pad_after = if line[end..].is_empty() || line[end..].starts_with([' ', '\t']) { "" } else { " " };
            out.replace_range(start..end, &format!("{pad_before}{title}{pad_after}"));
        }
        TaskChange::Link(id) => {
            if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                return Err("That is not a block ID.".into());
            }
            let at = line.trim_end().len();
            if block_id(line).is_some() || line[..at].ends_with('\\') {
                return Err("The line cannot take a block ID.".into());
            }
            out.insert_str(at, &format!(" ^{id}"));
        }
        TaskChange::Relink(old, new) => {
            let start = last_id(line).filter(|_| block_of(line) == Some(old.as_str())).ok_or("The line does not end in that block ID.")?;
            if new.is_empty() || !new.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                return Err("That is not a block ID.".into());
            }
            let at = start + line[start..].find('^').ok_or("The line does not end in that block ID.")? + 1;
            out.replace_range(at..at + old.len(), new);
        }
        TaskChange::Unlink(id) => {
            let start = last_id(line).filter(|_| block_of(line) == Some(id.as_str())).ok_or("The line does not end in that block ID.")?;
            out.replace_range(start..line.trim_end().len(), "");
        }
    }
    Ok(out)
}

/// Where the text of a task is: the one stretch of the line, after the checkbox and before the
/// block id, that is not a date. Refused when dates stand in the middle of the text.
fn title_span(line: &str, state: usize) -> R<(usize, usize)> {
    let after = state + 2;
    let mut end = block_id(line).unwrap_or_else(|| line.trim_end().len()).max(after);
    if line[..end].ends_with('\\') {
        end = line[..end - 1].trim_end().len().max(after);
    }
    let mut gaps = Vec::new();
    let mut from = after;
    for t in tokens(&mask(&line[after..])) {
        let (start, stop) = (after + t.start, after + t.end());
        if stop > end {
            break;
        }
        gaps.push((from, start));
        from = stop;
    }
    gaps.push((from, end));
    let mut with_text = gaps.iter().filter(|&&(a, b)| !line[a..b].trim().is_empty());
    match (with_text.next(), with_text.next()) {
        (Some(&(a, b)), None) => {
            let gap = &line[a..b];
            Ok((a + gap.len() - gap.trim_start().len(), a + gap.trim_end().len()))
        }
        // No text yet: it goes right behind the checkbox.
        (None, _) => Ok((after, after)),
        _ => Err("The task's text is split by its dates, so it is not changed here. Open the note.".into()),
    }
}

/// `text` (in `version`) with `change` made to the task `wanted`.
pub fn apply(text: &str, version: &str, wanted: &TaskRef, change: &TaskChange) -> R<String> {
    let tasks = parse(&wanted.path, text);
    let number = find(&tasks, version, wanted)?;
    let bom = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    let (start, end) = line_spans(&text[bom..]).get(number as usize - 1).map(|&(s, e)| (s + bom, e + bom)).ok_or(GONE)?;
    let line = change_line(&text[start..end], change)?;
    let new = format!("{}{line}{}", &text[..start], &text[end..]);
    // The result must read back as the same tasks, with only the wanted difference.
    let after = parse(&wanted.path, &new);
    let done = after.len() == tasks.len()
        && tasks.iter().zip(&after).all(|((old, _), (t, _))| {
            if old.line != number {
                return old.line == t.line && old.raw == t.raw;
            }
            let (old_id, new_id) = (block_of(&old.raw), block_of(&t.raw));
            let mut expected = old.clone();
            expected.raw = t.raw.clone();
            match change {
                TaskChange::Checked(on) => expected.checked = *on,
                TaskChange::Due(date) => expected.due = date.clone(),
                TaskChange::Title(title) => {
                    expected.text = title.clone();
                    // Tags are part of the text.
                    expected.tags = t.tags.clone();
                }
                TaskChange::Link(_) | TaskChange::Unlink(_) | TaskChange::Relink(..) => {}
            }
            // Where a hard break's backslash ends up is no difference.
            let mut read = t.clone();
            read.text = text_of(t).to_string();
            expected.text = match change {
                TaskChange::Title(title) => title.clone(),
                _ => text_of(old).to_string(),
            };
            let id_right = match change {
                TaskChange::Link(id) => new_id == Some(id.as_str()),
                // The block's own id, stored before the one that goes, stays.
                TaskChange::Unlink(_) => new_id == last_id(&old.raw).and_then(|at| block_of(&old.raw[..at])),
                TaskChange::Relink(_, id) => new_id == Some(id.as_str()),
                _ => new_id == old_id,
            };
            id_right && read == expected
        });
    if !done {
        return Err("This line cannot be changed here without breaking it. Open the note.".into());
    }
    Ok(new)
}

// ------------------------------------------------------------------ the index

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS tasks(
             path TEXT NOT NULL,
             line INTEGER NOT NULL,
             raw TEXT NOT NULL,
             text TEXT NOT NULL,
             checked INTEGER NOT NULL,
             due TEXT,
             scheduled TEXT,
             done TEXT,
             tags TEXT NOT NULL,
             twins INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS tasks_path ON tasks(path);
         -- Every note that was looked at, with or without tasks.
         CREATE TABLE IF NOT EXISTS task_files(path TEXT PRIMARY KEY, version TEXT NOT NULL);",
    )
}

/// Drop the tasks of a file, or of everything under a folder.
pub fn forget(conn: &Connection, path: &str) -> rusqlite::Result<()> {
    let prefix = format!("{path}/");
    let len = prefix.chars().count() as i64;
    for table in ["tasks", "task_files"] {
        conn.execute(&format!("DELETE FROM {table} WHERE path = ?1 OR substr(path, 1, ?2) = ?3"), params![path, len, prefix])?;
    }
    Ok(())
}

/// Tasks follow a renamed or moved file or folder. Call inside the rename's transaction.
pub fn renamed(conn: &Connection, old: &str, new: &str) -> rusqlite::Result<()> {
    if !old.eq_ignore_ascii_case(new) {
        forget(conn, new)?;
    }
    let prefix = format!("{old}/");
    let len = prefix.chars().count() as i64;
    for table in ["tasks", "task_files"] {
        conn.execute(&format!("UPDATE {table} SET path = ?2 WHERE path = ?1"), params![old, new])?;
        conn.execute(
            &format!("UPDATE {table} SET path = ?1 || substr(path, ?2) WHERE substr(path, 1, ?2) = ?3"),
            params![new, len, prefix],
        )?;
    }
    // A note renamed to another kind of file has no tasks any more.
    if !db::is_markdown(new) {
        // Only the file itself: a folder has no rows of its own.
        for table in ["tasks", "task_files"] {
            conn.execute(&format!("DELETE FROM {table} WHERE path = ?1"), params![new])?;
        }
    }
    Ok(())
}

pub fn scanned(conn: &Connection, path: &str) -> bool {
    conn.prepare_cached("SELECT 1 FROM task_files WHERE path = ?1")
        .and_then(|mut q| q.query_row(params![path], |_| Ok(())))
        .optional()
        .ok()
        .flatten()
        .is_some()
}

/// What a note's bytes hold, ready to be stored. Slow enough to run without the database lock.
pub struct Scan {
    version: String,
    tasks: Vec<(Task, u32)>,
}

impl Scan {
    pub fn of(path: &str, bytes: &[u8]) -> Scan {
        let version = fsutil::version(bytes);
        let text = String::from_utf8_lossy(bytes);
        let tasks = std::panic::catch_unwind(|| parse(path, &text)).unwrap_or_default();
        Scan { version, tasks }
    }

    /// `None` when the file can't be read now; it is tried again next time.
    pub fn read(path: &str, abs: &Path) -> Option<Scan> {
        let mut bytes = Vec::new();
        std::fs::File::open(abs).ok()?.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
        Some(if bytes.len() as u64 > MAX_BYTES { Scan { version: String::new(), tasks: Vec::new() } } else { Scan::of(path, &bytes) })
    }

    pub fn store(&self, conn: &Connection, path: &str) -> rusqlite::Result<()> {
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM tasks WHERE path = ?1", params![path])?;
        {
            let mut add = tx.prepare_cached(
                "INSERT INTO tasks(path, line, raw, text, checked, due, scheduled, done, tags, twins)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for (t, twins) in &self.tasks {
                add.execute(params![path, t.line, t.raw, t.text, t.checked, t.due, t.scheduled, t.done, t.tags.join(" "), twins])?;
            }
        }
        tx.execute("INSERT OR REPLACE INTO task_files(path, version) VALUES (?1, ?2)", params![path, self.version])?;
        tx.commit()
    }
}

/// Look at one note for tasks and store what it has.
pub fn index_note(db: &Db, rel: &str, abs: &Path) {
    #[cfg(test)]
    if SKIP.with(|s| s.get()) {
        return;
    }
    if let Some(scan) = Scan::read(rel, abs) {
        let conn = db.lock().unwrap_or_else(|e| e.into_inner());
        let _ = scan.store(&conn, rel);
    }
}

#[cfg(test)]
thread_local! {
    /// For the speed test: index without looking for tasks.
    static SKIP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// ------------------------------------------------------------------ listing

/// Every task of one library's index that passes the SQL `filter`.
fn each(conn: &Connection, root: &Root, editable: bool, filter: &str, args: &[&str], f: &mut dyn FnMut(TaskItem)) -> rusqlite::Result<()> {
    let sql = format!(
        "SELECT t.path, f.version, t.twins, t.line, t.raw, t.text, t.checked, t.due, t.scheduled, t.done, t.tags
         FROM tasks t JOIN task_files f ON f.path = t.path {filter}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(args))?;
    while let Some(r) = rows.next()? {
        f(TaskItem {
            root: root.id,
            library: root.name.clone(),
            path: r.get(0)?,
            version: r.get(1)?,
            twins: r.get(2)?,
            editable,
            linked: false,
            task: Task {
                line: r.get(3)?,
                raw: r.get(4)?,
                text: r.get(5)?,
                checked: r.get(6)?,
                due: r.get(7)?,
                scheduled: r.get(8)?,
                done: r.get(9)?,
                tags: r.get::<_, String>(10)?.split_whitespace().map(str::to_string).collect(),
            },
        });
    }
    Ok(())
}

/// One open library: its entry in the config, its index, and whether its tasks can be changed.
pub struct Source {
    pub root: Root,
    pub db: Db,
    pub editable: bool,
}

fn order(a: &TaskItem, b: &TaskItem) -> std::cmp::Ordering {
    let when = |t: &TaskItem| t.task.due.clone().or_else(|| t.task.scheduled.clone());
    when(a)
        .cmp(&when(b))
        .then_with(|| a.library.cmp(&b.library))
        .then_with(|| a.path.cmp(&b.path))
        .then_with(|| a.task.line.cmp(&b.task.line))
}

/// The tasks of one bucket, the number in each, and what there is to filter by.
pub fn list(sources: &[Source], filter: &TaskFilter) -> R<TaskList> {
    let mut out = TaskList::default();
    let (mut folders, mut tags) = (BTreeSet::new(), BTreeSet::new());
    let mut shown = Vec::new();
    let tag = filter.tag.trim_start_matches('#').to_lowercase();
    let prefix = format!("{}/", filter.folder);
    for s in sources.iter().filter(|s| filter.root.is_none_or(|r| r == s.root.id)) {
        let conn = s.db.lock().unwrap_or_else(|e| e.into_inner());
        each(&conn, &s.root, s.editable, "", &[], &mut |item| {
            for (i, _) in item.path.match_indices('/') {
                folders.insert(item.path[..i].to_string());
            }
            tags.extend(item.task.tags.iter().cloned());
            let in_folder = filter.folder.is_empty() || item.path.starts_with(&prefix);
            let tagged = tag.is_empty()
                || item.task.tags.iter().any(|t| {
                    let t = t.to_lowercase();
                    t == tag || t.strip_prefix(&tag).is_some_and(|rest| rest.starts_with('/'))
                });
            if !in_folder || !tagged {
                return;
            }
            let bucket = Bucket::of(&item.task, &filter.today);
            out.counts[bucket as usize] += 1;
            if bucket == filter.bucket {
                shown.push(item);
            }
        })
        .map_err(|e| e.to_string())?;
    }
    if filter.bucket == Bucket::Done {
        // Latest first.
        shown.sort_by(|a, b| b.task.done.cmp(&a.task.done).then_with(|| order(a, b)));
    } else {
        shown.sort_by(order);
    }
    shown.truncate(TASK_LIMIT);
    out.tasks = shown;
    out.folders = folders.into_iter().collect();
    out.tags = tags.into_iter().collect();
    Ok(out)
}

/// Where the daily note of a date is in the library `root`, by the daily note settings. As long as
/// no library is chosen for them, any library can have them.
pub fn daily_note(config: &Config, root: u32, date: &str) -> Option<String> {
    if daily::library(config).is_ok_and(|chosen| chosen.id != root) {
        return None;
    }
    daily::daily_path(config, &Stamp::of_date(date)?).ok()
}

/// Tasks due from `from` to `to`, and the daily notes of those days.
pub fn calendar(sources: &[Source], config: &Config, from: &str, to: &str) -> R<CalendarData> {
    let (Some(first), Some(last)) = (day_number(from), day_number(to)) else { return Err("Invalid dates".into()) };
    let mut out = CalendarData::default();
    for s in sources {
        let conn = s.db.lock().unwrap_or_else(|e| e.into_inner());
        each(&conn, &s.root, s.editable, "WHERE t.due BETWEEN ?1 AND ?2", &[from, to], &mut |item| out.tasks.push(item))
            .map_err(|e| e.to_string())?;
        let mut has = conn.prepare("SELECT 1 FROM files WHERE path = ?1").map_err(|e| e.to_string())?;
        for day in 0..=(last - first).clamp(-1, 62) {
            let date = add_days(from, day);
            let Some(path) = daily_note(config, s.root.id, &date) else { continue };
            if has.exists(params![path]).map_err(|e| e.to_string())? {
                out.daily.push(DailyNote { root: s.root.id, library: s.root.name.clone(), path, date });
            }
        }
    }
    out.tasks.sort_by(order);
    out.left_out = out.tasks.len().saturating_sub(TASK_LIMIT);
    out.tasks.truncate(TASK_LIMIT);
    Ok(out)
}

// ------------------------------------------------------------------ commands

pub(crate) fn sources(state: &AppState) -> Vec<Source> {
    state
        .roots()
        .into_iter()
        .filter_map(|root| {
            // A library that is not there at the moment is left out.
            let db = state.db(root.id).ok()?;
            let editable = !state.is_remote(root.id);
            Some(Source { root, db, editable })
        })
        .collect()
}

#[tauri::command]
pub async fn tasks_list(app: AppHandle, filter: TaskFilter) -> R<TaskList> {
    blocking(move || {
        let mut out = list(&sources(&app.state::<AppState>()), &filter)?;
        crate::google::commands::mark_linked(&app, out.tasks.iter_mut());
        Ok(out)
    })
    .await
}

#[tauri::command]
pub async fn tasks_calendar(app: AppHandle, from: String, to: String) -> R<CalendarData> {
    blocking(move || {
        let state = app.state::<AppState>();
        let config = state.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut out = calendar(&sources(&state), &config, &from, &to)?;
        crate::google::commands::mark_linked(&app, out.tasks.iter_mut());
        Ok(out)
    })
    .await
}

/// Read the note again, change the one line, save it over exactly what was read, and bring the
/// note's tasks up to date whether or not that worked.
pub fn edit(loc: &Loc, keeper: &crate::history::Keeper, db: &Db, wanted: &TaskRef, change: &TaskChange) -> R<()> {
    // One change at a time: the save checks the version and then renames, so two changes made
    // together would both pass and one would be lost.
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let path = &wanted.path;
    if !db::is_markdown(path) {
        return Err(GONE.into());
    }
    let bytes = loc.read(path)?;
    let version = fsutil::version(&bytes);
    let saved = std::str::from_utf8(&bytes)
        .map_err(|_| "The note is not UTF-8 text, so it is not changed here.".to_string())
        .and_then(|text| apply(text, &version, wanted, change))
        .and_then(|new| {
            keeper
                .save(loc, path, new.as_bytes(), Some(&version))
                .map(|_| new.into_bytes())
                .map_err(|e| {
                    if e.starts_with(notedeck_types::CONFLICT_PREFIX) {
                        "The note changed while it was being saved, so nothing was changed. Try again.".into()
                    } else {
                        format!("Cannot save the note: {e}")
                    }
                })
        });
    let scan = Scan::of(path, saved.as_ref().map_or(&bytes[..], |new| &new[..]));
    let _ = scan.store(&db.lock().unwrap_or_else(|e| e.into_inner()), path);
    saved.map(|_| ())
}

#[tauri::command]
pub async fn task_edit(app: AppHandle, task: TaskRef, change: TaskChange) -> R<()> {
    let state = app.state::<AppState>();
    // Block ids belong to Google sync, which records them.
    if matches!(change, TaskChange::Link(_) | TaskChange::Unlink(_) | TaskChange::Relink(..)) {
        return Err("A task's block ID is not changed here.".into());
    }
    if state.is_remote(task.root) {
        return Err("Tasks of SSH libraries can't be changed from here, because someone may be editing the note. Open the note to change it.".into());
    }
    if unsaved::on_disk(&state, task.root, &task.path).is_some_and(|p| unsaved::paths(&app).contains(&p)) {
        return Err("The note has unsaved changes in another window. Save it there first.".into());
    }
    let loc = state.loc(task.root)?;
    let db = state.db(task.root)?;
    let keeper = keeper(&state, task.root)?;
    let handle = app.clone();
    blocking(move || {
        let done = edit(&loc, &keeper, &db, &task, &change);
        tell_history(&handle, &keeper);
        done
    })
    .await
}

#[cfg(test)]
mod tests;
