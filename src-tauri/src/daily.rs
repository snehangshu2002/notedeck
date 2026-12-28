//! Daily notes, templates and quick capture on the files: which note, creating it without ever
//! replacing one, and appending a captured line. Works from the config and a library's `Loc`,
//! so `notedeck --capture` can use it without starting the app.

use std::fs;
use std::io::{ErrorKind, Write};
use std::sync::Arc;

use chrono::{Datelike, Local, TimeZone, Timelike};
use notedeck_types::daily::{self, Expanded, NoteRef, Stamp, Template, Vars};
use notedeck_types::{Config, Node, Root, CONFLICT_PREFIX};

use crate::db;
use crate::fsutil;
use crate::history::{History, Keeper, Limits};
use crate::spool::{Entry, Pending};
use crate::state::{safe_join, Loc, ONLY_THIS_FILE};

const TEMPLATE_EXTS: &[&str] = &["md", "markdown", "txt", "html", "htm", "tex"];
const MAX_TEMPLATE_BYTES: usize = 1024 * 1024;

/// How a library is reached: the app knows its SSH connections, `--capture` alone does not.
pub type Libraries<'a> = dyn Fn(&Root) -> Result<Loc, String> + 'a;

/// Local date and time of a moment given in Unix seconds.
pub fn stamp(unix: i64) -> Stamp {
    let t = Local.timestamp_opt(unix, 0).earliest().unwrap_or_else(Local::now);
    Stamp {
        year: t.year(),
        month: t.month(),
        day: t.day(),
        hour: t.hour(),
        minute: t.minute(),
        weekday: t.weekday().num_days_from_monday(),
    }
}

/// The library daily notes, the inbox and (unless set apart) the templates are in.
pub fn library(config: &Config) -> Result<&Root, String> {
    match (config.daily_root, config.roots.as_slice()) {
        (0, [only]) => Ok(only),
        (0, []) => Err("No folder for daily notes: add a folder to NoteDeck first".into()),
        (0, _) => Err("No folder chosen for daily notes. Choose one in Settings \u{203a} Daily notes".into()),
        (id, roots) => roots
            .iter()
            .find(|r| r.id == id)
            .ok_or_else(|| "The folder chosen for daily notes was removed. Choose another in Settings \u{203a} Daily notes".into()),
    }
}

pub fn template_library(config: &Config) -> Result<&Root, String> {
    match config.template_root {
        0 => library(config),
        id => config
            .roots
            .iter()
            .find(|r| r.id == id)
            .ok_or_else(|| "The templates folder was removed. Choose another in Settings \u{203a} Daily notes".into()),
    }
}

/// The library's `Loc`, refusing a folder that isn't there (saving would create it anew).
pub(crate) fn open(libs: &Libraries, root: &Root) -> Result<Loc, String> {
    let loc = libs(root)?;
    if let Loc::Local(dir) = &loc {
        if !dir.is_dir() {
            return Err(format!("The folder is missing: {}", dir.display()));
        }
    }
    Ok(loc)
}

pub(crate) fn join(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

pub fn daily_path(config: &Config, at: &Stamp) -> Result<String, String> {
    let folder = config.daily_folder.trim_matches('/');
    if !folder.is_empty() {
        daily::check_rel(folder, "The daily notes folder")?;
    }
    let name = daily::format_date(&config.daily_format, at)?;
    Ok(join(folder, &format!("{name}.md")))
}

/// The inbox file must be a text file the append understands.
pub fn inbox_path(config: &Config) -> Result<String, String> {
    let path = config.inbox_file.trim_matches('/');
    daily::check_rel(path, "The inbox file")?;
    let lower = path.to_ascii_lowercase();
    if ![".md", ".markdown", ".txt"].iter().any(|e| lower.ends_with(e)) {
        return Err("The inbox file has to be a .md or .txt file".into());
    }
    Ok(path.to_string())
}

/// Create `rel` with `data` unless something is there; never replaces anything, also when two
/// windows or processes try at once. True when this call made it.
pub fn create_new(loc: &Loc, rel: &str, data: &[u8]) -> Result<bool, String> {
    match loc {
        Loc::One(..) => Err(ONLY_THIS_FILE.into()),
        Loc::Remote(r) => {
            if r.exists(rel)? {
                return Ok(false);
            }
            if let Some((parent, _)) = rel.rsplit_once('/') {
                r.mkdir(parent)?;
            }
            match r.create(rel, data) {
                Ok(()) => Ok(true),
                Err(e) => {
                    if r.exists(rel)? {
                        Ok(false)
                    } else {
                        Err(e)
                    }
                }
            }
        }
        Loc::Local(root) => {
            let path = safe_join(root, rel)?;
            if path.exists() {
                return Ok(false);
            }
            let parent = path.parent().ok_or("Invalid path")?;
            fs::create_dir_all(parent).map_err(|e| format!("Cannot create the folder: {e}"))?;
            // Written aside and linked into place, so nobody ever sees half a note.
            let tmp = parent.join(format!(".nd-new-{}-{}.tmp", std::process::id(), uuid::Uuid::new_v4().simple()));
            let written = fs::File::options().write(true).create_new(true).open(&tmp).and_then(|mut f| {
                f.write_all(data)?;
                f.sync_all()
            });
            let linked = written.and_then(|_| fs::hard_link(&tmp, &path));
            let _ = fs::remove_file(&tmp);
            match linked {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
                // No hard links on this file system.
                Err(_) => match fs::File::options().write(true).create_new(true).open(&path) {
                    Ok(mut f) => f.write_all(data).map(|_| true).map_err(|e| e.to_string()),
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
                    Err(e) => Err(e.to_string()),
                },
            }
        }
    }
}

pub(crate) fn read_template(config: &Config, libs: &Libraries, path: &str) -> Result<String, String> {
    let loc = open(libs, template_library(config)?)?;
    let bytes = loc.read_opt(path)?.ok_or_else(|| format!("The template \u{201c}{path}\u{201d} was not found"))?;
    if bytes.len() > MAX_TEMPLATE_BYTES {
        return Err("The template is larger than 1 MB".into());
    }
    String::from_utf8(bytes).map_err(|_| format!("The template \u{201c}{path}\u{201d} isn't UTF-8 text"))
}

fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

/// A template with its variables filled in for a note called `title`.
pub fn expand_template(config: &Config, libs: &Libraries, template: &str, title: &str, at: &Stamp) -> Result<Expanded, String> {
    let text = read_template(config, libs, template)?;
    let (text, cursor) = daily::expand(&text, &Vars { date: &at.date(), time: &at.time(), title, meeting: None });
    Ok(Expanded { text, cursor })
}

/// Today's note (the day of `at`), made from the daily template if it doesn't exist yet.
pub fn ensure_daily(config: &Config, libs: &Libraries, at: &Stamp) -> Result<NoteRef, String> {
    let root = library(config)?;
    let loc = open(libs, root)?;
    let path = daily_path(config, at)?;
    let mut note = NoteRef { root: root.id, path, cursor: None };
    if loc.read_opt(&note.path)?.is_some() {
        return Ok(note);
    }
    let new = match config.daily_template.as_str() {
        "" => Expanded { text: String::new(), cursor: None },
        t => expand_template(config, libs, t, stem(&note.path), at)?,
    };
    if create_new(&loc, &note.path, new.text.as_bytes())? {
        note.cursor = new.cursor;
    }
    Ok(note)
}

/// Make a new note called `name` in `parent` of `root` from a template.
pub fn create_from_template(
    config: &Config,
    libs: &Libraries,
    root: &Root,
    parent: &str,
    name: &str,
    template: &str,
    at: &Stamp,
) -> Result<NoteRef, String> {
    let ext = template.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).filter(|e| TEMPLATE_EXTS.contains(&e.as_str()));
    let ext = ext.ok_or("Not a template file")?;
    let file = if name.to_ascii_lowercase().ends_with(&format!(".{ext}")) { name.to_string() } else { format!("{name}.{ext}") };
    let mut title = stem(&file).to_string();
    if ext.starts_with("htm") {
        title = db::escape_html(&title);
    }
    let new = expand_template(config, libs, template, &title, at)?;
    let loc = open(libs, root)?;
    let path = join(parent, &file);
    if !create_new(&loc, &path, new.text.as_bytes())? {
        return Err(format!("\u{201c}{file}\u{201d} already exists"));
    }
    Ok(NoteRef { root: root.id, path, cursor: new.cursor })
}

fn template_name(rel: &str) -> Option<String> {
    let (stem, ext) = rel.rsplit_once('.')?;
    TEMPLATE_EXTS.contains(&ext.to_ascii_lowercase().as_str()).then(|| stem.to_string())
}

/// The files of the templates folder. A folder that doesn't exist has none.
pub fn list_templates(config: &Config, libs: &Libraries) -> Result<Vec<Template>, String> {
    let folder = config.template_folder.trim_matches('/');
    if folder.is_empty() {
        return Ok(Vec::new());
    }
    daily::check_rel(folder, "The templates folder")?;
    let loc = open(libs, template_library(config)?)?;
    let mut files = Vec::new(); // relative to the folder
    match &loc {
        Loc::One(..) => return Err(ONLY_THIS_FILE.into()),
        Loc::Local(root) => {
            let dir = safe_join(root, folder)?;
            for e in walkdir::WalkDir::new(&dir)
                .max_depth(3)
                .into_iter()
                .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'))
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .take(500)
            {
                if let Some(rel) = e.path().strip_prefix(&dir).ok().and_then(|p| p.to_str()) {
                    files.push(rel.replace(std::path::MAIN_SEPARATOR, "/"));
                }
            }
        }
        Loc::Remote(r) => {
            fn walk(nodes: &[Node], prefix: &str, out: &mut Vec<String>) {
                for n in nodes {
                    match &n.children {
                        Some(c) => walk(c, &format!("{prefix}{}/", n.name), out),
                        None if !n.is_dir => out.push(format!("{prefix}{}", n.name)),
                        None => {}
                    }
                }
            }
            let tree = r.tree()?;
            let mut nodes: &[Node] = &tree;
            for part in folder.split('/') {
                nodes = nodes.iter().find(|n| n.name == part && n.is_dir).and_then(|n| n.children.as_deref()).unwrap_or(&[]);
            }
            walk(nodes, "", &mut files);
        }
    }
    let mut out: Vec<Template> =
        files.into_iter().filter_map(|f| Some(Template { name: template_name(&f)?, path: join(folder, &f) })).collect();
    out.sort_by_key(|t| t.name.to_lowercase());
    Ok(out)
}

/// What appending needs besides the config.
pub struct Appender<'a> {
    pub config: &'a Config,
    pub libs: &'a Libraries<'a>,
    pub history: &'a Arc<History>,
}

impl Appender<'_> {
    /// Append one captured text to today's note or the inbox, saving only over the version that
    /// was read. Returns where it went, and what the user should be told about the history.
    pub fn append(&self, entry: &Entry, mark: &dyn Fn(Pending) -> Result<(), String>) -> Result<(NoteRef, Option<String>), String> {
        if let Some(p) = &entry.pending {
            if self.was_written(p)? {
                return Ok((NoteRef { root: p.root, path: p.path.clone(), cursor: None }, None));
            }
        }
        let at = stamp(entry.time);
        let daily_target = self.config.capture_target != "inbox";
        let root = library(self.config)?;
        let loc = open(self.libs, root)?;
        let path = if daily_target { daily_path(self.config, &at)? } else { inbox_path(self.config)? };
        let note = NoteRef { root: root.id, path, cursor: None };
        let Some(line) = daily::capture_line(&at.time(), &entry.text) else { return Ok((note, None)) };
        let keeper = Keeper::new(self.history, &root.path, Limits::of(self.config), db::now());
        for _ in 0..8 {
            let Some(bytes) = loc.read_opt(&note.path)? else {
                if daily_target {
                    ensure_daily(self.config, self.libs, &at)?;
                } else {
                    create_new(&loc, &note.path, b"")?;
                }
                continue;
            };
            let version = fsutil::version(&bytes);
            let old = fsutil::utf8(bytes)?;
            let new = daily::append_line(&old, &line);
            mark(Pending {
                root: root.id,
                path: note.path.clone(),
                after: fsutil::version(new.as_bytes()),
                line: line.clone(),
                had: daily::count_lines(&old, &line),
            })?;
            match keeper.save_text(&loc, &note.path, &new, Some(&version)) {
                Ok(_) => return Ok((note, keeper.take_notice())),
                Err(e) if e.starts_with(CONFLICT_PREFIX) => {} // it changed meanwhile: read again
                Err(e) => return Err(e),
            }
        }
        Err("The note keeps changing".into())
    }

    /// After a crash: did the save that `p` announced happen?
    fn was_written(&self, p: &Pending) -> Result<bool, String> {
        let root = self.config.roots.iter().find(|r| r.id == p.root);
        let Some(root) = root else { return Ok(false) };
        let Some(bytes) = open(self.libs, root)?.read_opt(&p.path)? else { return Ok(false) };
        Ok(fsutil::version(&bytes) == p.after || daily::count_lines(&String::from_utf8_lossy(&bytes), &p.line) > p.had)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;
    use crate::spool;
    use std::path::{Path, PathBuf};

    pub struct Lib {
        pub dir: PathBuf,
        pub lib: PathBuf,
        pub config: Config,
        pub history: Arc<History>,
    }

    pub fn libs(root: &Root) -> Result<Loc, String> {
        Ok(Loc::Local(PathBuf::from(&root.path)))
    }

    pub fn setup(tag: &str) -> Lib {
        let dir = temp_dir(tag);
        let lib = dir.join("lib");
        fs::create_dir_all(&lib).unwrap();
        let config = Config {
            roots: vec![Root { id: 1, name: "n".into(), path: lib.to_str().unwrap().into() }],
            ..Config::default()
        };
        let history = Arc::new(History::new(dir.join("history")));
        Lib { dir, lib, config, history }
    }

    impl Lib {
        fn run(&self, spool_dir: &Path) -> Vec<Result<String, String>> {
            let app = Appender { config: &self.config, libs: &libs, history: &self.history };
            spool::drain(spool_dir, |_| true, |e, mark| app.append(e, mark))
                .unwrap()
                .into_iter()
                .map(|o| o.result.map(|(n, _)| n.path))
                .collect()
        }

        fn capture(&self, text: &str) -> Result<String, String> {
            let s = self.dir.join("spool");
            spool::add(&s, &Entry { text: text.into(), time: WHEN, pending: None }).unwrap();
            self.run(&s).pop().unwrap()
        }

        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.lib.join(rel)).unwrap()
        }
    }

    const WHEN: i64 = 1_700_000_000;

    fn today() -> String {
        format!("Daily/{}.md", stamp(WHEN).date())
    }

    fn line(text: &str) -> String {
        format!("- {} {text}", stamp(WHEN).time())
    }

    #[test]
    fn captures_go_to_the_daily_note_of_their_day() {
        let l = setup("cap");
        assert_eq!(l.capture("one").unwrap(), today());
        l.capture("two").unwrap();
        assert_eq!(l.read(&today()), format!("{}\n{}\n", line("one"), line("two")));
        assert!(spool::list(&l.dir.join("spool")).is_empty());
        let _ = fs::remove_dir_all(&l.dir); // the history may still be pruning
    }

    #[test]
    fn the_daily_template_is_used_once_and_nothing_is_overwritten() {
        let mut l = setup("tpl");
        fs::create_dir_all(l.lib.join("Templates")).unwrap();
        fs::write(l.lib.join("Templates/day.md"), "# {{title}}\r\n{{cursor}}\r\n").unwrap();
        l.config.daily_template = "Templates/day.md".into();
        let at = stamp(WHEN);
        let note = ensure_daily(&l.config, &libs, &at).unwrap();
        assert_eq!(note.path, today());
        assert_eq!(l.read(&note.path), format!("# {}\r\n\r\n", at.date()));
        assert_eq!(note.cursor, Some(daily::editor_len(&format!("# {}\n", at.date()))));
        fs::write(l.lib.join(&note.path), "mine").unwrap();
        assert_eq!(ensure_daily(&l.config, &libs, &at).unwrap().cursor, None);
        assert_eq!(l.read(&note.path), "mine");
        assert!(!create_new(&libs(&l.config.roots[0]).unwrap(), &note.path, b"x").unwrap());
        // No temporary files are left behind.
        assert_eq!(fs::read_dir(l.lib.join("Daily")).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&l.dir); // the history may still be pruning
    }

    #[test]
    fn creating_at_once_makes_one_whole_note() {
        let l = setup("race");
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let root = l.config.roots[0].clone();
                std::thread::spawn(move || create_new(&libs(&root).unwrap(), "D/x.md", format!("note {i}").as_bytes()).unwrap())
            })
            .collect();
        assert_eq!(threads.into_iter().map(|t| t.join().unwrap()).filter(|made| *made).count(), 1);
        assert!(l.read("D/x.md").starts_with("note "));
        let _ = fs::remove_dir_all(&l.dir); // the history may still be pruning
    }

    #[test]
    fn inbox_keeps_line_endings_and_refuses_what_is_not_text() {
        let mut l = setup("inbox");
        l.config.capture_target = "inbox".into();
        fs::write(l.lib.join("Inbox.md"), "a\r\nb").unwrap();
        l.capture("c").unwrap();
        assert_eq!(l.read("Inbox.md"), format!("a\r\nb\r\n{}", line("c")));
        fs::write(l.lib.join("Inbox.md"), b"caf\xe9").unwrap();
        assert!(l.capture("d").unwrap_err().contains("UTF-8"));
        assert_eq!(fs::read(l.lib.join("Inbox.md")).unwrap(), b"caf\xe9");
        // It waits, and goes in once the file can take it.
        fs::write(l.lib.join("Inbox.md"), "").unwrap();
        assert!(l.run(&l.dir.join("spool"))[0].is_ok());
        assert_eq!(l.read("Inbox.md"), format!("{}\n", line("d")));
        l.config.inbox_file = "../x.md".into();
        assert!(l.capture("e").is_err());
        l.config.inbox_file = "x.html".into();
        assert!(l.capture("e").is_err());
        let _ = fs::remove_dir_all(&l.dir); // the history may still be pruning
    }

    #[test]
    fn a_missing_library_or_no_choice_keeps_the_text() {
        let mut l = setup("missing");
        let s = l.dir.join("spool");
        fs::rename(&l.lib, l.dir.join("away")).unwrap();
        assert!(l.capture("x").unwrap_err().contains("missing"));
        assert!(!l.lib.exists(), "the library folder must not be made anew");
        l.config.roots.push(Root { id: 2, name: "m".into(), path: l.dir.to_str().unwrap().into() });
        assert!(l.run(&s)[0].as_ref().unwrap_err().contains("No folder chosen"));
        l.config.daily_root = 9;
        assert!(l.run(&s)[0].as_ref().unwrap_err().contains("removed"));
        l.config.daily_root = 2;
        assert!(l.run(&s)[0].is_ok());
        assert!(spool::list(&s).is_empty());
        let _ = fs::remove_dir_all(&l.dir); // the history may still be pruning
    }

    #[test]
    fn a_crash_between_save_and_delete_does_not_add_the_line_twice() {
        let l = setup("crash");
        let s = l.dir.join("spool");
        let app = Appender { config: &l.config, libs: &libs, history: &l.history };
        // `saved`: whether the crash came after the save; `edited`: the note was changed since.
        for (saved, edited) in [(true, false), (true, true), (false, false), (false, true)] {
            let _ = fs::remove_file(l.lib.join(today()));
            create_new(&libs(&l.config.roots[0]).unwrap(), &today(), b"start\n").unwrap();
            let name = spool::add(&s, &Entry { text: "x".into(), time: WHEN, pending: None }).unwrap();
            let mut kept = None;
            let _ = spool::drain::<()>(&s, |_| true, |e, mark| {
                app.append(e, mark)?;
                kept = fs::read(s.join(&name)).ok();
                Err("crash".into())
            });
            assert!(kept.is_some_and(|k| String::from_utf8_lossy(&k).contains("pending")));
            if !saved {
                fs::write(l.lib.join(today()), "start\n").unwrap();
            }
            if edited {
                let now = l.read(&today());
                fs::write(l.lib.join(today()), format!("{now}typed\n")).unwrap();
            }
            assert!(l.run(&s)[0].is_ok());
            assert_eq!(l.read(&today()).matches(&line("x")).count(), 1, "{saved} {edited}");
            assert!(spool::list(&s).is_empty());
        }
        let _ = fs::remove_dir_all(&l.dir); // the history may still be pruning
    }

    #[test]
    fn templates_are_listed_and_make_new_notes() {
        let l = setup("list");
        let t = l.lib.join("Templates");
        fs::create_dir_all(t.join("work/.hidden")).unwrap();
        for f in ["Meeting.md", "work/page.html", "work/.hidden/no.md", ".no.md", "picture.png"] {
            fs::write(t.join(f), "<h1>{{title}}</h1>{{cursor}}{{other}}").unwrap();
        }
        let got = list_templates(&l.config, &libs).unwrap();
        let names: Vec<_> = got.iter().map(|t| (t.name.as_str(), t.path.as_str())).collect();
        assert_eq!(names, [("Meeting", "Templates/Meeting.md"), ("work/page", "Templates/work/page.html")]);
        let at = stamp(WHEN);
        let root = &l.config.roots[0];
        let note = create_from_template(&l.config, &libs, root, "Sub", "A & B", "Templates/work/page.html", &at).unwrap();
        assert_eq!(note.path, "Sub/A & B.html");
        assert_eq!(l.read(&note.path), "<h1>A &amp; B</h1>{{other}}");
        assert!(create_from_template(&l.config, &libs, root, "Sub", "A & B", "Templates/work/page.html", &at)
            .unwrap_err()
            .contains("already exists"));
        assert!(create_from_template(&l.config, &libs, root, "..", "x", "Templates/Meeting.md", &at).is_err());
        assert!(create_from_template(&l.config, &libs, root, "", "x", "Templates/../../secret.md", &at).is_err());
        let _ = fs::remove_dir_all(&l.dir); // the history may still be pruning
    }

    #[test]
    fn daily_paths_follow_the_settings() {
        let mut c = Config::default();
        let at = Stamp { year: 2026, month: 3, day: 5, hour: 0, minute: 0, weekday: 3 };
        assert_eq!(daily_path(&c, &at).unwrap(), "Daily/2026-03-05.md");
        c.daily_folder = "".into();
        c.daily_format = "YYYY/MM-DD".into();
        assert_eq!(daily_path(&c, &at).unwrap(), "2026/03-05.md");
        c.daily_folder = "../out".into();
        assert!(daily_path(&c, &at).is_err());
    }
}
