//! What AI clients changed, for the user to look at (Settings > AI access).
//!
//! One JSON object per line in the app's data folder, appended under a lock, because several
//! processes write. A damaged line is skipped, the others stay. Only the tool, the library and
//! paths are kept: never contents, texts, titles or error messages (those can quote a call).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use notedeck_types::McpActivity;
use serde_json::Value;
use tauri::State;

use super::{defs, Ctx, Part, Reply, R};
use crate::state::AppState;
use crate::{db, fsutil};

const FILE: &str = "mcp-activity.jsonl";
const LOCK: &str = "mcp-activity.lock";
const MAX_ENTRIES: usize = 1000;
/// Lines the file may run over before it is cut, so that not every call rewrites it.
const SLACK: usize = 100;
/// More than the entries can take; of a larger (damaged) file only the end is read.
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CLIENT: usize = 60;
const MAX_PATH: usize = 300;

/// A client chooses its own words: no control or direction characters, and not too many.
fn clean(text: &str, max: usize) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}');
    text.chars().filter(|c| !hidden(*c)).take(max).collect::<String>().trim().to_string()
}

/// Why a call failed, from a fixed list.
fn reason(message: &str) -> &'static str {
    const KNOWN: &[(&str, &str)] = &[
        ("Wrong arguments", "Wrong arguments"),
        ("has changed since", "The file had changed since it was read"),
        ("unsaved changes", "The file has unsaved changes"),
        ("reading only", "The library is open for reading only"),
        ("switched off", "Switched off in the settings"),
        ("calendar is closed", "Switched off in the settings"),
        ("not open", "Not open to AI clients"),
        ("no open library", "Not open to AI clients"),
        ("has guests", "The event has guests"),
        ("organises", "Somebody else organises the event"),
        ("is not connected", "Google Calendar is not connected"),
        ("has to be open", "NoteDeck was not open"),
        ("already exists", "Something with that name exists"),
        ("There is no ", "Not found"),
        ("not there", "Not found"),
    ];
    KNOWN.iter().find(|(mark, _)| message.contains(mark)).map_or("It could not be done", |(_, why)| why)
}

/// What is known of a call before it runs.
pub(super) struct Note(McpActivity);

impl Note {
    pub fn of(ctx: &Ctx, tool: &str, args: &Value) -> Note {
        let task = &args["ref"];
        let text = |keys: &[&str]| keys.iter().find_map(|k| args[*k].as_str()).or_else(|| task[keys[0]].as_str()).map_or_else(String::new, |p| clean(p, MAX_PATH));
        let wanted = [&args["library"], &task["root"]].into_iter().find(|v| !v.is_null());
        Note(McpActivity {
            time: db::now(),
            client: clean(&ctx.client, MAX_CLIENT),
            tool: tool.to_string(),
            library: wanted.and_then(|v| library_name(ctx, v)).unwrap_or_default(),
            path: text(&["path"]),
            new_path: text(&["new_path", "to_path", "pdf_path"]),
            to_library: library_name(ctx, &args["to_library"]).unwrap_or_default(),
            ..McpActivity::default()
        })
    }

    /// Record how it ended. A failure to record never touches the call.
    pub fn done(self, ctx: &Ctx, reply: &Reply) {
        let mut entry = self.0;
        entry.ok = !reply.error;
        let text = match reply.parts.first() {
            Some(Part::Text(t)) => t.as_str(),
            _ => "",
        };
        if reply.error {
            entry.error = reason(text).to_string();
        } else if let Ok(answer) = serde_json::from_str::<Value>(text) {
            // What the call left out, the answer says: the daily note, the only open library.
            if entry.library.is_empty() {
                entry.library = library_name(ctx, &answer["library"]).unwrap_or_default();
            }
            if entry.path.is_empty() {
                entry.path = answer["path"].as_str().map_or_else(String::new, |p| clean(p, MAX_PATH));
            }
        }
        // The name of a meeting note holds the event's title.
        if entry.tool == "meeting_note" {
            entry.path.clear();
        }
        if let Err(e) = record(ctx.state.data_dir(), &entry) {
            eprintln!("mcp activity: {e}");
        }
    }
}

/// The name of a library given by number or name.
fn library_name(ctx: &Ctx, v: &Value) -> Option<String> {
    let text = v.as_str().map(str::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))?;
    let roots = &ctx.config.roots;
    let root = roots.iter().find(|r| r.id.to_string() == text).or_else(|| roots.iter().find(|r| r.name.eq_ignore_ascii_case(&text)))?;
    Some(root.name.clone())
}

/// Held while the file is changed. Gives up rather than let a call hang.
fn locked(dir: &Path) -> R<File> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(LOCK)).map_err(|e| e.to_string())?;
    for _ in 0..200 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            Err(fs::TryLockError::Error(e)) => return Err(e.to_string()),
        }
    }
    Err("the list is locked".into())
}

/// The end of the file.
fn tail(file: &Path) -> R<Vec<u8>> {
    let mut f = match File::open(file) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    f.seek(SeekFrom::Start(size.saturating_sub(MAX_BYTES))).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    f.take(MAX_BYTES).read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn lines(bytes: &[u8]) -> impl DoubleEndedIterator<Item = &[u8]> {
    bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty())
}

fn parsed(line: &[u8]) -> Option<McpActivity> {
    serde_json::from_slice::<McpActivity>(line).ok().filter(|a| !a.tool.is_empty())
}

fn record(dir: &Path, entry: &McpActivity) -> R<()> {
    let _lock = locked(dir)?;
    let file: PathBuf = dir.join(FILE);
    let old = tail(&file)?;
    let mut line = serde_json::to_vec(entry).map_err(|e| e.to_string())?;
    line.push(b'\n');
    if lines(&old).count() >= MAX_ENTRIES + SLACK {
        let mut kept: Vec<&[u8]> = lines(&old).rev().filter(|l| parsed(l).is_some()).take(MAX_ENTRIES - 1).collect();
        kept.reverse();
        let mut all = Vec::new();
        for l in kept {
            all.extend_from_slice(l);
            all.push(b'\n');
        }
        all.extend(line);
        return fsutil::atomic_write(&file, &all);
    }
    // A line that was cut off must not take the new one with it.
    if old.last().is_some_and(|b| *b != b'\n') {
        line.insert(0, b'\n');
    }
    OpenOptions::new().append(true).create(true).open(&file).and_then(|mut f| f.write_all(&line)).map_err(|e| e.to_string())
}

/// Newest first.
fn read(dir: &Path, limit: usize) -> R<Vec<McpActivity>> {
    let bytes = tail(&dir.join(FILE))?;
    Ok(lines(&bytes)
        .rev()
        .filter_map(parsed)
        .take(limit.min(MAX_ENTRIES))
        .map(|mut a| {
            a.title = defs::find(&a.tool).map_or_else(|| a.tool.clone(), |d| d.title.to_string());
            a
        })
        .collect())
}

fn clear(dir: &Path) -> R<()> {
    let _lock = locked(dir)?;
    match fs::remove_file(dir.join(FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

#[tauri::command]
pub fn mcp_activity(state: State<AppState>, limit: usize) -> R<Vec<McpActivity>> {
    read(state.data_dir(), limit)
}

#[tauri::command]
pub fn mcp_activity_clear(state: State<AppState>) -> R<()> {
    clear(state.data_dir())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::fsutil::tests::temp_dir;
    use crate::mcp::tests::Libs;

    fn entry(n: usize) -> McpActivity {
        McpActivity { time: n as i64, tool: "create_file".into(), path: format!("{n}.md"), ok: true, ..McpActivity::default() }
    }

    #[test]
    fn writers_at_once_lose_nothing() {
        let dir = temp_dir("mcp-activity-many");
        std::thread::scope(|s| {
            for t in 0..8 {
                let dir = &dir;
                s.spawn(move || (0..40).for_each(|i| record(dir, &entry(t * 100 + i)).unwrap()));
            }
        });
        let all = read(&dir, 5000).unwrap();
        assert_eq!(all.len(), 320);
        assert_eq!(all.iter().map(|a| a.time).collect::<std::collections::HashSet<_>>().len(), 320);
        assert_eq!(all[0].title, "Create a file");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_newest_are_kept() {
        let dir = temp_dir("mcp-activity-cut");
        let text: String = (0..MAX_ENTRIES + SLACK).map(|n| serde_json::to_string(&entry(n)).unwrap() + "\n").collect();
        fs::write(dir.join(FILE), text).unwrap();
        record(&dir, &entry(5000)).unwrap();
        assert_eq!(lines(&fs::read(dir.join(FILE)).unwrap()).count(), MAX_ENTRIES);
        let all = read(&dir, usize::MAX).unwrap();
        assert_eq!((all.len(), all[0].time, all[1].time, all[999].time), (1000, 5000, 1099, 101));
        assert_eq!(read(&dir, 2).unwrap().len(), 2);
        clear(&dir).unwrap();
        clear(&dir).unwrap();
        assert!(read(&dir, 10).unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_damaged_file_keeps_its_good_entries() {
        let dir = temp_dir("mcp-activity-damaged");
        let good = serde_json::to_string(&entry(1)).unwrap();
        let mut bytes = format!("not json\n{good}\n{{}}\n").into_bytes();
        bytes.extend([0xff, 0, b'\n']);
        bytes.extend(br#"{"time":2,"tool":"cut of"#);
        fs::write(dir.join(FILE), bytes).unwrap();
        record(&dir, &entry(3)).unwrap();
        assert_eq!(read(&dir, 10).unwrap().iter().map(|a| a.time).collect::<Vec<_>>(), [3, 1]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn calls_are_recorded_without_what_they_hold() {
        let l = Libs::new("mcp-activity-calls");
        let name = format!("Evil\u{1b}[31m\nclient\u{202e}{}", "x".repeat(200));
        let call = |tool: &str, args: Value| {
            let ctx = Ctx::new(&l.state, l.unsaved.clone(), None).with_client(&name);
            super::super::call(&ctx, tool, args)
        };
        assert!(!call("create_file", json!({ "library": 1, "path": "a.md", "content": "TOPSECRET one" })).error);
        assert!(!call("read_file", json!({ "library": 1, "path": "a.md" })).error);
        assert!(!call("add_task", json!({ "library": "1", "path": "a.md", "text": "TOPSECRET task" })).error);
        assert!(call("create_file", json!({ "library": 1, "path": "a.md", "content": "TOPSECRET" })).error);
        assert!(call("create_file", json!({ "library": 2, "path": "b.md", "content": "TOPSECRET" })).error);
        // Serde quotes a wrong value, so the message must not be kept.
        assert!(call("write_file", json!({ "library": 1, "path": "a.md", "content": "", "version": "", "TOPSECRET": "TOPSECRET" })).error);
        assert!(call("create_event", json!({ "title": "TOPSECRET", "date": "2027-01-01" })).error);
        let all = read(l.state.data_dir(), 10).unwrap();
        assert_eq!(all.len(), 6, "reading is not recorded: {all:?}");
        assert!(!fs::read_to_string(l.state.data_dir().join(FILE)).unwrap().contains("TOPSECRET"));
        let first = &all[5];
        assert_eq!((first.tool.as_str(), first.library.as_str(), first.path.as_str(), first.ok), ("create_file", "1", "a.md", true));
        assert!(first.client.starts_with("Evil[31mclientxxx") && first.client.chars().count() == MAX_CLIENT, "{:?}", first.client);
        assert_eq!(all[3].error, "Something with that name exists");
        assert_eq!(all[2].error, "The library is open for reading only");
        assert_eq!(all[1].error, "Wrong arguments");
        assert_eq!(all[0].error, "Switched off in the settings");
    }

    #[test]
    fn a_list_that_cannot_be_written_fails_no_call() {
        let l = Libs::new("mcp-activity-broken");
        fs::create_dir_all(l.state.data_dir().join(FILE)).unwrap();
        l.ok("create_file", json!({ "library": 1, "path": "a.md", "content": "x" }));
        assert!(read(l.state.data_dir(), 10).is_err());
    }
}
