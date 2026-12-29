use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::fsutil::tests::temp_dir;
use crate::history::testing::Kept;

const T: &str = "- [ ] ";

fn lines(text: &str) -> Vec<u32> {
    parse("n.md", text).iter().map(|(t, _)| t.line).collect()
}

fn one(line: &str) -> Task {
    let found = parse("n.md", line);
    assert_eq!(found.len(), 1, "{line:?}");
    found[0].0.clone()
}

#[test]
fn finds_tasks_where_markdown_has_them() {
    let text = "- [ ] a\n* [x] b\n+ [X] c\n1. [ ] d\n2) [ ] e\n  - [ ] nested\n> - [ ] quoted\n> [!note]\n> - [ ] callout\n";
    assert_eq!(lines(text), [1, 2, 3, 4, 5, 6, 7, 9]);
    let checked: Vec<bool> = parse("n.md", text).iter().map(|(t, _)| t.checked).collect();
    assert_eq!(checked, [false, true, true, false, false, false, false, false]);
}

#[test]
fn what_is_not_a_task() {
    for text in [
        "",
        "text [ ] only",
        "```\n- [ ] in a fence\n```\n",
        "~~~~md\n- [ ] in a fence\n~~~\n- [ ] still\n~~~~\n",
        "- item\n\n  ```\n  - [ ] fenced in a list\n  ```\n",
        "text\n\n    - [ ] indented code\n",
        "<!--\n- [ ] commented out\n-->\n",
        "---\ntodo:\n- [ ] front matter\n---\nbody\n",
        "---\r\nx: |\r\n  - [ ] front matter\r\n---\r\n",
        "- [] no space\n- [y] other\n-[ ] glued\n[ ] no marker\n- [ ]glued\n",
        "> ```\n> - [ ] quoted code\n> ```\n",
    ] {
        assert!(parse("n.md", text).is_empty(), "{text:?}");
    }
    assert_eq!(lines("---\ntitle: x\n---\n\n```\n- [ ] no\n```\n- [ ] yes\n"), [8]);
}

#[test]
fn line_numbers_hold_with_bom_crlf_and_no_final_newline() {
    for text in ["\u{feff}- [ ] a\r\n\r\n- [x] ü 📅 2026-01-02", "- [ ] a\n\n- [x] ü 📅 2026-01-02", "- [ ] a\r\r- [x] ü 📅 2026-01-02"] {
        let found = parse("n.md", text);
        assert_eq!(found.iter().map(|(t, _)| (t.line, t.raw.as_str())).collect::<Vec<_>>(), [(1, "- [ ] a"), (3, "- [x] ü 📅 2026-01-02")], "{text:?}");
    }
}

#[test]
fn reads_dates_tags_and_text() {
    let t = one("- [x] Pay #home/bills rent 📅 2026-03-01 ⏳2026-02-27 ✅ 2026-03-02 ^gt-ab12cd");
    assert_eq!((t.due.as_deref(), t.scheduled.as_deref(), t.done.as_deref()), (Some("2026-03-01"), Some("2026-02-27"), Some("2026-03-02")));
    assert_eq!(t.text, "Pay #home/bills rent");
    assert_eq!(t.tags, ["home/bills"]);
    assert_eq!(one("- [ ] x due:2026-04-05").due.as_deref(), Some("2026-04-05"));
    assert_eq!(one("- [ ] x (due:2026-04-05)").due.as_deref(), Some("2026-04-05"));
    assert_eq!(one("- [ ] x 📅\u{fe0f} 2026-04-05").due.as_deref(), Some("2026-04-05"));
    // Not dates.
    for line in [
        "- [ ] x 📅 2026-02-30",
        "- [ ] x due:2026-13-01",
        "- [ ] x overdue:2026-01-01",
        "- [ ] x `due:2026-01-01`",
        "- [ ] x <!-- 📅 2026-01-01 -->",
        "- [ ] x 📅 2026-01-011",
        "- [ ] x due: soon 📅",
        "- [ ] x 2026-01-01",
    ] {
        assert_eq!(one(line).due, None, "{line}");
    }
    assert_eq!(one("- [ ] 日本語 #タグ").tags, ["タグ"]);
}

#[test]
fn twins_are_tasks_that_differ_only_in_state_and_done_date() {
    let found = parse("n.md", "- [ ] water\n- [x] water ✅ 2026-01-01\n  - [ ] water\n- [ ] water 📅 2026-01-01\n- [ ] other\n");
    assert_eq!(found.iter().map(|(_, n)| *n).collect::<Vec<_>>(), [3, 3, 3, 1, 1]);
}

// ---------------------------------------------------------------- finding the line

/// The reference to the `n`th task of `text`, as the index would hand it out.
fn reference(text: &str, n: usize) -> TaskRef {
    let (task, twins) = parse("n.md", text)[n].clone();
    TaskRef { root: 1, path: "n.md".into(), line: task.line, raw: task.raw, version: fsutil::version(text.as_bytes()), twins }
}

fn tick(now: &str, wanted: &TaskRef) -> R<String> {
    apply(now, &fsutil::version(now.as_bytes()), wanted, &TaskChange::Checked(true))
}

#[test]
fn the_same_version_means_the_number_is_exact_even_with_twins() {
    let text = "- [ ] a\n- [ ] a\n- [ ] a\n";
    assert_eq!(tick(text, &reference(text, 1)).unwrap(), "- [ ] a\n- [x] a\n- [ ] a\n");
    // A reference that does not fit its own version is refused.
    let mut wrong = reference(text, 1);
    wrong.line = 4;
    assert_eq!(tick(text, &wrong).unwrap_err(), GONE);
}

#[test]
fn a_moved_line_is_found_when_it_is_the_only_one() {
    let wanted = reference("- [ ] a\n- [ ] b\n", 1);
    assert_eq!(tick("new\n\n- [ ] a\n\n- [ ] b\n", &wanted).unwrap(), "new\n\n- [ ] a\n\n- [x] b\n");
    assert_eq!(tick("- [ ] b\n", &wanted).unwrap(), "- [x] b\n");
}

#[test]
fn refuses_whenever_the_line_is_not_certain() {
    let two = "- [ ] a\n- [ ] same\n- [ ] b\n- [ ] same\n";
    // A twin was inserted above: the old number holds another identical task.
    let now = format!("{T}same\n{two}");
    assert_eq!(tick(&now, &reference(two, 1)).unwrap_err(), UNSURE);
    // A twin above was deleted.
    let now = "- [ ] a\n- [ ] b\n- [ ] same\n";
    assert_eq!(tick(now, &reference(two, 3)).unwrap_err(), UNSURE, "one left, but which one was it?");
    // Any change at all with twins, even one that leaves the line where it was.
    assert_eq!(tick(&format!("{two}end\n"), &reference(two, 1)).unwrap_err(), UNSURE);
    // It was unique, and now there are two.
    let was = "- [ ] a\n- [ ] b\n";
    assert_eq!(tick("- [ ] b\n- [ ] a\n- [ ] b\n", &reference(was, 1)).unwrap_err(), UNSURE);
    // A second one with another state or indentation counts too.
    assert_eq!(tick("- [x] b ✅ 2026-01-01\n- [ ] b\n", &reference(was, 1)).unwrap_err(), UNSURE);
    assert_eq!(tick("x\n- [ ] b\n  - [ ] b\n", &reference(was, 1)).unwrap_err(), UNSURE);
    // Gone, reworded, ticked meanwhile, or turned into code.
    for now in ["- [ ] a\n", "- [ ] a\n- [ ] b!\n", "- [ ] a\n- [x] b\n", "- [ ] a\n```\n- [ ] b\n```\n", "- [ ] a\n<!--\n- [ ] b\n-->\n", ""] {
        assert_eq!(tick(now, &reference(was, 1)).unwrap_err(), GONE, "{now:?}");
    }
    // The only one left is its ticked twin.
    let was = "- [ ] c\n- [x] c\n";
    assert_eq!(tick("new\n- [ ] c\n", &reference(was, 0)).unwrap_err(), UNSURE);
}

// ---------------------------------------------------------------- changing the line

fn changed(text: &str, change: TaskChange) -> R<String> {
    apply(text, &fsutil::version(text.as_bytes()), &reference(text, 0), &change)
}

#[test]
fn ticking_changes_one_character_and_keeps_everything_else() {
    for (before, after) in [
        ("\u{feff}- [ ] ü\r\nrest\r\n", "\u{feff}- [x] ü\r\nrest\r\n"),
        ("  * [ ] a  ", "  * [x] a  "),
        ("12. [ ] a ^gt-1", "12. [x] a ^gt-1"),
        ("> + [ ] a\nb", "> + [x] a\nb"),
    ] {
        assert_eq!(changed(before, TaskChange::Checked(true)).unwrap(), after);
        assert_eq!(changed(after, TaskChange::Checked(false)).unwrap(), before);
    }
    // The done date is neither added nor removed, like ticking in the note itself.
    assert_eq!(changed("- [x] a ✅ 2026-01-01", TaskChange::Checked(false)).unwrap(), "- [ ] a ✅ 2026-01-01");
    assert!(changed("- [x] a", TaskChange::Checked(true)).is_err());
}

#[test]
fn a_due_date_is_replaced_as_written_added_or_removed() {
    let set = |line: &str, date: Option<&str>| changed(line, TaskChange::Due(date.map(str::to_string)));
    let d = Some("2027-01-02");
    for (before, after) in [
        ("- [ ] a 📅 2026-01-01 ⏳ 2025-01-01", "- [ ] a 📅 2027-01-02 ⏳ 2025-01-01"),
        ("- [ ] a 📅2026-01-01 b", "- [ ] a 📅2027-01-02 b"),
        ("- [ ] a due:2026-02-30", "- [ ] a due:2027-01-02"),
        ("- [ ] a", "- [ ] a 📅 2027-01-02"),
        ("- [ ] a  \r\nb", "- [ ] a 📅 2027-01-02  \r\nb"),
        ("- [ ] a\\\nb", "- [ ] a 📅 2027-01-02\\\nb"),
        ("- [ ] a ^gt-ab12cd", "- [ ] a 📅 2027-01-02 ^gt-ab12cd"),
        ("\u{feff}- [ ] a ⏳ 2025-01-01\r\n", "\u{feff}- [ ] a ⏳ 2025-01-01 📅 2027-01-02\r\n"),
    ] {
        assert_eq!(set(before, d).unwrap(), after, "{before:?}");
    }
    for (before, after) in [
        ("- [ ] a 📅 2026-01-01", "- [ ] a"),
        ("- [ ] a 📅 2026-01-01 b ^x", "- [ ] a b ^x"),
        ("- [ ] 📅 2026-01-01 b", "- [ ] b"),
        ("- [ ] due:2026-01-01 b", "- [ ] b"),
    ] {
        assert_eq!(set(before, None).unwrap(), after, "{before:?}");
    }
    assert!(set("- [ ] a", None).is_err());
    assert!(set("- [ ] a", Some("2027-02-30")).is_err());
    assert!(set("- [ ] a", Some("tomorrow")).is_err());
    assert!(set("- [ ] a 📅 2026-01-01 due:2026-01-02", d).is_err());
    // The date would end up inside a comment that runs on.
    assert!(set("- [ ] a <!-- open\n  -->", d).is_err());
}

// ---------------------------------------------------------------- the index

fn library(files: &[(&str, &str)]) -> (PathBuf, Db) {
    let root = temp_dir("tasks");
    for (path, text) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    let db: Db = Arc::new(Mutex::new(db::open(&root).unwrap()));
    indexer::index_root(&root, &db, false);
    (root, db)
}

fn source(db: &Db) -> Source {
    Source { root: Root { id: 1, path: String::new(), name: "Lib".into() }, db: db.clone(), editable: true }
}

fn all(db: &Db) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let s = source(db);
    each(&db.lock().unwrap(), &s.root, true, "", &[], &mut |t| found.push((t.path, t.task.text))).unwrap();
    found.sort();
    found
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

#[test]
fn an_older_index_gets_its_tasks_without_being_rebuilt() {
    let (root, db) = library(&[("a.md", "- [ ] a\n"), ("b.md", "none\n")]);
    db.lock().unwrap().execute_batch("DROP TABLE tasks; DROP TABLE task_files;").unwrap();
    drop(db);
    // As the next start does: the stamps are unchanged.
    let db: Db = Arc::new(Mutex::new(db::open(&root).unwrap()));
    assert!(all(&db).is_empty());
    indexer::index_root(&root, &db, false);
    assert_eq!(all(&db), pairs(&[("a.md", "a")]));
    let conn = db.lock().unwrap();
    assert!(scanned(&conn, "a.md") && scanned(&conn, "b.md"), "a note without tasks is not read again");
    drop(conn);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn tasks_follow_changes_renames_and_deletion() {
    let (root, db) = library(&[("d/a.md", "- [ ] a\n"), ("d/e/b.md", "- [ ] b\n"), ("dd.md", "- [ ] c\n"), ("t.txt", "- [ ] no\n")]);
    assert_eq!(all(&db), pairs(&[("d/a.md", "a"), ("d/e/b.md", "b"), ("dd.md", "c")]));
    // The watcher's path, also when size and time are the same.
    fs::write(root.join("dd.md"), "- [x] c\n").unwrap();
    indexer::index_file(&root, &db, &root.join("dd.md"));
    let conn = db.lock().unwrap();
    assert_eq!(conn.query_row("SELECT checked FROM tasks WHERE path = 'dd.md'", [], |r| r.get::<_, bool>(0)).unwrap(), true);
    drop(conn);
    db::rename_path(&mut db.lock().unwrap(), "d", "moved").unwrap();
    assert_eq!(all(&db), pairs(&[("dd.md", "c"), ("moved/a.md", "a"), ("moved/e/b.md", "b")]));
    db::rename_path(&mut db.lock().unwrap(), "moved/a.md", "moved/A.md").unwrap();
    db::rename_path(&mut db.lock().unwrap(), "dd.md", "dd.txt").unwrap();
    assert_eq!(all(&db), pairs(&[("moved/A.md", "a"), ("moved/e/b.md", "b")]));
    db::remove_index(&db.lock().unwrap(), "moved").unwrap();
    assert!(all(&db).is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn lists_by_bucket_with_filters_and_a_limit() {
    let many: String = (0..TASK_LIMIT + 3).map(|i| format!("- [ ] n{i}\n")).collect();
    let (root, db) = library(&[
        ("work/a.md", "- [ ] late #x/y 📅 2026-12-01\n- [ ] now 📅 2026-12-22\n- [ ] soon due:2026-12-30\n- [x] old ✅ 2026-01-01\n- [x] new ✅ 2026-02-01\n"),
        ("many.md", &many),
    ]);
    let ask = |bucket, folder: &str, tag: &str| {
        let filter = TaskFilter { root: None, folder: folder.into(), tag: tag.into(), bucket, today: "2026-12-22".into() };
        list(&[source(&db)], &filter).unwrap()
    };
    let out = ask(Bucket::NoDate, "", "");
    assert_eq!(out.counts, [1, 1, 1, TASK_LIMIT + 3, 2]);
    assert_eq!((out.tasks.len(), out.tasks[1].task.text.as_str()), (TASK_LIMIT, "n1"));
    assert_eq!((out.folders, out.tags), (vec!["work".to_string()], vec!["x/y".to_string()]));
    assert_eq!(ask(Bucket::Done, "work", "").tasks[0].task.text, "new");
    assert_eq!(ask(Bucket::Overdue, "", "#X").counts, [1, 0, 0, 0, 0]);
    assert_eq!(ask(Bucket::Overdue, "wor", "").counts, [0; 5]);
    let other = TaskFilter { root: Some(9), today: "2026-12-22".into(), ..TaskFilter::default() };
    assert_eq!(list(&[source(&db)], &other).unwrap().counts, [0; 5]);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_calendar_has_due_tasks_and_daily_notes() {
    let (root, db) = library(&[("a.md", "- [ ] in 📅 2026-12-05\n- [ ] out 📅 2027-03-01\n- [ ] none\n"), ("Daily/2026-12-22.md", "x")]);
    let out = calendar(&[source(&db)], &Config::default(), "2026-11-30", "2027-01-03").unwrap();
    assert_eq!(out.tasks.iter().map(|t| t.task.text.as_str()).collect::<Vec<_>>(), ["in"]);
    assert_eq!(out.daily.iter().map(|d| (d.date.as_str(), d.path.as_str())).collect::<Vec<_>>(), [("2026-12-22", "Daily/2026-12-22.md")]);
    assert!(calendar(&[source(&db)], &Config::default(), "x", "2027-01-03").is_err());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_calendar_follows_the_daily_note_settings() {
    let root = |id: u32| Root { id, name: id.to_string(), path: format!("/lib{id}") };
    let mut config = Config { roots: vec![root(1), root(2)], ..Config::default() };
    let day = |c: &Config, id| daily_note(c, id, "2026-12-22");
    // None chosen: both may have them.
    assert_eq!(day(&config, 1).as_deref(), Some("Daily/2026-12-22.md"));
    assert_eq!(day(&config, 2).as_deref(), Some("Daily/2026-12-22.md"));
    config.daily_root = 2;
    config.daily_folder = "Journal".into();
    config.daily_format = "YYYY/MM-DD ddd".into();
    assert_eq!(day(&config, 1), None);
    assert_eq!(day(&config, 2).as_deref(), Some("Journal/2026/12-22 Tue.md"));
    assert_eq!(daily_note(&config, 2, "2026-02-30"), None);
}

#[test]
fn an_edit_saves_the_line_keeps_the_old_note_and_updates_the_index() {
    let before = "\u{feff}# T\r\n- [ ] a\r\n- [ ] b";
    let (root, db) = library(&[("n.md", before)]);
    let kept = Kept::new(&root);
    let loc = Loc::Local(root.clone());
    let item = || {
        let mut out = Vec::new();
        each(&db.lock().unwrap(), &source(&db).root, true, "", &[], &mut |t| out.push(t)).unwrap();
        out.sort_by_key(|t| t.task.line);
        out
    };
    let first = item()[1].reference();
    edit(&loc, &kept.keeper, &db, &first, &TaskChange::Checked(true)).unwrap();
    assert_eq!(fs::read_to_string(root.join("n.md")).unwrap(), "\u{feff}# T\r\n- [ ] a\r\n- [x] b");
    assert_eq!(kept.of("n.md"), [before.as_bytes().to_vec()]);
    assert!(item()[1].task.checked);
    assert_eq!(item()[1].version, fsutil::version(b"\xef\xbb\xbf# T\r\n- [ ] a\r\n- [x] b"));
    // The same reference again, from a list that was not reloaded.
    assert_eq!(edit(&loc, &kept.keeper, &db, &first, &TaskChange::Checked(true)).unwrap_err(), GONE);
    // Changed outside: a refusal leaves the file alone and reloads the tasks.
    fs::write(root.join("n.md"), "- [ ] a\n- [ ] a\n").unwrap();
    let stale = item()[0].reference();
    assert_eq!(edit(&loc, &kept.keeper, &db, &stale, &TaskChange::Checked(true)).unwrap_err(), UNSURE);
    assert_eq!(fs::read_to_string(root.join("n.md")).unwrap(), "- [ ] a\n- [ ] a\n");
    assert_eq!(item().len(), 2);
    // Not UTF-8, and gone.
    fs::write(root.join("n.md"), b"- [ ] a\n\xff\n").unwrap();
    assert!(edit(&loc, &kept.keeper, &db, &item()[0].reference(), &TaskChange::Checked(true)).unwrap_err().contains("UTF-8"));
    assert_eq!(fs::read(root.join("n.md")).unwrap(), b"- [ ] a\n\xff\n");
    let wanted = item()[0].reference();
    fs::remove_file(root.join("n.md")).unwrap();
    assert!(edit(&loc, &kept.keeper, &db, &wanted, &TaskChange::Checked(true)).is_err());
    assert!(!root.join("n.md").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn ticks_made_together_are_both_kept() {
    for _ in 0..20 {
        let (root, db) = library(&[("n.md", "- [ ] a\n- [ ] b\n")]);
        let kept = Kept::new(&root);
        let loc = Loc::Local(root.clone());
        let text = "- [ ] a\n- [ ] b\n";
        std::thread::scope(|s| {
            for n in [0, 1] {
                let (loc, db, keeper) = (&loc, &db, kept.next_command());
                s.spawn(move || edit(loc, &keeper, db, &reference(text, n), &TaskChange::Checked(true)).unwrap());
            }
        });
        assert_eq!(fs::read_to_string(root.join("n.md")).unwrap(), "- [x] a\n- [x] b\n");
        let _ = fs::remove_dir_all(root);
    }
}

/// `cargo test --release tasks::tests::speed -- --ignored --nocapture`
#[test]
#[ignore = "speed measurement with 5,000 notes"]
fn speed() {
    use std::time::Instant;
    let root = temp_dir("tasks-speed");
    let prose = "Some ordinary text with a [[link]], a #tag and **bold** words.\n\n".repeat(12);
    let mut bytes = 0;
    for i in 0..5000 {
        let dir = root.join(format!("f{}", i % 50));
        fs::create_dir_all(&dir).unwrap();
        // Four notes in ten have five tasks each.
        let tasks: String = if i % 5 < 2 {
            (0..5).map(|j| format!("- [{}] task {j} of {i} #work 📅 2026-{:02}-{:02}\n", if j == 0 { "x" } else { " " }, 1 + i % 12, 1 + j * 5)).collect()
        } else {
            String::new()
        };
        let text = format!("# Note {i}\n\n{prose}{tasks}");
        bytes += text.len();
        fs::write(dir.join(format!("n{i}.md")), text).unwrap();
    }
    println!("5000 notes, {} KB, 10000 tasks", bytes / 1024);
    let fresh = |skip: bool| {
        let _ = fs::remove_dir_all(root.join(db::META_DIR));
        let db: Db = Arc::new(Mutex::new(db::open(&root).unwrap()));
        SKIP.with(|s| s.set(skip));
        let start = Instant::now();
        indexer::index_root(&root, &db, false);
        SKIP.with(|s| s.set(false));
        (db, start.elapsed())
    };
    drop(fresh(true)); // warm the file cache
    let (_, without) = fresh(true);
    let (db, with) = fresh(false);
    println!("full index without the task pass: {without:?}");
    println!("full index with the task pass:    {with:?}");
    let start = Instant::now();
    indexer::index_root(&root, &db, false);
    println!("next start, nothing changed:      {:?}", start.elapsed());
    db.lock().unwrap().execute_batch("DELETE FROM tasks; DELETE FROM task_files;").unwrap();
    let start = Instant::now();
    indexer::index_root(&root, &db, false);
    println!("first start of an older library:  {:?}", start.elapsed());
    let filter = TaskFilter { bucket: Bucket::Upcoming, today: "2026-06-15".into(), ..TaskFilter::default() };
    let start = Instant::now();
    let out = list(&[source(&db)], &filter).unwrap();
    println!("task list query: {:?} (counts {:?}, {} shown)", start.elapsed(), out.counts, out.tasks.len());
    let start = Instant::now();
    let out = calendar(&[source(&db)], &Config::default(), "2026-06-01", "2026-07-05").unwrap();
    println!("calendar month query: {:?} ({} tasks, {} left out)", start.elapsed(), out.tasks.len(), out.left_out);
    let _ = fs::remove_dir_all(root);
}

// ------------------------------------------------------------------ changes made by Google sync

fn edited(text: &str, change: TaskChange) -> R<String> {
    let (task, twins) = parse("n.md", text).remove(0);
    let wanted = TaskRef { root: 1, path: "n.md".into(), line: task.line, raw: task.raw, version: "v".into(), twins };
    apply(text, "v", &wanted, &change)
}

fn title(t: &str) -> TaskChange {
    TaskChange::Title(t.into())
}

#[test]
fn a_title_replaces_the_text_and_nothing_else() {
    for (before, after) in [
        ("- [ ] old", "- [ ] new"),
        ("\u{feff}  * [x] old #t 📅 2026-01-02 ✅ 2026-01-03 ^gt-ab12cd\r\nrest\r\n", "\u{feff}  * [x] new 📅 2026-01-02 ✅ 2026-01-03 ^gt-ab12cd\r\nrest\r\n"),
        ("> 3) [ ] 📅 2026-01-02 old  \n", "> 3) [ ] 📅 2026-01-02 new  \n"),
        ("- [ ] old due:2026-01-02 ^x1", "- [ ] new due:2026-01-02 ^x1"),
        ("- [ ] old \\\nnext", "- [ ] new \\\nnext"),
        ("- [ ] ^gt-ab12cd", "- [ ] new ^gt-ab12cd"),
        ("- [ ]", "- [ ] new"),
        ("- [ ] 📅 2026-01-02", "- [ ] new 📅 2026-01-02"),
    ] {
        assert_eq!(edited(before, title("new")).as_deref(), Ok(after), "{before:?}");
    }
    assert_eq!(edited("- [ ] a\n- [ ] b\n", title("x #tag [[y]]")).unwrap(), "- [ ] x #tag [[y]]\n- [ ] b\n");
}

#[test]
fn a_title_that_would_not_read_back_is_refused() {
    for bad in ["", " a", "a  b", "a\nb", "pay 📅 2026-01-01", "⏳ soon", "✅", "due:2026-01-01", "a ^b", "^b", "x ^gt-ab12cd y", "end \\", "<!-- open", "a `b"] {
        let note = "- [ ] old 📅 2026-01-02\n- [ ] other\n";
        let got = edited(note, title(bad));
        // An unclosed backtick is harmless when the dates and the other tasks stay as they were.
        if bad == "a `b" {
            if let Ok(new) = got {
                assert_eq!(parse("n.md", &new)[0].0.due.as_deref(), Some("2026-01-02"));
            }
            continue;
        }
        assert!(got.is_err(), "{bad:?}: {got:?}");
    }
    for split in ["- [ ] a 📅 2026-01-02 b", "- [ ] a (due:2026-01-02)"] {
        assert!(edited(split, title("new")).unwrap_err().contains("split"), "{split}");
    }
}

#[test]
fn block_ids_are_added_and_removed_exactly() {
    for (before, linked) in [
        ("- [ ] a", "- [ ] a ^gt-ab12cd"),
        ("- [ ] a 📅 2026-01-02\r\n", "- [ ] a 📅 2026-01-02 ^gt-ab12cd\r\n"),
        ("\u{feff}- [x] a  \nmore", "\u{feff}- [x] a ^gt-ab12cd  \nmore"),
        ("- [ ] x^2 #t", "- [ ] x^2 #t ^gt-ab12cd"),
    ] {
        let got = edited(before, TaskChange::Link("gt-ab12cd".into())).unwrap();
        assert_eq!(got, linked);
        assert_eq!(block_of(&parse("n.md", &got)[0].0.raw), Some("gt-ab12cd"));
        assert_eq!(edited(&got, TaskChange::Unlink("gt-ab12cd".into())).as_deref(), Ok(before), "{got:?}");
    }
    for no in ["- [ ] a ^mine", "- [ ] a \\\nb", "- [ ] <!-- open"] {
        let got = edited(no, TaskChange::Link("gt-ab12cd".into()));
        if no.ends_with("open") {
            // Fine if it reads back; the id is then part of the line all the same.
            continue;
        }
        assert!(got.is_err(), "{no:?} {got:?}");
    }
    for no in ["- [ ] a", "- [ ] a ^gt-zzzzzz", "- [ ] a ^gt-ab12cd tail"] {
        assert!(edited(no, TaskChange::Unlink("gt-ab12cd".into())).is_err(), "{no}");
    }
}

#[test]
fn a_line_with_only_an_id_has_no_text() {
    assert_eq!(edited("- [ ] ^gt-ab12cd", TaskChange::Unlink("gt-ab12cd".into())).as_deref(), Ok("- [ ]"));
    assert_eq!(text_of(&one("- [ ] ^gt-ab12cd")), "");
    assert_eq!(text_of(&one("- [ ] ^not this ^x")), "^not this");
    assert_eq!(edited("- [ ] ^gt-ab12cd", TaskChange::Checked(true)).unwrap(), "- [x] ^gt-ab12cd");
}

#[test]
fn a_blocks_own_id_may_stand_before_the_sync_id() {
    let line = "- [ ] pay rent 📅 2026-01-02 ^k3f9a2 ^gt-ab12cd";
    let task = one(line);
    assert_eq!((task.text.as_str(), block_of(&task.raw)), ("pay rent", Some("gt-ab12cd")));
    assert_eq!(edited(line, title("new")).unwrap(), "- [ ] new 📅 2026-01-02 ^k3f9a2 ^gt-ab12cd");
    assert_eq!(edited(line, TaskChange::Checked(true)).unwrap(), "- [x] pay rent 📅 2026-01-02 ^k3f9a2 ^gt-ab12cd");
    assert_eq!(edited("- [ ] a ^k3f9a2 ^gt-ab12cd", TaskChange::Due(Some("2026-02-01".into()))).unwrap(), "- [ ] a 📅 2026-02-01 ^k3f9a2 ^gt-ab12cd");
    // Unlinking takes the sync's id only; the block keeps its own.
    assert_eq!(edited(line, TaskChange::Unlink("gt-ab12cd".into())).unwrap(), "- [ ] pay rent 📅 2026-01-02 ^k3f9a2");
    assert_eq!(edited(line, TaskChange::Relink("gt-ab12cd".into(), "gt-zz99zz".into())).unwrap(), "- [ ] pay rent 📅 2026-01-02 ^k3f9a2 ^gt-zz99zz");
    assert!(edited(line, TaskChange::Unlink("k3f9a2".into())).is_err());
    assert!(edited(line, TaskChange::Link("gt-zz99zz".into())).is_err(), "a line that has ids takes no other");
    assert_eq!(text_of(&one("- [ ] ^k3f9a2 ^gt-ab12cd")), "");
    // An old line with one id means what it did.
    assert_eq!(block_of("- [ ] a ^gt-ab12cd"), Some("gt-ab12cd"));
}
