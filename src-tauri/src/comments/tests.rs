use std::fs;
use std::path::PathBuf;

use super::*;
use crate::fsutil::tests::temp_dir;
use crate::{db, keep};

fn anchor(quote: &str) -> CommentAnchor {
    CommentAnchor { kind: "text".into(), quote: quote.into(), before: "a ".into(), after: " b".into(), pos: 2, ..Default::default() }
}

const NOTE: &str = "a budget b\n";

/// A library with one note, a thread on it with a reply, mirrored as the app does it.
fn library(tag: &str) -> (PathBuf, Connection, String) {
    let root = temp_dir(tag);
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub/n.md"), NOTE).unwrap();
    let conn = db::open(&root).unwrap();
    let thread = add(&conn, "sub/n.md", anchor("budget"), "Is this right?\nSee <b>page</b> 2").unwrap();
    reply(&conn, "sub/n.md", &thread, "Yes").unwrap();
    meta_sync::sync_meta_json(&root, &conn).unwrap();
    (root, conn, thread)
}

fn bodies(conn: &Connection, path: &str) -> Vec<String> {
    let mut out: Vec<String> = view(conn, path).unwrap().into_iter().map(|c| c.body).collect();
    out.sort();
    out
}

fn lose_index(root: &Path) {
    for f in ["index.db", "index.db-wal", "index.db-shm"] {
        let _ = fs::remove_file(root.join(".notedeck").join(f));
    }
}

#[test]
fn comments_are_added_changed_resolved_and_deleted_without_touching_the_note() {
    let (root, conn, thread) = library("comments-basic");
    assert_eq!(bodies(&conn, "sub/n.md"), ["Is this right?\nSee <b>page</b> 2", "Yes"]);
    let first = view(&conn, "sub/n.md").unwrap().into_iter().find(|c| c.id == thread).unwrap();
    assert!(first.anchor.is_some() && first.resolved == 0 && first.created > 0);

    assert_eq!(edit(&conn, &thread, "  Changed\r\n text \n").unwrap(), "sub/n.md");
    assert_eq!(view(&conn, "sub/n.md").unwrap().iter().find(|c| c.id == thread).unwrap().body, "Changed\n text");
    resolve(&conn, &thread, true).unwrap();
    assert!(view(&conn, "sub/n.md").unwrap().iter().find(|c| c.id == thread).unwrap().resolved > 0);
    resolve(&conn, &thread, false).unwrap();
    let answer = view(&conn, "sub/n.md").unwrap().into_iter().find(|c| c.id != thread).unwrap();
    assert!(resolve(&conn, &answer.id, true).is_err(), "only threads are resolved");
    assert!(reply(&conn, "sub/n.md", &answer.id, "x").is_err(), "a reply has no replies");
    assert!(reply(&conn, "other.md", &thread, "x").is_err());

    delete(&conn, &answer.id).unwrap();
    assert_eq!(bodies(&conn, "sub/n.md"), ["Changed\n text"]);
    reply(&conn, "sub/n.md", &thread, "again").unwrap();
    delete(&conn, &thread).unwrap();
    assert!(view(&conn, "sub/n.md").unwrap().is_empty());
    assert!(edit(&conn, &thread, "back").is_err() && delete(&conn, &thread).is_err() && resolve(&conn, &thread, true).is_err());
    // The marks of the deleted ones keep no text.
    let marks = all(&conn).unwrap();
    assert_eq!(marks.len(), 3);
    assert!(marks.iter().all(|r| r.deleted > 0 && r.body.is_empty() && r.anchor.is_none()), "{marks:?}");
    meta_sync::sync_meta_json(&root, &conn).unwrap();
    let json = fs::read_to_string(meta_sync::meta_json_path(&root)).unwrap();
    assert!(!json.contains("Changed") && !json.contains("budget"), "{json}");
    assert_eq!(fs::read_to_string(root.join("sub/n.md")).unwrap(), NOTE);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn lengths_and_places_are_checked() {
    let (root, conn, thread) = library("comments-limits");
    let long = "x".repeat(MAX_BODY + 1);
    for body in ["", " \n ", "a\0b", &long] {
        assert!(add(&conn, "sub/n.md", anchor("a"), body).is_err());
        assert!(reply(&conn, "sub/n.md", &thread, body).is_err());
        assert!(edit(&conn, &thread, body).is_err());
    }
    add(&conn, "sub/n.md", anchor("a"), &"é".repeat(MAX_BODY)).unwrap();
    for bad in [
        CommentAnchor { kind: "other".into(), ..anchor("a") },
        anchor(""),
        anchor(&"q".repeat(MAX_QUOTE + 1)),
        CommentAnchor { before: "b".repeat(MAX_CONTEXT + 1), ..anchor("a") },
        CommentAnchor { block: "not an id".into(), ..anchor("a") },
    ] {
        assert!(add(&conn, "sub/n.md", bad.clone(), "x").is_err(), "{bad:?}");
    }
    add(&conn, "sub/n.md", CommentAnchor { kind: "page".into(), ..Default::default() }, "about it all").unwrap();
    add(&conn, "sub/n.md", CommentAnchor { kind: "block".into(), block: "k3f9a2".into(), ..Default::default() }, "a block").unwrap();
    // What a file says is checked like what the UI says.
    let good = Row { id: "1".into(), thread: "1".into(), path: "a.md".into(), body: "b".into(), ..Default::default() };
    let mut other = Connection::open_in_memory().unwrap();
    db::init_schema(&mut other).unwrap();
    let bad = [
        Row { id: String::new(), ..good.clone() },
        Row { path: "../x.md".into(), ..good.clone() },
        Row { path: "/x.md".into(), ..good.clone() },
        Row { body: long.clone(), ..good.clone() },
        Row { anchor: Some(anchor("")), ..good.clone() },
    ];
    absorb_rows(&other, &bad).unwrap();
    assert!(all(&other).unwrap().is_empty());
    absorb_rows(&other, &[good]).unwrap();
    assert_eq!(all(&other).unwrap().len(), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn new_anchors_are_kept_for_threads_of_the_note_only() {
    let (root, conn, thread) = library("comments-anchors");
    let next = CommentMove { id: thread.clone(), anchor: anchor("budgets") };
    assert!(!move_anchors(&conn, "other.md", std::slice::from_ref(&next)).unwrap());
    assert!(move_anchors(&conn, "sub/n.md", std::slice::from_ref(&next)).unwrap());
    assert!(!move_anchors(&conn, "sub/n.md", &[next]).unwrap(), "the same again changes nothing");
    assert_eq!(view(&conn, "sub/n.md").unwrap().iter().find(|c| c.id == thread).unwrap().anchor.as_ref().unwrap().quote, "budgets");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_lost_index_gets_them_back_from_meta_json() {
    let (root, conn, thread) = library("comments-restore");
    resolve(&conn, &thread, true).unwrap();
    meta_sync::sync_meta_json(&root, &conn).unwrap();
    let before = all(&conn).unwrap();
    drop(conn);
    lose_index(&root);
    let conn = db::open(&root).unwrap();
    assert_eq!(all(&conn).unwrap(), before);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn old_meta_json_loads_and_unknown_parts_are_kept() {
    let root = temp_dir("comments-old");
    fs::create_dir_all(root.join(".notedeck")).unwrap();
    let file = meta_sync::meta_json_path(&root);
    fs::write(&file, r#"{"favorites":{},"properties":{},"tags":{"a.md":["x"]},"version":1,"reactions":{"a.md":[1]}}"#).unwrap();
    let conn = db::open(&root).unwrap();
    assert_eq!(db::get_tags(&conn, "a.md").unwrap(), ["x"]);
    add(&conn, "a.md", anchor("q"), "c").unwrap();
    meta_sync::sync_meta_json(&root, &conn).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(json["reactions"]["a.md"][0], 1, "what a newer version wrote stays");
    assert_eq!(json["comments"][0]["body"], "c");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn of_two_changes_to_one_part_the_newer_wins_and_a_deletion_stays() {
    let base = Row { id: "c".into(), thread: "c".into(), path: "a.md".into(), body: "first".into(), created: 10, edited: 10, moved: 10, anchored: 10, anchor: Some(anchor("q")), ..Default::default() };
    let edited = Row { body: "second".into(), edited: 30, ..base.clone() };
    let resolved = Row { resolved: 20, resolved_at: 20, ..base.clone() };
    let renamed = Row { path: "b.md".into(), moved: 40, ..base.clone() };
    let gone = Row { body: String::new(), anchor: None, deleted: 15, ..base.clone() };
    for (a, b) in [(&edited, &resolved), (&resolved, &renamed), (&edited, &renamed), (&base, &edited), (&edited, &gone)] {
        assert_eq!(merge(a, b), merge(b, a), "the order makes no difference");
    }
    let all = merge(&merge(&edited, &resolved), &renamed);
    assert_eq!((all.body.as_str(), all.resolved, all.path.as_str()), ("second", 20, "b.md"));
    // Reopened later than it was resolved.
    let reopened = Row { resolved: 0, resolved_at: 50, ..base.clone() };
    assert_eq!(merge(&all, &reopened).resolved, 0);
    // An older copy, and even a later edit elsewhere, do not bring a deleted comment back.
    for other in [&base, &edited] {
        let merged = merge(&gone, other);
        assert!(merged.deleted == 15 && merged.body.is_empty() && merged.anchor.is_none());
    }
}

#[test]
fn what_another_computer_wrote_into_the_folder_is_merged_not_written_over() {
    let (root, conn, thread) = library("comments-two");
    // The second computer starts from a copy of the folder.
    let other_root = temp_dir("comments-two-b");
    fs::create_dir_all(other_root.join(".notedeck")).unwrap();
    fs::copy(meta_sync::meta_json_path(&root), meta_sync::meta_json_path(&other_root)).unwrap();
    let other = db::open(&other_root).unwrap();
    assert_eq!(bodies(&other, "sub/n.md").len(), 2);

    std::thread::sleep(std::time::Duration::from_millis(5));
    reply(&other, "sub/n.md", &thread, "from B").unwrap();
    edit(&other, &thread, "B edits").unwrap();
    resolve(&conn, &thread, true).unwrap();
    meta_sync::sync_meta_json(&other_root, &other).unwrap();
    meta_sync::sync_meta_json(&root, &conn).unwrap();

    // B's file arrives on A (a pull), before A writes again.
    fs::copy(meta_sync::meta_json_path(&other_root), meta_sync::meta_json_path(&root)).unwrap();
    db::set_tags(&conn, "sub/n.md", &["t".into()]).unwrap();
    meta_sync::sync_meta_json(&root, &conn).unwrap();
    assert_eq!(bodies(&conn, "sub/n.md"), ["B edits", "Yes", "from B"]);
    assert!(view(&conn, "sub/n.md").unwrap().iter().any(|c| c.id == thread && c.resolved > 0), "A's own change stays");

    // A deletion on A, then B's older file again: it stays deleted.
    delete(&conn, &thread).unwrap();
    meta_sync::sync_meta_json(&root, &conn).unwrap();
    fs::copy(meta_sync::meta_json_path(&other_root), meta_sync::meta_json_path(&root)).unwrap();
    absorb(&root, &conn).unwrap();
    assert!(view(&conn, "sub/n.md").unwrap().is_empty());
    // An older NoteDeck wrote the file without comments: nothing is lost here.
    fs::write(meta_sync::meta_json_path(&root), r#"{"version":1}"#).unwrap();
    let before = all(&conn).unwrap();
    absorb(&root, &conn).unwrap();
    assert_eq!(all(&conn).unwrap(), before);
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&other_root);
}

#[test]
fn they_follow_renames_the_trash_outside_moves_and_other_libraries() {
    let (root, mut conn, _) = library("comments-move");
    let threads = |conn: &Connection, path: &str| view(conn, path).unwrap().len();

    // A renamed folder, then the file.
    db::rename_path(&mut conn, "sub", "dir").unwrap();
    assert_eq!((threads(&conn, "sub/n.md"), threads(&conn, "dir/n.md")), (0, 2));
    db::rename_path(&mut conn, "dir/n.md", "dir/m.md").unwrap();
    assert_eq!(threads(&conn, "dir/m.md"), 2);
    fs::rename(root.join("sub"), root.join("dir")).unwrap();
    fs::rename(root.join("dir/n.md"), root.join("dir/m.md")).unwrap();
    meta_sync::sync_meta_json(&root, &conn).unwrap();

    // Trash and back: set aside, also across a lost index.
    let trash = temp_dir("comments-bin");
    let items = keep::before_trash(&conn, "dir", |p| keep::local_stamp(&root, p)).unwrap();
    fs::rename(root.join("dir"), trash.join("dir")).unwrap();
    keep::after_trash(&mut conn, &root, "dir", &items, false).unwrap();
    assert_eq!(threads(&conn, "dir/m.md"), 0);
    assert!(all(&conn).unwrap().is_empty());
    drop(conn);
    lose_index(&root);
    let mut conn = db::open(&root).unwrap();
    assert!(all(&conn).unwrap().is_empty());
    fs::rename(trash.join("dir"), root.join("dir")).unwrap();
    assert!(keep::restore_returned(&mut conn, &root, false, |p| keep::local_stamp(&root, p)).unwrap());
    assert_eq!(threads(&conn, "dir/m.md"), 2);

    // Another program renames it.
    let (mtime, size) = crate::library::stamp(&root.join("dir/m.md")).unwrap();
    let (gone, fresh) = ([("dir/m.md".to_string(), mtime, size)], [("o.md".to_string(), mtime, size)]);
    assert!(keep::follow_moves(&mut conn, &root, false, &gone, &fresh).unwrap());
    assert_eq!((threads(&conn, "dir/m.md"), threads(&conn, "o.md")), (0, 2));

    // Into another library.
    let there = temp_dir("comments-there");
    let mut second = db::open(&there).unwrap();
    for (_, data) in keep::collect(&conn, "o.md").unwrap() {
        keep::put(&mut second, "p.md", &data).unwrap();
    }
    keep::remove(&conn, &root, "o.md", false).unwrap();
    meta_sync::sync_meta_json(&there, &second).unwrap();
    assert_eq!((threads(&conn, "o.md"), threads(&second, "p.md")), (0, 2));
    assert!(!fs::read_to_string(meta_sync::meta_json_path(&root)).unwrap().contains("Is this right"));
    for d in [&root, &there, &trash] {
        let _ = fs::remove_dir_all(d);
    }
}

#[test]
fn a_single_file_keeps_them_in_the_app_data() {
    let dir = temp_dir("comments-loose").canonicalize().unwrap();
    let folder = dir.join("docs");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("a.md"), "one").unwrap();
    fs::write(folder.join("b.md"), "two").unwrap();
    let state = AppState::for_test(&dir, &[]);
    let id = state.add_loose(&folder, "a.md").id;
    let (meta_root, db) = open(&state, id, "a.md").unwrap();
    assert!(meta_root.starts_with(dir.join("data")));
    add(&db.lock().unwrap(), "a.md", anchor("one"), "note").unwrap();
    meta_sync::sync_meta_json(&meta_root, &db.lock().unwrap()).unwrap();
    for bad in ["b.md", "../docs/a.md", "", "a.txt"] {
        assert!(open(&state, id, bad).is_err(), "{bad}");
    }
    assert!(!folder.join(".notedeck").exists());
    assert_eq!(fs::read_to_string(folder.join("a.md")).unwrap(), "one");
    drop((state, db));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_apps_search_finds_the_words_of_comments_and_quotes() {
    let (root, conn, thread) = library("comments-search");
    let fits = |text: &str, word: &str| text.to_lowercase().contains(&word.to_lowercase());
    let find = |words: &[&str]| search(&conn, &words.iter().map(|w| w.to_string()).collect::<Vec<_>>(), &fits, 20).unwrap();
    assert_eq!(find(&["budget", "right"]).len(), 1);
    assert_eq!(find(&["budget"])[0].0, "sub/n.md");
    assert!(find(&["<b>"])[0].1.contains("&lt;"), "snippets are escaped");
    assert!(find(&["nothing"]).is_empty() && find(&[]).is_empty());
    delete(&conn, &thread).unwrap();
    assert!(find(&["budget"]).is_empty());
    // The index's own search, which AI clients use, knows nothing of them.
    add(&conn, "sub/n.md", anchor("zebra"), "zebra words").unwrap();
    assert!(db::search(&conn, 1, "zebra", 10).unwrap().is_empty());
    let _ = fs::remove_dir_all(&root);
}
