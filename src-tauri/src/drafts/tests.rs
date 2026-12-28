use std::fs;

use notedeck_types::SheetEdit;

use super::*;
use crate::history::testing::Kept;

const DAY: i64 = 24 * 60 * 60;
const NOW: i64 = 1_700_000_000;

fn draft(root: &str, path: &str, rev: u64, text: &str) -> Draft {
    Draft {
        root: root.into(),
        library: root.into(),
        path: path.into(),
        part: "file".into(),
        window: "main".into(),
        time: NOW,
        rev,
        kind: "text".into(),
        base: String::new(),
        content: DraftContent::Text { text: text.into() },
        loose: false,
    }
}

fn texts(listed: &[Listed]) -> Vec<String> {
    let mut out: Vec<String> = listed
        .iter()
        .filter_map(|l| match &l.draft.as_ref()?.content {
            DraftContent::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// What a later run finds after `write` ran in one that then died.
fn after_crash(dir: &Path, write: impl FnOnce(&Drafts)) -> (Drafts, Vec<Listed>) {
    let first = Drafts::new(dir.to_path_buf());
    write(&first);
    drop(first);
    let next = Drafts::new(dir.to_path_buf());
    let listed = next.list(NOW);
    (next, listed)
}

#[test]
fn write_replace_list_remove() {
    let dir = fsutil::tests::temp_dir("drafts");
    let (d, listed) = after_crash(&dir, |a| {
        a.write(&draft("/a", "n.md", 1, "one"), false).unwrap();
        a.write(&draft("/a", "n.md", 2, "two"), false).unwrap();
        a.write(&draft("/b", "n.md", 3, "other library"), false).unwrap();
        let mut note = draft("/a", "n.md", 4, "note");
        note.part = NOTE.into();
        a.write(&note, false).unwrap();
        a.write(&Draft { window: "tab-1".into(), ..draft("/a", "n.md", 5, "other window") }, false).unwrap();
    });
    assert_eq!(texts(&listed), ["note", "other library", "other window", "two"]);
    for l in &listed {
        d.remove(&l.id).unwrap();
    }
    assert!(d.list(NOW).is_empty());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn clearing_keeps_newer_text_and_ignores_late_writes() {
    let dir = fsutil::tests::temp_dir("drafts-clear");
    let (_d, listed) = after_crash(&dir, |a| {
        a.write(&draft("/a", "kept.md", 5, "newer"), false).unwrap();
        a.clear("main", "/a", "kept.md", "file", 4).unwrap();
        a.write(&draft("/a", "gone.md", 6, "saved"), false).unwrap();
        a.clear("main", "/a", "gone.md", "file", 7).unwrap();
        a.write(&draft("/a", "gone.md", 6, "late"), false).unwrap();
    });
    assert_eq!(texts(&listed), ["newer"]);
}

#[test]
fn a_sealed_draft_survives_later_writes_and_goes_with_a_save() {
    let dir = fsutil::tests::temp_dir("drafts-seal");
    let (_d, listed) = after_crash(&dir, |a| {
        a.write(&draft("/a", "n.md", 1, "typing"), false).unwrap();
        a.write(&draft("/a", "n.md", 2, "trashed"), true).unwrap();
        a.detach("main", "/a", "n.md", Some(NOTE)).unwrap(); // not of this part
        a.detach("main", "/a", "n.md", None).unwrap();
        a.write(&draft("/a", "n.md", 2, "failed flush"), true).unwrap();
        a.write(&draft("/a", "n.md", 3, "new file"), false).unwrap();
        a.clear("main", "/a", "n.md", "file", 4).unwrap();
    });
    assert_eq!(texts(&listed), ["trashed"]);
}

#[test]
fn after_a_rename_a_save_or_discard_removes_the_draft() {
    let dir = fsutil::tests::temp_dir("drafts-rename-clear");
    let (_d, listed) = after_crash(&dir, |a| {
        a.write(&draft("/no-such-library", "old.md", 1, "typed"), false).unwrap();
        a.write(&draft("/no-such-library", "old.md", 2, "failed flush"), true).unwrap();
        a.moved("/no-such-library", "old.md", "/no-such-library", "new.md").unwrap();
        a.write(&draft("/no-such-library", "new.md", 3, "typed more"), false).unwrap();
        a.clear("main", "/no-such-library", "new.md", "file", 4).unwrap();
    });
    assert!(listed.is_empty(), "{:?}", texts(&listed));
}

#[test]
fn a_clear_leaves_what_is_newer_or_of_another_window() {
    let dir = fsutil::tests::temp_dir("drafts-clear-sealed");
    let (_d, listed) = after_crash(&dir, |a| {
        a.write(&draft("/a", "n.md", 9, "sealed later"), true).unwrap();
        a.write(&Draft { window: "tab-1".into(), ..draft("/a", "n.md", 1, "tab") }, true).unwrap();
        a.clear("main", "/a", "n.md", "file", 5).unwrap();
    });
    assert_eq!(texts(&listed), ["sealed later", "tab"]);
}

#[test]
fn a_running_app_keeps_its_drafts_to_itself() {
    let dir = fsutil::tests::temp_dir("drafts-live");
    let running = Drafts::new(dir.clone());
    running.write(&draft("/a", "n.md", 1, "typing"), false).unwrap();
    let second = Drafts::new(dir.clone());
    assert!(second.list(NOW).is_empty());
    let id = format!("{}/x", running.held().own.clone().unwrap());
    assert!(second.remove(&id).is_err());
    drop(running);
    assert_eq!(texts(&second.list(NOW)), ["typing"]);
    // Having taken it over, the second one keeps a third from offering it too.
    assert!(Drafts::new(dir).list(NOW).is_empty());
}

#[test]
fn a_cut_off_write_and_a_damaged_draft() {
    let dir = fsutil::tests::temp_dir("drafts-damaged");
    let first = Drafts::new(dir.clone());
    first.write(&draft("/a", "n.md", 1, "whole"), false).unwrap();
    let folder = dir.join(first.held().own.clone().unwrap());
    fs::write(folder.join(".nd-1-1.tmp"), "half").unwrap();
    fs::write(folder.join("broken.json"), "{\"root\":").unwrap();
    drop(first);
    let next = Drafts::new(dir);
    let listed = next.list(NOW + 100 * DAY);
    assert_eq!(texts(&listed), ["whole"]);
    assert_eq!(listed.iter().filter(|l| l.draft.is_none()).count(), 1);
    // Never removed by age.
    next.list(NOW + 200 * DAY);
    assert!(folder.join("broken.json").exists());
    // The user can discard it.
    let id = next.list(NOW).into_iter().find(|l| l.draft.is_none()).unwrap().id;
    next.remove(&id).unwrap();
    assert!(!folder.join("broken.json").exists());
}

#[cfg(unix)]
#[test]
fn drafts_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = fsutil::tests::temp_dir("drafts-private").join("drafts");
    let d = Drafts::new(dir.clone());
    d.write(&draft("/a", "n.md", 1, "secret"), false).unwrap();
    let folder = dir.join(d.held().own.clone().unwrap());
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&dir), mode(&folder)), (0o700, 0o700));
    for f in files_in(&folder) {
        assert_eq!(mode(&f), 0o600);
    }
}

#[test]
fn old_drafts_go_only_after_they_were_offered() {
    let dir = fsutil::tests::temp_dir("drafts-age");
    let first = Drafts::new(dir.clone());
    first.write(&draft("/a", "n.md", 1, "old"), false).unwrap();
    drop(first);
    let next = Drafts::new(dir);
    assert_eq!(next.list(NOW + 40 * DAY).len(), 1);
    assert!(next.list(NOW + 40 * DAY).is_empty());
}

#[test]
fn drafts_follow_a_rename_and_a_move() {
    let dir = fsutil::tests::temp_dir("drafts-moved");
    let (d, listed) = after_crash(&dir, |a| {
        a.write(&draft("/a", "f/n.md", 1, "in folder"), false).unwrap();
        a.write(&draft("/a", "fx.md", 2, "not in folder"), false).unwrap();
    });
    assert_eq!(listed.len(), 2);
    d.moved("/a", "f", "/b", "g").unwrap();
    let mut paths: Vec<(String, String)> = d.list(NOW).into_iter().filter_map(|l| l.draft).map(|d| (d.root, d.path)).collect();
    paths.sort();
    assert_eq!(paths, [("/a".into(), "fx.md".into()), ("/b".into(), "g/n.md".into())]);
}

struct Lib {
    dir: PathBuf,
    loc: Loc,
    db: Mutex<Connection>,
}

impl Lib {
    fn new() -> Lib {
        let dir = fsutil::tests::temp_dir("drafts-lib");
        let db = Mutex::new(db::open_with_sidecars(&dir, false).unwrap());
        Lib { loc: Loc::Local(dir.clone()), db, dir }
    }

    fn notes(&self) -> Notes<'_> {
        Notes { db: &self.db, meta_root: &self.dir, adjacent: false }
    }

    fn run(&self, kept: &Kept, draft: &Draft, mode: Mode) -> DraftOutcome {
        restore(&self.loc, &kept.next_command(), &self.notes(), 1, draft, mode).unwrap()
    }

    fn file(&self, path: &str) -> String {
        fs::read_to_string(self.dir.join(path)).unwrap()
    }

    /// A draft based on the file as it is now.
    fn draft(&self, path: &str, content: DraftContent) -> Draft {
        let base = fsutil::version(&fs::read(self.dir.join(path)).unwrap());
        Draft { base, content, ..draft(&self.dir.to_string_lossy(), path, 1, "") }
    }
}

fn text(t: &str) -> DraftContent {
    DraftContent::Text { text: t.into() }
}

fn done(path: &str) -> DraftOutcome {
    DraftOutcome::Done { root: 1, path: path.into() }
}

#[test]
fn restore_onto_the_same_version() {
    let lib = Lib::new();
    fs::write(lib.dir.join("n.md"), "disk").unwrap();
    let kept = Kept::new(&lib.dir);
    let d = lib.draft("n.md", text("typed"));
    assert!(!is_stored(&lib.loc, &lib.notes(), &d));
    assert_eq!(lib.run(&kept, &d, Mode::Restore), done("n.md"));
    assert_eq!(lib.file("n.md"), "typed");
    assert!(is_stored(&lib.loc, &lib.notes(), &d));
    let key = library_key(&lib.dir.to_string_lossy()).unwrap();
    assert!(!kept.history.list(&key, "n.md").unwrap().is_empty());
}

#[test]
fn a_changed_file_is_not_overwritten_silently() {
    let lib = Lib::new();
    fs::write(lib.dir.join("n.md"), "disk").unwrap();
    let kept = Kept::new(&lib.dir);
    let d = lib.draft("n.md", text("typed"));
    fs::write(lib.dir.join("n.md"), "theirs").unwrap();
    assert_eq!(lib.run(&kept, &d, Mode::Restore), DraftOutcome::Changed { overwrite: true, copy: true });
    assert_eq!(lib.file("n.md"), "theirs");
    assert_eq!(lib.run(&kept, &d, Mode::Copy), done("n (my copy).md"));
    assert_eq!((lib.file("n.md").as_str(), lib.file("n (my copy).md").as_str()), ("theirs", "typed"));
    assert_eq!(lib.run(&kept, &d, Mode::Anyway), done("n.md"));
    assert_eq!(lib.file("n.md"), "typed");
}

#[test]
fn no_copy_is_offered_beside_a_single_file() {
    let mut lib = Lib::new();
    lib.loc = Loc::One(lib.dir.canonicalize().unwrap(), "n.md".into());
    fs::write(lib.dir.join("n.md"), "disk").unwrap();
    let kept = Kept::new(&lib.dir);
    let d = lib.draft("n.md", text("typed"));
    fs::write(lib.dir.join("n.md"), "theirs").unwrap();
    assert_eq!(lib.run(&kept, &d, Mode::Restore), DraftOutcome::Changed { overwrite: true, copy: false });
    assert_eq!(lib.file("n.md"), "theirs");
    assert_eq!(lib.run(&kept, &d, Mode::Anyway), done("n.md"));
    assert_eq!(lib.file("n.md"), "typed");
}

#[test]
fn a_missing_file_is_created_again() {
    let lib = Lib::new();
    fs::create_dir(lib.dir.join("sub")).unwrap();
    fs::write(lib.dir.join("sub/n.md"), "disk").unwrap();
    let kept = Kept::new(&lib.dir);
    let d = lib.draft("sub/n.md", text("typed"));
    fs::remove_dir_all(lib.dir.join("sub")).unwrap();
    assert_eq!(lib.run(&kept, &d, Mode::Restore), done("sub/n.md"));
    assert_eq!(lib.file("sub/n.md"), "typed");
}

#[test]
fn without_history_nothing_changes() {
    let lib = Lib::new();
    fs::write(lib.dir.join("n.md"), "disk").unwrap();
    let kept = Kept::broken(&lib.dir);
    let d = lib.draft("n.md", text("typed"));
    for mode in [Mode::Restore, Mode::Anyway] {
        assert!(matches!(lib.run(&kept, &d, mode), DraftOutcome::Kept { copy: true, .. }));
        assert_eq!(lib.file("n.md"), "disk");
    }
    assert_eq!(lib.run(&kept, &d, Mode::Copy), done("n (my copy).md"));
    assert_eq!(lib.file("n (my copy).md"), "typed");
}

#[test]
fn sheet_edits_go_only_onto_their_version() {
    let lib = Lib::new();
    fs::write(lib.dir.join("t.csv"), "a,b\n1,2\n").unwrap();
    let kept = Kept::new(&lib.dir);
    let edits = vec![SheetEdit { sheet: "t".into(), r: 1, c: 1, value: "9".into() }];
    let d = lib.draft("t.csv", DraftContent::Sheet { edits });
    assert!(diff(&lib.loc, &lib.notes(), &d).unwrap().iter().any(|l| l.tag == '+' && l.text == "1,9"));
    fs::write(lib.dir.join("t.csv"), "a,b\n5,6\n").unwrap();
    for mode in [Mode::Restore, Mode::Anyway] {
        assert_eq!(lib.run(&kept, &d, mode), DraftOutcome::Changed { overwrite: false, copy: true });
    }
    assert_eq!(lib.run(&kept, &d, Mode::Copy), done("t (my copy).csv"));
    assert_eq!(lib.file("t (my copy).csv").trim(), "a,b\n5,9");
    fs::write(lib.dir.join("t.csv"), "a,b\n1,2\n").unwrap();
    assert_eq!(lib.run(&kept, &d, Mode::Restore), done("t.csv"));
    assert_eq!(lib.file("t.csv").trim(), "a,b\n1,9");
    fs::remove_file(lib.dir.join("t.csv")).unwrap();
    assert!(matches!(lib.run(&kept, &d, Mode::Restore), DraftOutcome::Kept { .. }));
}

#[test]
fn restores_a_notebook() {
    let lib = Lib::new();
    let cell = |src: &str| serde_json::json!({"cell_type": "code", "id": "c1", "source": src, "metadata": {}, "outputs": [], "execution_count": null});
    let book = |src: &str| serde_json::json!({"cells": [cell(src)], "metadata": {}, "nbformat": 4, "nbformat_minor": 5});
    fs::write(lib.dir.join("n.ipynb"), notebook::to_text(&book("old")).unwrap()).unwrap();
    let kept = Kept::new(&lib.dir);
    let d = lib.draft("n.ipynb", DraftContent::Notebook { notebook: book("new") });
    assert_eq!(lib.run(&kept, &d, Mode::Restore), done("n.ipynb"));
    assert_eq!(lib.file("n.ipynb"), notebook::to_text(&book("new")).unwrap());
    assert!(is_stored(&lib.loc, &lib.notes(), &d));
}

#[test]
fn restores_a_companion_note() {
    let lib = Lib::new();
    fs::write(lib.dir.join("n.md"), "file").unwrap();
    db::save_file_note(&mut lib.db.lock().unwrap(), "n.md", "stored").unwrap();
    let kept = Kept::new(&lib.dir);
    let mut d = lib.draft("n.md", text("typed note"));
    d.part = NOTE.into();
    d.base = fsutil::version(b"something older");
    assert_eq!(lib.run(&kept, &d, Mode::Restore), DraftOutcome::Changed { overwrite: true, copy: false });
    assert_eq!(lib.run(&kept, &d, Mode::Anyway), done("n.md"));
    assert_eq!(lib.notes().get("n.md").unwrap(), "typed note");
    assert_eq!(lib.file("n.md"), "file");
    let key = library_key(&lib.dir.to_string_lossy()).unwrap();
    assert_eq!(kept.history.list_note(&key, "n.md").unwrap().len(), 1);
}
