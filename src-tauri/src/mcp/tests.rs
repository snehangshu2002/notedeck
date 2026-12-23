use std::fs;

use notedeck_types::CONFLICT_PREFIX;

use super::*;
use crate::fsutil::tests::temp_dir;

/// Libraries 1 (read and write), 2 (read only) and 3 (closed), and 4: closed, inside library 1.
pub(super) struct Libs {
    pub(super) dir: PathBuf,
    pub(super) state: AppState,
    pub(super) unsaved: HashSet<PathBuf>,
}

impl Libs {
    pub(super) fn new(tag: &str) -> Self {
        let dir = temp_dir(tag);
        let paths = ["one", "two", "three", "one/private"].map(|p| dir.join(p));
        paths.iter().for_each(|p| fs::create_dir_all(p).unwrap());
        let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let state = AppState::for_test(&dir, &refs);
        {
            let mut c = lock(&state.config);
            c.mcp_enabled = true;
            c.mcp_access = vec![McpAccess { root: 1, write: true }, McpAccess { root: 2, write: false }];
        }
        Libs { dir, state, unsaved: HashSet::new() }
    }

    pub(super) fn call(&self, tool: &str, args: Value) -> Reply {
        call(&Ctx::new(&self.state, self.unsaved.clone(), None), tool, args)
    }

    /// The first part of an answer that must not be an error.
    pub(super) fn ok(&self, tool: &str, args: Value) -> Value {
        let r = self.call(tool, args);
        assert!(!r.error, "{tool}: {r:?}");
        match &r.parts[0] {
            Part::Text(t) => serde_json::from_str(t).unwrap(),
            p => panic!("{p:?}"),
        }
    }

    pub(super) fn text(&self, tool: &str, args: Value) -> String {
        let r = self.call(tool, args);
        assert!(!r.error, "{tool}: {r:?}");
        match &r.parts[1] {
            Part::Text(t) => t.clone(),
            p => panic!("{p:?}"),
        }
    }

    pub(super) fn err(&self, tool: &str, args: Value) -> String {
        let r = self.call(tool, args.clone());
        assert!(r.error, "{tool} {args}: {r:?}");
        assert!(!format!("{r:?}").contains(CONFLICT_PREFIX));
        match &r.parts[0] {
            Part::Text(t) => t.clone(),
            p => panic!("{p:?}"),
        }
    }

    pub(super) fn write(&self, rel: &str, text: &str) -> String {
        let p = self.dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
        crate::fsutil::version(text.as_bytes())
    }

    pub(super) fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.dir.join(rel)).unwrap()
    }
}

impl Drop for Libs {
    fn drop(&mut self) {
        self.state.close_dbs();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn nothing_is_open_until_the_user_says_so() {
    let l = Libs::new("mcp-off");
    l.write("one/a.md", "x");
    lock(&l.state.config).mcp_access.clear();
    assert!(l.err("list_libraries", json!({})).contains("No library is open"));
    assert!(l.err("read_file", json!({ "library": 1, "path": "a.md" })).contains("no open library"));
    {
        let mut c = lock(&l.state.config);
        c.mcp_enabled = false;
        c.mcp_access = vec![McpAccess { root: 1, write: true }];
    }
    for d in defs::all() {
        assert_eq!(l.err(d.name, json!({})), OFF, "{}", d.name);
    }
    let old: Config = serde_json::from_str(r#"{"roots":[],"theme":"dark"}"#).unwrap();
    assert!(!old.mcp_enabled && !old.mcp_run_code && old.mcp_access.is_empty());
}

#[test]
fn the_lowest_access_counts() {
    let l = Libs::new("mcp-access");
    l.write("one/a.md", "secretword open");
    let v = l.write("two/b.md", "secretword read");
    l.write("three/c.md", "secretword closed");
    l.write("one/private/d.md", "secretword nested, see [[a]]");
    l.ok("read_file", json!({ "library": 2, "path": "b.md" }));
    for (tool, args) in [
        ("write_file", json!({ "library": 2, "path": "b.md", "content": "", "version": v })),
        ("create_file", json!({ "library": 2, "path": "new.md", "content": "" })),
        ("create_folder", json!({ "library": 2, "path": "new" })),
        ("move_entry", json!({ "library": 2, "path": "b.md", "new_path": "c.md" })),
        ("delete_entry", json!({ "library": 2, "path": "b.md" })),
        ("update_file_info", json!({ "library": 2, "path": "b.md", "tags": ["x"] })),
        ("add_task", json!({ "library": 2, "path": "b.md", "text": "x" })),
        ("write_binary", json!({ "library": 2, "path": "x.bin", "data": "AA==" })),
        ("create_sheet", json!({ "library": 2, "path": "x.csv", "sheets": [{ "rows": [] }] })),
        ("restore_version", json!({ "library": 2, "path": "b.md", "id": 1 })),
    ] {
        assert!(l.err(tool, args).contains("reading only"), "{tool}");
    }
    assert_eq!(l.read("two/b.md"), "secretword read");
    assert!(l.err("read_file", json!({ "library": 3, "path": "c.md" })).contains("no open library"));
    // Library 4 is closed, and stays so when it is reached through library 1.
    for (tool, args) in [
        ("read_file", json!({ "library": 1, "path": "private/d.md" })),
        ("list_files", json!({ "library": 1, "path": "private" })),
        ("create_file", json!({ "library": 1, "path": "private/e.md", "content": "" })),
        ("move_entry", json!({ "library": 1, "path": "a.md", "new_path": "private/a.md" })),
        ("list_versions", json!({ "library": 1, "path": "private/d.md" })),
    ] {
        assert!(l.err(tool, args).contains("not open"), "{tool}");
    }
    let listed = l.ok("list_files", json!({ "library": 1, "recursive": true })).to_string();
    assert!(listed.contains("a.md") && !listed.contains("private"), "{listed}");
    let found = l.ok("search", json!({ "query": "secretword" })).to_string();
    assert!(found.contains("a.md") && found.contains("b.md") && !found.contains("c.md") && !found.contains("d.md"), "{found}");
    let info = l.ok("get_file_info", json!({ "library": 1, "path": "a.md" }));
    assert_eq!(info["linked_from"], json!([]), "a link from a closed note is not told");
}

#[test]
fn a_folder_with_another_library_in_it_stays() {
    let l = Libs::new("mcp-nested");
    lock(&l.state.config).mcp_access.push(McpAccess { root: 4, write: true });
    for (tool, args) in [("delete_entry", json!({ "library": 1, "path": "private" })), ("move_entry", json!({ "library": 1, "path": "private", "new_path": "x" }))] {
        assert!(l.err(tool, args).contains("Another library"), "{tool}");
    }
}

#[test]
fn paths_stay_in_the_library_and_out_of_hidden_folders() {
    let l = Libs::new("mcp-paths");
    l.write("one/.git/hooks/pre-commit", "x");
    l.write("one/node_modules/m/a.js", "x");
    l.write("one/build", "a file, not a folder");
    for path in ["../two/b.md", "a/../../two", "..", ".git/hooks/pre-commit", ".GIT/config", ".notedeck/index.db", "x/.hidden/a.md", "node_modules/m/a.js", "Node_Modules/m/a.js", "~$lock.docx"] {
        for tool in ["read_file", "delete_entry"] {
            l.err(tool, json!({ "library": 1, "path": path }));
        }
        l.err("create_file", json!({ "library": 1, "path": path, "content": "x" }));
        l.err("create_folder", json!({ "library": 1, "path": path }));
    }
    assert_eq!(l.read("one/.git/hooks/pre-commit"), "x");
    l.ok("read_file", json!({ "library": 1, "path": "build" }));
    // An absolute path is read as one inside the library, or refused.
    let outside = l.dir.join("two/b.md").to_string_lossy().into_owned();
    l.err("read_file", json!({ "library": 1, "path": outside }));
    #[cfg(windows)]
    for path in ["a.md:stream", "a.md.", "a.md ", "NUL", "com1.txt", "sub/aux.md"] {
        l.err("create_file", json!({ "library": 1, "path": path, "content": "x" }));
    }
    for bad in ["", "/"] {
        l.err("delete_entry", json!({ "library": 1, "path": bad }));
        l.err("move_entry", json!({ "library": 1, "path": bad, "new_path": "x" }));
    }
}

#[cfg(unix)]
#[test]
fn links_do_not_open_other_places() {
    let l = Libs::new("mcp-links");
    l.write("three/c.md", "x");
    l.write("one/.git/config", "x");
    std::os::unix::fs::symlink(l.dir.join("three"), l.dir.join("one/out")).unwrap();
    std::os::unix::fs::symlink(l.dir.join("one/.git"), l.dir.join("one/repo")).unwrap();
    l.err("read_file", json!({ "library": 1, "path": "out/c.md" }));
    l.err("read_file", json!({ "library": 1, "path": "repo/config" }));
    assert!(!l.ok("list_files", json!({ "library": 1 })).to_string().contains("out"));
}

#[test]
fn a_file_is_only_changed_from_the_version_that_was_read() {
    let l = Libs::new("mcp-version");
    let made = l.ok("create_file", json!({ "library": 1, "path": "new/a.md", "content": "one\r\ntwo\r\ntwo\r\n" }));
    assert!(l.err("create_file", json!({ "library": 1, "path": "new/a.md", "content": "" })).contains("already exists"));
    let v = made["version"].clone();
    assert_eq!(l.ok("read_file", json!({ "library": 1, "path": "new/a.md" }))["version"], v);
    let edit = |v: &Value, old: &str, new: &str, all: bool| json!({ "library": 1, "path": "new/a.md", "version": v, "edits": [{ "old_text": old, "new_text": new, "replace_all": all }] });
    assert!(l.err("edit_file", edit(&v, "two", "2", false)).contains("2 times"));
    assert!(l.err("edit_file", edit(&v, "three", "3", false)).contains("not in the file"));
    let v2 = l.ok("edit_file", edit(&v, "one\ntwo\n", "1\nx\n", false))["version"].clone();
    assert_eq!(l.read("one/new/a.md"), "1\r\nx\r\ntwo\r\n", "Windows line breaks stay");
    // Someone else saves: nothing may be written over that.
    l.write("one/new/a.md", "theirs");
    for (tool, args) in [
        ("edit_file", edit(&v2, "x", "y", true)),
        ("write_file", json!({ "library": 1, "path": "new/a.md", "content": "mine", "version": v2 })),
        ("write_binary", json!({ "library": 1, "path": "new/a.md", "data": "AA==", "version": v2 })),
    ] {
        assert!(l.err(tool, args).contains("not the file's version now"), "{tool}");
    }
    assert_eq!(l.read("one/new/a.md"), "theirs");
    // A file that is gone is not made again by a save.
    fs::remove_file(l.dir.join("one/new/a.md")).unwrap();
    assert!(l.err("write_file", json!({ "library": 1, "path": "new/a.md", "content": "mine", "version": v2 })).contains("There is no"));
}

#[test]
fn what_was_replaced_can_be_restored() {
    let l = Libs::new("mcp-history");
    let v = l.write("one/a.md", "first");
    l.ok("write_file", json!({ "library": 1, "path": "a.md", "content": "second", "version": v }));
    let versions = l.ok("list_versions", json!({ "library": 1, "path": "a.md" }));
    let id = versions["earlier_versions"][0]["id"].clone();
    assert_eq!(l.text("read_version", json!({ "library": 1, "path": "a.md", "id": id })), "first");
    l.write("one/b.md", "other");
    l.err("read_version", json!({ "library": 1, "path": "b.md", "id": id }));
    l.err("restore_version", json!({ "library": 1, "path": "a.md", "id": id }));
    l.ok("restore_version", json!({ "library": 1, "path": "a.md", "id": id, "version": versions["version"] }));
    assert_eq!(l.read("one/a.md"), "first");
}

/// The history keeps one version in five minutes of the user's own saves. What an AI client
/// replaces is always kept, also in the app, where both use the same history.
#[test]
fn work_of_the_last_minutes_is_kept_before_a_client_replaces_it() {
    let l = Libs::new("mcp-recent");
    l.write("one/a.md", "v1");
    let loc = l.state.loc(1).unwrap();
    let user = || commands::keeper(&l.state, 1).unwrap();
    user().save(&loc, "a.md", b"v2", None).unwrap();
    user().save(&loc, "a.md", b"v3", None).unwrap(); // v2 is not kept: too soon
    let v = crate::fsutil::version(b"v3");
    l.ok("write_file", json!({ "library": 1, "path": "a.md", "content": "ai", "version": v }));
    let key = crate::history::library_key(&l.state.root_string(1).unwrap()).unwrap();
    let kept: Vec<Vec<u8>> = l.state.history.list(&key, "a.md").unwrap().iter().map(|h| l.state.history.read(h.id).unwrap()).collect();
    assert_eq!(kept, [b"v3".to_vec(), b"v1".to_vec()]);

    let note = |text: &str| {
        let db = l.state.db(1).unwrap();
        commands::save_note_sync(&db, &user(), &l.state.meta_root(1).unwrap(), "a.md", text, false).unwrap();
    };
    for text in ["n1", "n2", "n3"] {
        note(text);
    }
    l.ok("update_file_info", json!({ "library": 1, "path": "a.md", "note": "ai" }));
    let newest = l.state.history.list_note(&key, "a.md").unwrap()[0].id;
    assert_eq!(l.state.history.read(newest).unwrap(), b"n3");
}

#[test]
fn unsaved_text_in_a_window_is_safe() {
    let mut l = Libs::new("mcp-unsaved");
    let v = l.write("one/sub/a.md", "- [ ] x\n");
    let task = l.ok("list_tasks", json!({ "library": 1 }))["tasks"][0]["ref"].clone();
    l.unsaved.insert(crate::unsaved::on_disk(&l.state, 1, "sub/a.md").unwrap());
    for (tool, args) in [
        ("write_file", json!({ "library": 1, "path": "sub/a.md", "content": "y", "version": v })),
        ("edit_file", json!({ "library": 1, "path": "sub/a.md", "version": v, "edits": [{ "old_text": "x", "new_text": "y" }] })),
        ("move_entry", json!({ "library": 1, "path": "sub", "new_path": "other" })),
        ("delete_entry", json!({ "library": 1, "path": "sub" })),
        ("update_file_info", json!({ "library": 1, "path": "sub/a.md", "properties": { "a": 1 } })),
        ("add_task", json!({ "library": 1, "path": "sub/a.md", "text": "z" })),
        ("update_task", json!({ "ref": task, "done": true })),
    ] {
        assert!(l.err(tool, args).contains("unsaved"), "{tool}");
    }
    assert_eq!(l.read("one/sub/a.md"), "- [ ] x\n");
    l.ok("read_file", json!({ "library": 1, "path": "sub/a.md" }));
}

#[test]
fn moving_renames_and_updates_links_but_replaces_nothing() {
    let l = Libs::new("mcp-move");
    l.write("one/a.md", "text");
    l.write("one/b.md", "see [[a]]");
    l.write("one/taken/c.md", "x");
    l.ok("search", json!({ "query": "text" })); // indexes the library
    assert!(l.err("move_entry", json!({ "library": 1, "path": "a.md", "new_path": "taken/c.md" })).contains("already exists"));
    assert!(l.err("move_entry", json!({ "library": 1, "path": "a.md", "new_path": "b.md" })).contains("already exists"));
    l.err("move_entry", json!({ "library": 1, "path": "taken", "new_path": "taken/in" }));
    let r = l.ok("move_entry", json!({ "library": 1, "path": "a.md", "new_path": "deep/er/z.md" }));
    assert_eq!((r["moved_to"].as_str(), r["updated_links"].as_u64()), (Some("deep/er/z.md"), Some(1)));
    assert_eq!(l.read("one/deep/er/z.md"), "text");
    assert!(l.read("one/b.md").contains("z"), "{}", l.read("one/b.md"));
    let found = l.ok("search", json!({ "query": "text", "library": 1 })).to_string();
    assert!(found.contains("deep/er/z.md") && !found.contains("\"a.md\""), "{found}");
}

#[test]
fn deleting_goes_to_the_trash() {
    let l = Libs::new("mcp-delete");
    l.write("one/a.md", "text");
    let gone = std::cell::RefCell::new(Vec::new());
    let ctx = Ctx::new(&l.state, HashSet::new(), None);
    let r = files::delete_with(&ctx, json!({ "library": 1, "path": "a.md" }), |p| {
        gone.borrow_mut().push(p.file_name().unwrap().to_owned());
        fs::remove_file(p).map_err(e)
    });
    assert!(r.is_ok());
    assert_eq!(gone.into_inner(), ["a.md"]);
    assert_eq!(l.ok("search", json!({ "query": "text" }))["results"], json!([]));
}

#[test]
fn text_is_not_written_into_files_of_other_formats() {
    let l = Libs::new("mcp-formats");
    for path in ["a.docx", "a.pptx", "a.pdf", "a.xlsx", "a.png", "a.doc"] {
        assert!(l.err("create_file", json!({ "library": 1, "path": path, "content": "x" })).contains("not a text file"), "{path}");
    }
    l.err("create_file", json!({ "library": 1, "path": "a.ipynb", "content": "{}" }));
    fs::write(l.dir.join("one/latin.txt"), b"caf\xe9").unwrap();
    let v = l.ok("read_file", json!({ "library": 1, "path": "latin.txt" }))["version"].clone();
    l.err("write_file", json!({ "library": 1, "path": "latin.txt", "content": "x", "version": v }));
    let made = l.ok("write_binary", json!({ "library": 1, "path": "img/dot.png", "data": "iVBORw0KGgo=" }));
    l.err("write_binary", json!({ "library": 1, "path": "img/dot.png", "data": "AAAA" }));
    let r = l.call("read_file", json!({ "library": 1, "path": "img/dot.png" }));
    assert_eq!(r.parts[1], Part::Image("iVBORw0KGgo=".into(), "image/png".into()));
    l.ok("write_binary", json!({ "library": 1, "path": "img/dot.png", "data": "AAAA", "version": made["version"] }));
}

#[test]
fn long_files_come_in_parts() {
    let l = Libs::new("mcp-long");
    let text: String = (0..20_000).map(|i| format!("line {i}\n")).collect();
    l.write("one/long.txt", &text);
    let (mut back, mut offset) = (String::new(), 1);
    loop {
        let args = json!({ "library": 1, "path": "long.txt", "offset": offset });
        back.push_str(&l.text("read_file", args.clone()));
        match l.ok("read_file", args)["next_offset"].as_u64() {
            Some(n) => offset = n,
            None => break,
        }
    }
    assert!(back == text);
    assert_eq!(l.text("read_file", json!({ "library": 1, "path": "long.txt", "offset": 3, "limit": 2 })), "line 2\nline 3\n");
}

#[test]
fn sheets_are_made_read_and_changed() {
    let l = Libs::new("mcp-sheets");
    for (path, sheet) in [("a.xlsx", "Data"), ("a.csv", "")] {
        let mut s = json!({ "rows": [["Name", "Amount"], ["Tea, green", 3], [null, 4.5]] });
        if !sheet.is_empty() {
            s["name"] = sheet.into();
        }
        l.ok("create_sheet", json!({ "library": 1, "path": path, "sheets": [s] }));
        let read = l.ok("read_sheet", json!({ "library": 1, "path": path }));
        assert_eq!(l.text("read_sheet", json!({ "library": 1, "path": path })), "row\tA\tB\n1\tName\tAmount\n2\tTea, green\t3\n3\t\t4.5\n", "{path}");
        l.ok("edit_sheet", json!({ "library": 1, "path": path, "version": read["version"], "cells": [{ "cell": "B2", "value": 7 }, { "cell": "A3", "value": "Milk" }] }));
        assert_eq!(l.text("read_sheet", json!({ "library": 1, "path": path, "range": "A2:B3" })), "row\tA\tB\n2\tTea, green\t7\n3\tMilk\t4.5\n");
        l.err("edit_sheet", json!({ "library": 1, "path": path, "version": read["version"], "cells": [{ "cell": "A1", "value": 1 }] }));
    }
    let v = l.ok("read_sheet", json!({ "library": 1, "path": "a.xlsx" }))["version"].clone();
    l.ok("edit_sheet", json!({ "library": 1, "path": "a.xlsx", "version": v, "cells": [{ "cell": "B4", "value": "=SUM(B2:B3)" }] }));
    assert_eq!(l.ok("read_sheet", json!({ "library": 1, "path": "a.xlsx" }))["formulas"]["B4"], "=SUM(B2:B3)");
    for name in ["a/b", "", "x".repeat(32).as_str()] {
        l.err("create_sheet", json!({ "library": 1, "path": "b.xlsx", "sheets": [{ "name": name, "rows": [] }] }));
    }
}

#[test]
fn notebook_cells_are_changed() {
    let l = Libs::new("mcp-notebook");
    let v = l.ok("create_file", json!({ "library": 1, "path": "n.ipynb", "content": "" }))["version"].clone();
    let change = |v: &Value, c: Value| json!({ "library": 1, "path": "n.ipynb", "version": v, "changes": c });
    let v = l.ok("edit_notebook", change(&v, json!([
        { "action": "replace", "index": 0, "source": "print(1)\nprint(2)" },
        { "action": "insert", "index": 0, "cell_type": "markdown", "source": "# Title" },
        { "action": "insert", "index": 2, "source": "x = 1" },
    ])))["version"].clone();
    let text = l.text("read_notebook", json!({ "library": 1, "path": "n.ipynb" }));
    assert_eq!(text, "--- cell 0 (markdown) ---\n# Title\n--- cell 1 (code) ---\nprint(1)\nprint(2)\n--- cell 2 (code) ---\nx = 1\n");
    assert!(l.err("edit_notebook", change(&v, json!([{ "action": "delete", "index": 0 }, { "action": "delete", "index": 9 }]))).contains("Nothing was changed"));
    l.ok("edit_notebook", change(&v, json!([{ "action": "delete", "index": 0 }])));
    assert_eq!(l.ok("read_notebook", json!({ "library": 1, "path": "n.ipynb" }))["cells"], 2);
}

#[test]
fn details_are_set_and_read() {
    let l = Libs::new("mcp-info");
    l.write("one/a.md", "text\n");
    l.write("one/b.md", "see [[a]]\n");
    l.ok("update_file_info", json!({ "library": 1, "path": "a.md", "tags": ["#work"], "favorite": true, "note": "my note", "properties": { "status": "done" } }));
    let info = l.ok("get_file_info", json!({ "library": 1, "path": "a.md" }));
    assert_eq!((&info["tags"], &info["favorite"], &info["note"], &info["properties"]["status"]), (&json!(["work"]), &json!(true), &json!("my note"), &json!("done")));
    assert_eq!(info["linked_from"][0]["path"], "b.md");
    assert!(l.read("one/a.md").contains("status: done"));
    l.ok("update_file_info", json!({ "library": 1, "path": "a.md", "favorite": false, "properties": { "status": null } }));
    let info = l.ok("get_file_info", json!({ "library": 1, "path": "a.md" }));
    assert_eq!((&info["tags"], &info["favorite"], &info["properties"]), (&json!(["work"]), &json!(false), &json!({})));
    l.err("update_file_info", json!({ "library": 1, "path": "a.md" }));
}

#[test]
fn tasks_are_listed_added_and_ticked() {
    let l = Libs::new("mcp-tasks");
    l.write("one/t.md", "# Plan\n\n- [ ] first\n- [x] old\n");
    l.write("one/private/p.md", "- [ ] closed\n");
    l.ok("add_task", json!({ "library": 1, "path": "t.md", "text": "call Ann", "due": "2020-01-02" }));
    let list = l.ok("list_tasks", json!({ "library": 1 }));
    let names: Vec<&str> = list["tasks"].as_array().unwrap().iter().map(|t| t["text"].as_str().unwrap()).collect();
    assert_eq!(names, ["call Ann", "first"]);
    let task = list["tasks"][0]["ref"].clone();
    let now = l.ok("update_task", json!({ "ref": task, "text": "call Bob", "due": null, "done": true }))["task"].clone();
    assert_eq!((&now["text"], &now["done"], &now["due"]), (&json!("call Bob"), &json!(true), &Value::Null));
    assert_eq!(l.read("one/t.md"), "# Plan\n\n- [ ] first\n- [x] old\n- [x] call Bob\n");
    // The other task's reference is older than the note now, but it is still clear which one it is.
    l.ok("update_task", json!({ "ref": list["tasks"][1]["ref"], "done": true }));
    assert!(l.err("update_task", json!({ "ref": task, "done": true })).contains("List the tasks again"));
    let mut elsewhere = task.clone();
    elsewhere["path"] = "private/p.md".into();
    assert!(l.err("update_task", json!({ "ref": elsewhere, "done": true })).contains("not open"));
    l.write("one/code.md", "```\nopen");
    assert!(l.err("add_task", json!({ "library": 1, "path": "code.md", "text": "x" })).contains("not be read as a task"));
    for bad in ["", "a\nb"] {
        l.err("add_task", json!({ "library": 1, "path": "t.md", "text": bad }));
    }
}

#[test]
fn the_daily_note_needs_access_to_its_library() {
    let l = Libs::new("mcp-daily");
    lock(&l.state.config).daily_root = 1;
    let r = l.ok("daily_note", json!({ "date": "2024-02-29", "append": "- [ ] leap" }));
    assert_eq!(r["path"], "Daily/2024-02-29.md");
    assert_eq!(l.read("one/Daily/2024-02-29.md"), "- [ ] leap\n");
    l.err("daily_note", json!({ "date": "2023-02-29" }));
    l.ok("add_task", json!({ "text": "today" }));
    for (root, why) in [(2, "reading only"), (3, "not open")] {
        lock(&l.state.config).daily_root = root;
        assert!(l.err("daily_note", json!({})).contains(why));
    }
    assert!(!l.dir.join("two/Daily").exists() && !l.dir.join("three/Daily").exists());
}

#[test]
fn code_runs_only_with_its_own_switch() {
    let l = Libs::new("mcp-run");
    l.write("one/a.tex", "x");
    for tool in ["run_notebook", "compile_latex"] {
        assert!(l.err(tool, json!({ "library": 1, "path": "a.tex" })).contains("switched off"), "{tool}");
    }
    assert_eq!(defs::all().iter().filter(|d| d.runs_code).count(), 2);
}

#[test]
fn wrong_arguments_are_said() {
    let l = Libs::new("mcp-args");
    l.write("one/a.md", "x");
    assert!(l.err("read_file", json!({ "library": 1, "path": "a.md", "ofset": 3 })).contains("ofset"));
    assert!(l.err("read_file", json!({ "library": 1 })).contains("path"));
    assert!(l.err("edit_file", json!({ "library": 1, "path": "a.md", "version": "x", "edits": [{ "old_text": 1, "new_text": "" }] })).contains("edits[0].old_text"));
    assert!(l.err("read_file", json!({ "path": "a.md" })).contains("Say which library"));
    l.ok("read_file", json!({ "library": "1", "path": "a.md" }));
    assert!(l.err("nothing", json!({})).contains("no tool"));
}

#[test]
fn settings_change_one_library_at_a_time() {
    let l = Libs::new("mcp-settings");
    let mut c = Config { mcp_access: vec![], ..lock(&l.state.config).clone() };
    let set = |c: &mut Config, root, level: &str| change_settings(c, None, None, None, Some(AccessChange { root, level: level.into() }));
    set(&mut c, 1, "write").unwrap();
    set(&mut c, 1, "read").unwrap();
    set(&mut c, 2, "read").unwrap();
    set(&mut c, 2, "none").unwrap();
    assert_eq!(c.mcp_access, [McpAccess { root: 1, write: false }]);
    assert!(set(&mut c, 9, "read").is_err() && set(&mut c, 1, "all").is_err());
    let s = setup_for(r"C:\Program Files\NoteDeck\notedeck.exe");
    let v: Value = serde_json::from_str(&s.json).unwrap();
    assert_eq!(v["mcpServers"]["notedeck"]["command"], r"C:\Program Files\NoteDeck\notedeck.exe");
}

/// With the app running, a call goes to the app or fails: it may hold unsaved text.
#[test]
fn a_running_app_is_never_gone_around() {
    let l = Libs::new("mcp-running");
    let v = l.write("one/a.md", "old");
    let dirs = crate::state::AppDirs { config: l.dir.join("config"), data: l.dir.join("data2"), cache: l.dir.join("cache2") };
    fs::create_dir_all(&dirs.config).unwrap();
    fs::write(dirs.config.join("config.json"), serde_json::to_string(&*lock(&l.state.config)).unwrap()).unwrap();
    let write = |text: &str, v: &str| server::answer(&dirs, "write_file", json!({ "library": 1, "path": "a.md", "content": text, "version": v }));
    let held = crate::spool::app_lock(&crate::spool::dir(&dirs.config)).unwrap();
    assert!(write("new", &v).error);
    assert_eq!(l.read("one/a.md"), "old");
    drop(held);
    let r = write("new", &v);
    assert!(!r.error, "{r:?}");
    assert_eq!(l.read("one/a.md"), "new");
}

#[test]
fn long_documents_and_lines_can_be_read_to_the_end() {
    let l = Libs::new("mcp-long-doc");
    let text: String = (0..4000).map(|i| format!("Paragraph number {i} with some words in it.\n\n")).collect();
    l.ok("create_document", json!({ "library": 1, "path": "big.docx", "markdown": text }));
    l.write("one/min.json", &"\u{e9}[1,2]".repeat(20_000));
    let whole = |path: &str| {
        let (mut back, mut offset) = (String::new(), 1);
        loop {
            let args = json!({ "library": 1, "path": path, "offset": offset });
            back.push_str(&l.text("read_file", args.clone()));
            match l.ok("read_file", args)["next_offset"].as_u64() {
                Some(n) => offset = n,
                None => return back,
            }
        }
    };
    let doc = whole("big.docx");
    assert_eq!((doc.lines().next(), doc.lines().count()), (Some("big"), 4001), "the title, then every paragraph");
    assert_eq!(doc.lines().last(), Some("Paragraph number 3999 with some words in it."));
    assert!(whole("min.json") == l.read("one/min.json"));
}

#[test]
fn documents_are_read_with_their_structure() {
    let l = Libs::new("mcp-structure");
    let md = "# One\n\nHello **bold** & text\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n# Two\n\nLast";
    for ext in ["docx", "pptx"] {
        let path = format!("d.{ext}");
        l.ok("create_document", json!({ "library": 1, "path": path, "markdown": md }));
        let text = l.text("read_file", json!({ "library": 1, "path": path }));
        for line in ["Hello bold & text", "a\tb", "1\t2", "Last"] {
            assert!(text.lines().any(|x| x == line), "{ext}: {line}\n{text}");
        }
        assert_eq!(text.contains("--- slide 2 ---"), ext == "pptx", "{text}");
    }
}

#[test]
fn a_replaced_text_keeps_its_line_breaks_and_mark() {
    let l = Libs::new("mcp-crlf");
    let v = l.write("one/a.txt", "\u{feff}a\r\nb\r\n");
    let v = l.ok("write_file", json!({ "library": 1, "path": "a.txt", "content": "x\ny\n", "version": v }))["version"].clone();
    assert_eq!(l.read("one/a.txt"), "\u{feff}x\r\ny\r\n");
    assert_eq!(l.ok("read_file", json!({ "library": 1, "path": "a.txt" }))["version"], v);
}

#[test]
fn old_results_are_not_passed_off_as_new() {
    let l = Libs::new("mcp-stale");
    let v = l.ok("create_sheet", json!({ "library": 1, "path": "a.xlsx", "sheets": [{ "rows": [[1], [2], ["=SUM(A1:A2)"]] }] }))["version"].clone();
    let r = l.ok("edit_sheet", json!({ "library": 1, "path": "a.xlsx", "version": v, "cells": [{ "cell": "A1", "value": 5 }] }));
    assert!(r["about_formulas"].is_string());
    assert!(l.ok("read_sheet", json!({ "library": 1, "path": "a.xlsx" }))["about_formulas"].is_string());
    assert!(l.text("read_sheet", json!({ "library": 1, "path": "a.xlsx" })).contains("=SUM(A1:A2)"));

    let rows: Vec<Vec<usize>> = (0..450).map(|i| vec![i]).collect();
    l.ok("create_sheet", json!({ "library": 1, "path": "b.csv", "sheets": [{ "rows": rows }] }));
    let (mut args, mut seen) = (json!({ "library": 1, "path": "b.csv" }), 0);
    loop {
        seen += l.text("read_sheet", args.clone()).lines().count() - 1;
        let next = l.ok("read_sheet", args.clone())["next_range"].clone();
        if next.is_null() {
            break;
        }
        args["range"] = next;
    }
    assert_eq!(seen, 450);

    let nb = "{\"cells\":[{\"cell_type\":\"code\",\"id\":\"a\",\"metadata\":{},\"execution_count\":1,\"source\":\"print(1)\",\"outputs\":[{\"output_type\":\"stream\",\"name\":\"stdout\",\"text\":\"1\"}]}],\"metadata\":{},\"nbformat\":4,\"nbformat_minor\":5}";
    let v = l.write("one/n.ipynb", nb);
    l.ok("edit_notebook", json!({ "library": 1, "path": "n.ipynb", "version": v, "changes": [{ "action": "replace", "index": 0, "source": "print(2)" }] }));
    assert_eq!(l.text("read_notebook", json!({ "library": 1, "path": "n.ipynb" })), "--- cell 0 (code) ---\nprint(2)\n");
}

#[test]
fn history_is_back_with_the_file() {
    let l = Libs::new("mcp-returned");
    let v = l.write("one/a.md", "first");
    l.ok("write_file", json!({ "library": 1, "path": "a.md", "content": "second", "version": v }));
    let aside = l.dir.join("trash.md");
    let ctx = Ctx::new(&l.state, HashSet::new(), None);
    files::delete_with(&ctx, json!({ "library": 1, "path": "a.md" }), |p| fs::rename(p, &aside).map_err(e)).unwrap();
    let gone = l.ok("list_versions", json!({ "library": 1, "path": "a.md" }));
    assert!(gone["note"].as_str().unwrap().contains("system trash"));
    std::thread::sleep(Duration::from_millis(1100)); // a file is only taken as returned after its deletion
    fs::rename(&aside, l.dir.join("one/a.md")).unwrap();
    assert_eq!(l.ok("list_versions", json!({ "library": 1, "path": "a.md" }))["earlier_versions"].as_array().unwrap().len(), 1);
}

#[test]
fn a_move_updates_links_only_where_the_client_may_write() {
    let l = Libs::new("mcp-side");
    l.write("one/target.md", "x");
    l.write("one/open.md", "[[target]]");
    let closed = "[[target]] and [t](../target.md)";
    l.write("one/private/s.md", closed);
    l.ok("search", json!({ "query": "x", "library": 1 }));
    commands::save_note_sync(&l.state.db(1).unwrap(), &commands::keeper(&l.state, 1).unwrap(), &l.dir.join("one"), "private/s.md", "[t](../target.md)", false).unwrap();
    let r = l.ok("move_entry", json!({ "library": 1, "path": "target.md", "new_path": "renamed.md" }));
    assert_eq!(r["updated_links"], 1, "and the number does not tell of the closed note");
    assert_eq!((l.read("one/private/s.md").as_str(), l.read("one/open.md").as_str()), (closed, "[[renamed]]"));
    let db = l.state.db(1).unwrap();
    assert_eq!(crate::db::get_file_note(&lock(&db), "private/s.md").unwrap(), "[t](../target.md)");
}

#[test]
fn a_search_does_not_tell_of_closed_files() {
    let l = Libs::new("mcp-count");
    for i in 0..60 {
        l.write(&format!("one/f{i}.md"), "padpad");
    }
    l.write("one/private/pw.md", "hunter2xyz");
    for i in 0..70 {
        l.write(&format!("one/private/plan{i}.md"), "crowd");
    }
    l.write("one/plan-visible-with-a-long-name.md", "crowd");
    let search = |q: &str| l.ok("search", json!({ "query": q, "library": 1 }));
    assert_eq!(search("padpad OR hunter2xyz"), search("padpad OR hunter9zzz"));
    for q in ["plan", "crowd"] {
        let r = search(q);
        assert_eq!((r["results"].as_array().unwrap().len(), &r["more"]), (1, &Value::Null), "{q}: {r}");
    }
}

#[test]
fn a_closed_library_that_is_gone_stays_closed() {
    let l = Libs::new("mcp-unplugged");
    lock(&l.state.config).mcp_access.push(McpAccess { root: 4, write: true });
    let v = l.write("one/private/s.md", "secret");
    l.ok("write_file", json!({ "library": 1, "path": "private/s.md", "content": "new", "version": v }));
    lock(&l.state.config).mcp_access.retain(|a| a.root != 4);
    l.state.close_dbs();
    fs::rename(l.dir.join("one/private"), l.dir.join("unplugged")).unwrap();
    assert!(l.err("list_versions", json!({ "library": 1, "path": "private/s.md" })).contains("not open"));
    assert!(l.err("create_folder", json!({ "library": 1, "path": "private" })).contains("not open"));
}

#[test]
fn a_closed_template_is_not_copied_into_an_open_note() {
    let l = Libs::new("mcp-template");
    l.write("three/t.md", "secret");
    l.write("one/t.md", "# Day\n");
    {
        let mut c = lock(&l.state.config);
        (c.daily_root, c.template_root, c.daily_template) = (1, 3, "t.md".into());
    }
    assert!(l.err("daily_note", json!({ "date": "2020-01-01" })).contains("template"));
    assert!(!l.dir.join("one/Daily").exists());
    lock(&l.state.config).template_root = 1;
    assert_eq!(l.text("daily_note", json!({ "date": "2020-01-01" })), "# Day\n");
}

#[test]
fn a_file_is_known_by_its_real_name() {
    let l = Libs::new("mcp-case");
    let v = l.write("one/Sub/a.md", "first");
    l.write("one/b.md", "[[a]]");
    if !l.dir.join("ONE").exists() {
        return; // this file system tells upper and lower case apart
    }
    l.ok("update_file_info", json!({ "library": 1, "path": "Sub/a.md", "tags": ["work"] }));
    let r = l.ok("write_file", json!({ "library": 1, "path": "sub/A.MD", "content": "second", "version": v }));
    assert_eq!(r["saved"], "Sub/a.md");
    assert_eq!(l.ok("list_versions", json!({ "library": 1, "path": "Sub/a.md" }))["earlier_versions"].as_array().unwrap().len(), 1);
    let r = l.ok("move_entry", json!({ "library": 1, "path": "SUB/A.md", "new_path": "c.md" }));
    assert_eq!((&r["moved_to"], &r["updated_links"]), (&json!("c.md"), &json!(1)));
    assert_eq!(l.ok("get_file_info", json!({ "library": 1, "path": "c.md" }))["tags"], json!(["work"]));
    assert_eq!(l.ok("move_entry", json!({ "library": 1, "path": "c.md", "new_path": "C.md" }))["moved_to"], "C.md");
    assert!(fs::read_dir(l.dir.join("one")).unwrap().any(|f| f.unwrap().file_name() == "C.md"));
}

#[test]
fn a_refused_property_changes_nothing() {
    let l = Libs::new("mcp-props");
    l.write("one/a.md", "x");
    l.err("update_file_info", json!({ "library": 1, "path": "a.md", "tags": ["t"], "properties": { "a": 1, "b": [1] } }));
    assert_eq!(l.read("one/a.md"), "x");
}

/// Two clients start two processes. `File::lock` keeps handles apart, so threads stand for them.
#[test]
fn of_two_clients_one_wins_and_no_task_is_lost() {
    let l = Libs::new("mcp-two");
    let dirs = crate::state::AppDirs { config: l.dir.join("config"), data: l.dir.join("data2"), cache: l.dir.join("cache2") };
    fs::create_dir_all(&dirs.config).unwrap();
    let settings = dirs.config.join("config.json");
    fs::write(&settings, serde_json::to_string(&*lock(&l.state.config)).unwrap()).unwrap();
    l.write("one/tasks.md", "- [ ] zero\n");
    for round in 0..8 {
        let v = l.write("one/a.md", &format!("old {round}"));
        let won: usize = std::thread::scope(|s| {
            let runs: Vec<_> = (0..4)
                .map(|i| {
                    let (dirs, v) = (&dirs, &v);
                    s.spawn(move || {
                        let task = server::answer(dirs, "add_task", json!({ "library": 1, "path": "tasks.md", "text": format!("task {round} {i}") }));
                        assert!(!task.error, "{task:?}");
                        !server::answer(dirs, "write_file", json!({ "library": 1, "path": "a.md", "content": format!("{round} {i}"), "version": v })).error
                    })
                })
                .collect();
            runs.into_iter().map(|r| r.join().unwrap() as usize).sum()
        });
        assert_eq!(won, 1, "round {round}");
    }
    assert_eq!(l.read("one/tasks.md").lines().count(), 1 + 8 * 4);
    // Settings that can't be read: closed, whatever the last good copy says.
    fs::copy(&settings, dirs.config.join("config.json.bak")).unwrap();
    fs::write(&settings, "{\"roots\":[").unwrap();
    assert_eq!(server::answer(&dirs, "list_libraries", json!({})), Reply::error(OFF));
}
