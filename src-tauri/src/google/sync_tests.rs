//! The Tasks sync against the fake server and throwaway libraries. Nothing here waits: time is
//! the test clock's, and a round is run by hand.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs;
use std::sync::atomic::Ordering;
use std::sync::MutexGuard;

use notedeck_types::google::{Answer, GoogleTaskChange, Question, QuestionKind};
use notedeck_types::{Bucket, Root, TaskFilter, TaskRef};
use serde_json::{json, Value};

use super::engine::{Engine, Plan};
use super::fake::{Fake, Fault, Tasks};
use super::http::Endpoints;
use super::secrets::Secrets;
use super::store::Store;
use super::sync_store::{follow_outside, marker_of, Link, ACTIVE, PENDING};
use super::tasks_ops;
use super::tasks_sync::{decide, patch_body, Env, Field, Move, Round, GRACE};
use super::tests::{browser, builtin, Shared, TestClock, TestSettings};
use super::*;
use crate::state::AppState;
use crate::{fsutil, indexer, tasks};

struct Rig {
    tmp: PathBuf,
    state: AppState,
    fake: Fake,
    api: Arc<Mutex<Tasks>>,
    google: Google,
    clock: TestClock,
    engine: Engine,
    indexed: RefCell<HashSet<u32>>,
    busy: RefCell<HashSet<PathBuf>>,
    /// Run when the sync asks whether a note has unsaved text.
    on_busy: RefCell<Option<Box<dyn FnMut(&Google)>>>,
    crash: Cell<Option<&'static str>>,
    /// Run once when the sync reaches the point with this name.
    at: RefCell<Option<(&'static str, Box<dyn FnOnce(&Rig)>)>>,
    keyring: Shared,
    /// A second NoteDeck on the same folders: they are not this one's to delete.
    second: bool,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if !self.second {
            let _ = fs::remove_dir_all(&self.tmp);
        }
    }
}

impl Rig {
    fn new() -> Self {
        Self::with(&["a", "b"])
    }

    fn with(libs: &[&str]) -> Self {
        let tmp = std::env::temp_dir().join(format!("notedeck-gsync-{}", uuid::Uuid::new_v4()));
        let dirs: Vec<PathBuf> = libs.iter().map(|l| tmp.join(l)).collect();
        for d in &dirs {
            fs::create_dir_all(d).unwrap();
        }
        let tmp = tmp.canonicalize().unwrap();
        let dirs: Vec<PathBuf> = libs.iter().map(|l| tmp.join(l)).collect();
        let state = AppState::for_test(&tmp.join("state"), &dirs.iter().map(PathBuf::as_path).collect::<Vec<_>>());
        state.config.lock().unwrap().daily_root = 1;
        let fake = Fake::start();
        let api = fake.tasks();
        let rig = Rig::build(tmp, state, fake, api, TestClock::default(), Shared::default(), false);
        rig.google.connect(GoogleParts { tasks: true, calendar: false }, &browser).unwrap();
        for root in rig.state.roots() {
            rig.index(root.id);
        }
        rig.run(|r| {
            r.lists().unwrap();
            r.set_lists(Some("L1".into()), &["L1".into()]).unwrap();
        });
        rig
    }

    fn build(tmp: PathBuf, state: AppState, fake: Fake, api: Arc<Mutex<Tasks>>, clock: TestClock, keyring: Shared, second: bool) -> Rig {
        let google = Google::new(
            tmp.join("google"),
            Endpoints::fake(&fake.base).unwrap(),
            Box::new(clock.clone()),
            Secrets::new(Box::new(keyring.clone())),
            Box::new(TestSettings::default()),
            Some(builtin()),
            Box::new(|| {}),
        );
        state.google_data.set(tmp.join("google")).unwrap();
        Rig {
            tmp,
            state,
            fake,
            api,
            google,
            clock,
            engine: Engine::default(),
            indexed: RefCell::default(),
            busy: RefCell::default(),
            on_busy: RefCell::new(None),
            crash: Cell::new(None),
            at: RefCell::new(None),
            keyring,
            second,
        }
    }

    /// Move a library folder, as another program would.
    fn move_away(&self, lib: &str, to: impl AsRef<std::path::Path>) {
        self.state.close_dbs();
        fs::rename(self.tmp.join(lib), to).unwrap();
    }

    /// Another NoteDeck process with the same settings, data and account.
    fn another(&self) -> Rig {
        let dirs: Vec<PathBuf> = self.state.roots().iter().map(|r| PathBuf::from(&r.path)).collect();
        let state = AppState::for_test(&self.tmp.join("state2"), &dirs.iter().map(PathBuf::as_path).collect::<Vec<_>>());
        state.config.lock().unwrap().daily_root = 1;
        let other = Rig::build(self.tmp.clone(), state, self.fake.clone(), self.api.clone(), self.clock.clone(), self.keyring.clone(), true);
        for root in other.state.roots() {
            other.index(root.id);
        }
        other
    }

    fn index(&self, root: u32) {
        let dir = self.state.root_path(root).unwrap();
        indexer::index_root(&dir, &self.state.db(root).unwrap(), false);
        self.indexed.borrow_mut().insert(root);
    }

    fn env<T>(&self, work: impl FnOnce(&Env) -> T) -> T {
        let indexed = |root| self.indexed.borrow().contains(&root);
        let busy = |file: &std::path::Path| {
            if let Some(hook) = self.on_busy.borrow_mut().as_mut() {
                hook(&self.google);
            }
            self.busy.borrow().contains(file)
        };
        let told = |_: &crate::history::Keeper| {};
        let hook = |name: &'static str| {
            let due = self.at.borrow().as_ref().is_some_and(|h| h.0 == name);
            if due {
                let (_, run) = self.at.borrow_mut().take().expect("just seen");
                run(self);
            }
            self.crash.get() == Some(name)
        };
        work(&Env { google: &self.google, state: &self.state, indexed: &indexed, busy: &busy, told: &told, hook: &hook })
    }

    fn run<T>(&self, work: impl FnOnce(&Round) -> T) -> T {
        self.env(|env| work(&Round::new(env).unwrap().expect("connected")))
    }

    fn api(&self) -> MutexGuard<'_, Tasks> {
        self.api.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn sync(&self) -> Result<(), Error> {
        self.env(|env| self.engine.sync(env))
    }

    fn file(&self, path: &str) -> PathBuf {
        let (lib, rel) = path.split_once('/').unwrap();
        self.tmp.join(lib).join(rel)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.file(path)).unwrap()
    }

    /// Write a note as another program would, and let the index see it.
    fn write(&self, path: &str, text: &str) {
        let file = self.file(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
        self.reindex();
    }

    fn reindex(&self) {
        for root in self.state.roots() {
            if let Ok(dir) = self.state.root_path(root.id) {
                if dir.is_dir() {
                    let db = self.state.db(root.id).unwrap();
                    // Stamps can repeat within a test: forget them first.
                    db.lock().unwrap().execute("UPDATE files SET mtime = 0", []).unwrap();
                    indexer::index_root(&dir, &db, false);
                }
            }
        }
    }

    /// The `n`th task line of a note.
    fn task(&self, path: &str, n: usize) -> TaskRef {
        let (lib, rel) = path.split_once('/').unwrap();
        let root = self.state.roots().into_iter().find(|r| Path::new(&r.path).ends_with(lib)).unwrap().id;
        let bytes = fs::read(self.file(path)).unwrap();
        let (task, twins) = tasks::parse(rel, &String::from_utf8_lossy(&bytes)).remove(n);
        TaskRef { root, path: rel.into(), line: task.line, raw: task.raw, version: fsutil::version(&bytes), twins }
    }

    fn prepare(&self, path: &str, n: usize) -> Result<i64, String> {
        let task = self.task(path, n);
        self.run(|r| r.prepare_send(&task))
    }

    fn send(&self, path: &str, n: usize) -> i64 {
        let link = self.prepare(path, n).unwrap();
        self.sync().unwrap();
        link
    }

    fn links(&self) -> Vec<Link> {
        self.run(|r| r.local(|s| s.links(&r.sub)).unwrap())
    }

    /// The ID at the end of a note.
    fn block_of_last(&self, path: &str) -> String {
        tasks::block_of(&self.read(path)).unwrap_or_default().to_string()
    }

    /// The ID on the first task line of a note.
    fn block(&self, path: &str) -> String {
        tasks::block_of(&self.task(path, 0).raw).unwrap_or_default().to_string()
    }

    fn only_task(&self) -> Value {
        let api = self.api();
        let alive = api.alive();
        assert_eq!(alive.len(), 1, "{alive:?}");
        alive[0].clone()
    }

    fn id(&self) -> String {
        self.only_task()["id"].as_str().unwrap().to_string()
    }

    /// Somebody changes a task in Google, long enough after the last change that an incremental
    /// fetch leaves older ones out.
    fn change(&self, id: &str, fields: Value) {
        self.api().advance(600);
        self.api().change(id, fields);
    }

    fn questions(&self) -> Vec<Question> {
        let roots: Vec<Root> = self.state.roots();
        self.run(|r| tasks_ops::questions(&Store::existing(self.google.dir()).unwrap().unwrap(), &r.sub, &roots)).unwrap()
    }

    fn revision(&self, id: i64) -> String {
        self.questions().into_iter().find(|q| q.id == id).map(|q| q.revision).unwrap_or_default()
    }

    fn answer(&self, id: i64, answer: Answer) {
        let revision = self.revision(id);
        self.run(|r| r.answer(id, &revision, &answer)).unwrap();
        self.sync().unwrap();
    }

    fn notes(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out: Vec<_> = walkdir::WalkDir::new(&self.tmp)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "md") && !e.path().starts_with(self.tmp.join("state")))
            .map(|e| (e.path().to_path_buf(), fs::read(e.path()).unwrap()))
            .collect();
        out.sort();
        out
    }

    /// Every scenario ends here: once a round has run, another one writes no note and sends
    /// nothing that changes anything.
    fn settle(&self) {
        self.api().advance(600);
        self.sync().unwrap();
        self.reindex();
        self.sync().unwrap();
        let (notes, writes) = (self.notes(), self.fake.writes().len());
        self.sync().unwrap();
        self.reindex();
        self.sync().unwrap();
        assert_eq!(self.notes(), notes, "a quiet round wrote a note");
        assert_eq!(self.fake.writes()[writes..], [], "a quiet round changed something at Google");
    }

    fn later(&self, seconds: u64) {
        self.clock.ahead.fetch_add(seconds, Ordering::SeqCst);
    }
}

use std::path::Path;

/// One task sent from `a/n.md`: the rig, the task's ID in Google and in the note.
fn sent(line: &str) -> (Rig, String, String) {
    let rig = Rig::new();
    rig.write("a/n.md", &format!("# Home\n\n{line}\n- [ ] other\n"));
    rig.send("a/n.md", 0);
    let (id, block) = (rig.id(), rig.block("a/n.md"));
    (rig, id, block)
}

fn note(line: &str) -> String {
    format!("# Home\n\n{line}\n- [ ] other\n")
}

// ------------------------------------------------------------------ pure decisions

#[test]
fn every_row_of_the_decision_table() {
    let values = [1, 2, 3];
    for agreed in [None, Some(1), Some(2), Some(3)] {
        for note in values {
            for google in values {
                let want = if note == google {
                    Move::Agree
                } else if agreed == Some(note) {
                    Move::ToNote
                } else if agreed == Some(google) {
                    Move::ToGoogle
                } else {
                    Move::Conflict
                };
                assert_eq!(decide(agreed.as_ref(), &note, &google), want, "{agreed:?} {note} {google}");
            }
        }
    }
}

#[test]
fn clearing_is_said_with_null_and_dates_keep_their_day() {
    let v = super::sync_store::Values { title: "t".into(), done: false, due: String::new() };
    assert_eq!(patch_body(&Field::ALL, &v), json!({ "title": "t", "due": null, "status": "needsAction", "completed": null }));
    let v = super::sync_store::Values { done: true, due: "2026-03-01".into(), ..v };
    assert_eq!(patch_body(&[Field::Due, Field::Done], &v), json!({ "due": "2026-03-01T00:00:00.000Z", "status": "completed" }));
    assert_eq!(super::sync_store::due_date("2026-03-01T00:00:00.000Z"), "2026-03-01");
    assert_eq!(super::sync_store::due_date("2026-02-30T00:00:00.000Z"), "");
    assert_eq!(marker_of("my own notes\n NoteDeck ^gt-ab12cd \nmore"), "gt-ab12cd");
    assert_eq!(marker_of("NoteDeck ^bad id"), "");
}

#[test]
fn the_engine_runs_when_it_should() {
    let mut plan = Plan { started: 1000, ..Plan::default() };
    assert!(!plan.due(1000, false), "indexes first");
    assert!(plan.due(1000 + 120, false), "one library can't hold the rest up for ever");
    assert!(plan.due(1001, true));
    plan.ran(1001);
    assert!(!plan.due(1300, true) && plan.due(1301, true), "every five minutes");
    plan.changed = Some(1100);
    assert!(!plan.due(1109, true) && plan.due(1110, true), "ten seconds after the last change");
    plan.changed = Some(1109);
    assert!(!plan.due(1110, true), "debounced");
    plan.requested = true;
    assert!(plan.due(1110, false));
    plan.ran(1110);
    assert!(!plan.requested && plan.changed.is_none());
}

// ------------------------------------------------------------------ sending and both directions

#[test]
fn a_sent_task_gets_an_id_and_a_google_task() {
    let (rig, _, block) = sent("- [ ] Pay rent #home 📅 2026-03-01");
    assert!(super::tasks_sync::ours_shaped(&block), "{block}");
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay rent #home 📅 2026-03-01 ^{block}")));
    let task = rig.only_task();
    assert_eq!(task["title"], "Pay rent #home");
    assert_eq!(task["due"], "2026-03-01T00:00:00.000Z");
    assert_eq!(task["notes"], format!("NoteDeck ^{block}"));
    assert_eq!(task["status"], "needsAction");
    let link = &rig.links()[0];
    assert!(link.ours && link.state == ACTIVE && !link.task_id.is_empty());
    // Sending it again changes nothing.
    let before = rig.fake.writes().len();
    rig.send("a/n.md", 0);
    assert_eq!((rig.links().len(), rig.fake.writes().len()), (1, before));
    rig.settle();
    // Every list request says what it wants to see.
    for seen in rig.fake.seen("/tasks/v1/lists/L1/tasks").iter().filter(|s| s.method == "GET") {
        for name in ["showCompleted", "showHidden", "showDeleted"] {
            assert_eq!(seen.field(name), Some("true"), "{name}");
        }
        assert_eq!(seen.field("maxResults"), Some("100"));
    }
}

#[test]
fn a_change_on_one_side_reaches_the_other() {
    let (rig, id, block) = sent("- [ ] Pay rent 📅 2026-03-01");
    // In Google.
    rig.change(&id, json!({ "title": "Pay  the\nrent", "status": "completed", "due": "2026-04-02T00:00:00.000Z" }));
    rig.sync().unwrap();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [x] Pay the rent 📅 2026-04-02 ^{block}")));
    rig.settle();
    rig.change(&id, json!({ "status": "needsAction", "due": null }));
    rig.sync().unwrap();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay the rent ^{block}")));
    rig.settle();
    // In the note.
    rig.write("a/n.md", &note(&format!("- [x] Pay all rent 📅 2026-05-03 ^{block}")));
    rig.sync().unwrap();
    let task = rig.only_task();
    assert_eq!((task["title"].as_str(), task["status"].as_str(), task["due"].as_str()), (Some("Pay all rent"), Some("completed"), Some("2026-05-03T00:00:00.000Z")));
    rig.settle();
    rig.write("a/n.md", &note(&format!("- [ ] Pay all rent ^{block}")));
    rig.sync().unwrap();
    let task = rig.only_task();
    assert!(task.get("due").is_none() && task.get("completed").is_none() && task["status"] == "needsAction", "{task}");
    let patch = rig.fake.seen(&format!("/tasks/v1/lists/L1/tasks/{id}")).into_iter().filter(|s| s.method == "PATCH").next_back().unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&patch.body).unwrap(), json!({ "due": null, "status": "needsAction", "completed": null }), "only what changed");
    rig.settle();
}

#[test]
fn different_changes_on_two_fields_both_arrive_and_the_same_change_writes_nothing() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.change(&id, json!({ "due": "2026-04-02T00:00:00.000Z" }));
    rig.write("a/n.md", &note(&format!("- [ ] Pay the rent ^{block}")));
    rig.sync().unwrap();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay the rent 📅 2026-04-02 ^{block}")));
    assert_eq!(rig.only_task()["title"], "Pay the rent");
    rig.change(&id, json!({ "title": "Same" }));
    rig.write("a/n.md", &note(&format!("- [ ] Same 📅 2026-04-02 ^{block}")));
    let writes = rig.fake.writes().len();
    rig.sync().unwrap();
    assert!(rig.questions().is_empty() && rig.fake.writes().len() == writes);
    assert_eq!(rig.links()[0].agreed.title.as_deref(), Some("Same"));
    rig.settle();
}

#[test]
fn a_conflict_keeps_both_until_answered() {
    for use_note in [true, false] {
        let (rig, id, block) = sent("- [ ] Pay rent 📅 2026-03-01");
        rig.change(&id, json!({ "title": "From Google", "due": "2026-07-07T00:00:00.000Z" }));
        let mine = note(&format!("- [ ] From note 📅 2026-06-06 ^{block}"));
        rig.write("a/n.md", &mine);
        let writes = rig.fake.writes().len();
        rig.settle();
        assert_eq!(rig.read("a/n.md"), mine);
        assert_eq!(rig.fake.writes().len(), writes);
        let asked = rig.questions();
        assert_eq!(asked.iter().map(|q| (q.kind, q.field.as_str(), q.note_value.as_str(), q.google_value.as_str())).collect::<Vec<_>>(), [
            (QuestionKind::Conflict, "title", "From note", "From Google"),
            (QuestionKind::Conflict, "due", "2026-06-06", "2026-07-07"),
        ]);
        assert_eq!((asked[0].root, asked[0].path.as_str()), (Some(1), "n.md"));
        for q in &asked {
            rig.answer(q.id, if use_note { Answer::UseNote } else { Answer::UseGoogle });
        }
        let (title, due) = if use_note { ("From note", "2026-06-06") } else { ("From Google", "2026-07-07") };
        assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] {title} 📅 {due} ^{block}")));
        assert_eq!(rig.only_task()["title"], title);
        assert_eq!(rig.only_task()["due"], format!("{due}T00:00:00.000Z"));
        assert!(rig.questions().is_empty());
        rig.settle();
    }
}

#[test]
fn an_answer_to_values_that_moved_on_is_not_used() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.change(&id, json!({ "title": "From Google" }));
    rig.write("a/n.md", &note(&format!("- [ ] From note ^{block}")));
    rig.sync().unwrap();
    let q = rig.questions().remove(0);
    rig.run(|r| r.answer(q.id, &q.revision, &Answer::UseGoogle)).unwrap();
    rig.change(&id, json!({ "title": "Newer" }));
    let writes = rig.fake.writes().len();
    rig.sync().unwrap();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] From note ^{block}")));
    assert_eq!(rig.fake.writes().len(), writes);
    assert_eq!(rig.questions()[0].google_value, "Newer");
    assert!(rig.run(|r| r.answer(q.id, &q.revision, &Answer::DeleteInGoogle)).is_err());
    rig.settle();
}

#[test]
fn titles_that_cannot_be_written_are_asked_about() {
    for bad in ["pay 📅 2026-01-01", "see ^abc", "due:2026-01-01 x", "   "] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        rig.change(&id, json!({ "title": bad }));
        rig.settle();
        assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay rent ^{block}")), "{bad:?}");
        let q = rig.questions().remove(0);
        assert_eq!(q.field, "title");
        assert!(!q.detail.is_empty(), "{q:?}");
        // "Use Google" can't be done; "Use note" can.
        assert!(rig.run(|r| r.answer(q.id, &q.revision, &Answer::UseGoogle)).is_err());
        assert_eq!(rig.questions().len(), 1);
        rig.answer(q.id, Answer::UseNote);
        assert_eq!(rig.only_task()["title"], "Pay rent");
        assert!(rig.questions().is_empty());
        rig.settle();
    }
}

#[test]
fn what_cannot_be_sent_is_refused_with_nothing_written() {
    let rig = Rig::new();
    let long = "x".repeat(1025);
    let text = format!("- [ ] ^mine\n- [ ] {long}\n- [ ] ok\n");
    rig.write("a/n.md", &text);
    assert!(rig.prepare("a/n.md", 0).unwrap_err().contains("no text"));
    assert!(rig.prepare("a/n.md", 1).unwrap_err().contains("1024"));
    rig.busy.borrow_mut().insert(rig.file("a/n.md"));
    assert!(rig.prepare("a/n.md", 2).unwrap_err().contains("unsaved"));
    rig.busy.borrow_mut().clear();
    // An SSH library.
    rig.state.config.lock().unwrap().roots.push(Root { id: 9, path: "ssh://me@host/~/notes".into(), name: "r".into() });
    let remote = TaskRef { root: 9, ..rig.task("a/n.md", 2) };
    assert!(rig.run(|r| r.prepare_send(&remote)).unwrap_err().contains("SSH"));
    rig.state.config.lock().unwrap().roots.pop();
    assert!(rig.links().is_empty());
    assert_eq!(rig.read("a/n.md"), text);
    assert!(rig.api().alive().is_empty());
    rig.settle();
}

#[test]
fn an_existing_block_id_is_reused_and_never_removed() {
    let rig = Rig::new();
    rig.write("a/n.md", "- [ ] one ^1\n");
    rig.write("a/m.md", "- [ ] two ^1\n");
    rig.send("a/n.md", 0);
    let link = rig.links().remove(0);
    assert!(!link.ours && link.block == "1");
    // The same ID in another note is none of its business.
    rig.settle();
    assert!(rig.questions().is_empty());
    let id = rig.id();
    rig.change(&id, json!({ "deleted": true }));
    rig.settle();
    assert!(rig.links().is_empty());
    assert_eq!(rig.read("a/n.md"), "- [ ] one ^1\n");
    assert_eq!(rig.read("a/m.md"), "- [ ] two ^1\n");
}

#[test]
fn a_reused_id_does_not_adopt_somebody_elses_task() {
    let rig = Rig::new();
    rig.api().add("L1", json!({ "title": "something else", "notes": "NoteDeck ^1" }));
    rig.write("a/n.md", "- [ ] one ^1\n");
    rig.send("a/n.md", 0);
    assert_eq!(rig.api().alive().len(), 2);
    assert_eq!(rig.read("a/n.md"), "- [ ] one ^1\n");
    rig.settle();
}

// ------------------------------------------------------------------ deletions and missing things

#[test]
fn deleted_in_google_unlinks_and_takes_only_our_id_off() {
    for purged in [false, true] {
        let (rig, id, _) = sent("- [ ] Pay rent");
        if purged {
            // Gone altogether: not in the lists, and a 404 when asked for.
            rig.api().tasks.remove(&id);
            rig.later(2 * 24 * 60 * 60);
        } else {
            rig.change(&id, json!({ "deleted": true }));
        }
        rig.settle();
        assert_eq!(rig.read("a/n.md"), note("- [ ] Pay rent"), "purged: {purged}");
        assert!(rig.links().is_empty() && rig.api().alive().is_empty());
    }
}

#[test]
fn missing_from_a_list_is_not_deleted() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.api().unlisted.push(id);
    rig.later(2 * 24 * 60 * 60);
    rig.settle();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay rent ^{block}")));
    assert_eq!(rig.links().len(), 1);
}

#[test]
fn a_task_moved_to_another_list_stays_linked() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    let moved = {
        let mut api = rig.api();
        api.lists.push(("L2".into(), "Other".into()));
        let task = api.tasks[&id].1.clone();
        api.change(&id, json!({ "deleted": true }));
        api.add("L2", json!({ "title": task["title"], "notes": task["notes"] }))
    };
    rig.settle();
    assert_eq!(rig.links()[0].task_id, moved);
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay rent ^{block}")));
}

#[test]
fn a_half_read_list_changes_nothing() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    for i in 0..3 {
        rig.api().add("L1", json!({ "title": format!("g{i}") }));
    }
    rig.change(&id, json!({ "title": "Changed" }));
    rig.api().page_size = 1;
    let cursor = || rig.run(|r| r.local(|s| s.lists(&r.sub)).unwrap())[0].cursor.clone();
    let before = cursor();
    // The second page fails.
    rig.fake.route({
        let api = rig.api.clone();
        let _ = api;
        move |seen| (seen.path.ends_with("/tasks") && seen.field("pageToken").is_some()).then(|| super::fake::Reply::error(500, "backendError"))
    });
    assert!(rig.sync().is_err());
    assert_eq!(cursor(), before);
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay rent ^{block}")));
    assert_eq!(rig.links().len(), 1);
    assert!(rig.env(|env| rig.engine.status(env.google, env.state)).error.is_some());
}

#[test]
fn a_line_that_is_gone_is_asked_about() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    let mine = "# Home\n\n- [ ] other\n";
    rig.write("a/n.md", mine);
    let writes = rig.fake.writes().len();
    rig.settle();
    assert_eq!(rig.fake.writes().len(), writes);
    let q = rig.questions().remove(0);
    assert_eq!((q.kind, q.title.as_str(), q.path.as_str()), (QuestionKind::Gone, "Pay rent", "n.md"));
    // Back again: nothing to ask.
    rig.write("a/n.md", &note(&format!("- [ ] Pay rent ^{block}")));
    rig.settle();
    assert!(rig.questions().is_empty() && rig.links().len() == 1);
    // Delete it in Google.
    rig.write("a/n.md", mine);
    rig.sync().unwrap();
    rig.answer(rig.questions()[0].id, Answer::DeleteInGoogle);
    assert!(rig.api().alive().is_empty() && rig.links().is_empty() && rig.api().tasks[&id].1["deleted"] == true);
    assert_eq!(rig.read("a/n.md"), mine);
    rig.settle();
}

#[test]
fn keeping_in_google_unlinks_for_good() {
    let (rig, _, block) = sent("- [ ] Pay rent");
    rig.write("a/n.md", "nothing\n");
    rig.sync().unwrap();
    rig.answer(rig.questions()[0].id, Answer::Unlink);
    assert!(rig.links().is_empty());
    assert_eq!(rig.api().alive().len(), 1);
    // The line coming back does not link it again.
    rig.write("a/n.md", &note(&format!("- [ ] Pay rent ^{block}")));
    rig.settle();
    assert!(rig.links().is_empty());
}

#[test]
fn what_cannot_be_seen_is_not_gone() {
    // A trashed or absent note.
    let (rig, id, block) = sent("- [ ] Pay rent");
    let text = rig.read("a/n.md");
    fs::remove_file(rig.file("a/n.md")).unwrap();
    rig.reindex();
    rig.change(&id, json!({ "title": "Changed meanwhile" }));
    rig.settle();
    assert!(kinds(&rig) == [QuestionKind::NotFound] && rig.links().len() == 1);
    // It comes back and is linked as before.
    rig.write("a/n.md", &text);
    rig.settle();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Changed meanwhile ^{block}")));

    // A library that is not indexed yet.
    rig.write("a/n.md", "nothing\n");
    rig.indexed.borrow_mut().remove(&1);
    rig.settle();
    assert!(rig.questions().is_empty());
    rig.indexed.borrow_mut().insert(1);

    // A library that is not there.
    let away = rig.tmp.join("away");
    rig.move_away("a", &away);
    rig.settle();
    assert!(rig.questions().is_empty() && rig.links().len() == 1);
    fs::rename(&away, rig.tmp.join("a")).unwrap();
    rig.settle();
    assert_eq!(rig.questions()[0].kind, QuestionKind::Gone);

    // A note that can't be read: nothing is concluded, written or asked about it.
    let (rig, id, _) = sent("- [ ] Pay rent");
    let junk = [0xff, 0xfe, 0x00];
    fs::write(rig.file("a/n.md"), junk).unwrap();
    rig.reindex();
    rig.change(&id, json!({ "title": "Changed" }));
    let writes = rig.fake.writes().len();
    rig.settle();
    assert_eq!(fs::read(rig.file("a/n.md")).unwrap(), junk);
    assert_eq!((rig.links().len(), rig.fake.writes().len()), (1, writes));
    assert!(rig.questions().is_empty(), "{:?}", rig.questions());
}

#[test]
fn a_moved_line_is_followed_to_another_note_and_library() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    let line = format!("- [ ] Pay rent ^{block}");
    rig.write("b/deep/m.md", &format!("{line}\n"));
    rig.write("a/n.md", "nothing\n");
    rig.change(&id, json!({ "title": "Moved" }));
    rig.settle();
    assert!(rig.questions().is_empty());
    assert_eq!(rig.read("b/deep/m.md"), format!("- [ ] Moved ^{block}\n"));
    assert_eq!(rig.links()[0].path, "deep/m.md");
}

#[test]
fn an_id_on_two_lines_pauses_and_asks() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.write("b/copy.md", &format!("- [ ] Pay rent copy ^{block}\n"));
    rig.change(&id, json!({ "title": "New" }));
    let (one, two) = (rig.read("a/n.md"), rig.read("b/copy.md"));
    let writes = rig.fake.writes().len();
    rig.settle();
    assert_eq!((rig.read("a/n.md"), rig.read("b/copy.md"), rig.fake.writes().len()), (one, two, writes));
    let q = rig.questions().remove(0);
    assert_eq!((q.kind, q.lines.len(), q.choose_line), (QuestionKind::Duplicate, 2, true));
    let chosen = q.lines.iter().find(|l| l.path == "n.md").unwrap();
    rig.answer(q.id, Answer::Line { root: chosen.root, path: chosen.path.clone(), line: chosen.line });
    assert_eq!(rig.read("b/copy.md"), "- [ ] Pay rent copy\n");
    rig.settle();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] New ^{block}")));
    assert!(rig.questions().is_empty() && rig.links()[0].state == ACTIVE);
}

#[test]
fn unsaved_text_makes_the_change_wait() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.change(&id, json!({ "title": "New" }));
    rig.busy.borrow_mut().insert(rig.file("a/n.md"));
    rig.settle();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay rent ^{block}")));
    rig.busy.borrow_mut().clear();
    rig.settle();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] New ^{block}")));
}

#[test]
fn a_bom_and_crlf_note_keeps_every_other_byte() {
    let rig = Rig::new();
    rig.write("a/n.md", "\u{feff}- [ ] a\r\ntext  \r\n\r\n- [ ] b\r\n");
    rig.send("a/n.md", 0);
    let block = rig.block("a/n.md");
    assert_eq!(rig.read("a/n.md"), format!("\u{feff}- [ ] a ^{block}\r\ntext  \r\n\r\n- [ ] b\r\n"));
    let id = rig.id();
    rig.change(&id, json!({ "title": "ü", "status": "completed", "due": "2026-01-02T00:00:00.000Z" }));
    rig.settle();
    assert_eq!(rig.read("a/n.md"), format!("\u{feff}- [x] ü 📅 2026-01-02 ^{block}\r\ntext  \r\n\r\n- [ ] b\r\n"));
    rig.change(&id, json!({ "deleted": true }));
    rig.settle();
    assert_eq!(rig.read("a/n.md"), "\u{feff}- [x] ü 📅 2026-01-02\r\ntext  \r\n\r\n- [ ] b\r\n");
}

#[test]
fn unlinking_takes_our_id_off_and_leaves_the_google_task() {
    let (rig, _, _) = sent("- [ ] Pay rent");
    let task = rig.task("a/n.md", 0);
    rig.run(|r| r.unlink(&task)).unwrap();
    assert_eq!(rig.read("a/n.md"), note("- [ ] Pay rent"));
    rig.settle();
    assert!(rig.links().is_empty());
    assert_eq!(rig.api().alive().len(), 1);
}

// ------------------------------------------------------------------ second computer

/// As on a second computer, or after disconnecting: no stored links.
fn forget_and_sign_in(rig: &Rig) {
    rig.google.disconnect().unwrap();
    rig.google.connect(GoogleParts { tasks: true, calendar: false }, &browser).unwrap();
    rig.run(|r| {
        r.lists().unwrap();
        r.set_lists(Some("L1".into()), &["L1".into()]).unwrap();
    });
}

#[test]
fn a_marker_pairs_the_line_again() {
    for differ in [false, true] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        forget_and_sign_in(&rig);
        if differ {
            rig.change(&id, json!({ "title": "Changed" }));
        }
        let text = rig.read("a/n.md");
        let writes = rig.fake.writes().len();
        rig.settle();
        assert_eq!((rig.read("a/n.md"), rig.fake.writes().len()), (text, writes), "differ: {differ}");
        assert_eq!(rig.links().len(), 1);
        assert_eq!(rig.links()[0].task_id, id);
        assert_eq!(rig.questions().len(), usize::from(differ));
        assert_eq!(rig.api().alive().len(), 1);
        let _ = block;
    }
}

#[test]
fn an_id_without_link_or_marker_does_nothing() {
    let rig = Rig::new();
    let text = "- [ ] someone's ^gt-zz99zz\n";
    rig.write("a/n.md", text);
    rig.api().add("L1", json!({ "title": "unrelated", "notes": "my notes" }));
    rig.settle();
    assert!(rig.links().is_empty() && rig.fake.writes().is_empty());
    assert_eq!(rig.read("a/n.md"), text);
}

// ------------------------------------------------------------------ crashes and lost replies

#[test]
fn no_crash_while_sending_makes_two_tasks_or_loses_the_pair() {
    for stop in ["send-recorded", "send-marked", "before-insert", "after-insert"] {
        let rig = Rig::new();
        rig.write("a/n.md", "- [ ] Pay rent\n");
        rig.crash.set(Some(stop));
        let task = rig.task("a/n.md", 0);
        let prepared = rig.run(|r| r.prepare_send(&task));
        assert_eq!(prepared.is_err(), stop.starts_with("send-"), "{stop}");
        if prepared.is_ok() {
            assert!(rig.sync().is_err(), "{stop}");
        }
        rig.crash.set(None);
        rig.sync().unwrap();
        rig.later(GRACE + 1);
        rig.settle();
        if stop == "send-recorded" {
            // Nothing had been written anywhere.
            assert!(rig.links().is_empty() && rig.api().alive().is_empty());
            assert_eq!(rig.read("a/n.md"), "- [ ] Pay rent\n");
        } else {
            let block = rig.block("a/n.md");
            assert_eq!(rig.only_task()["notes"], format!("NoteDeck ^{block}"), "{stop}");
            assert_eq!(rig.links().len(), 1);
            assert_eq!(rig.links()[0].task_id, rig.id(), "{stop}");
            assert_eq!(rig.read("a/n.md"), format!("- [ ] Pay rent ^{block}\n"));
        }
    }
}

#[test]
fn a_lost_insert_reply_does_not_make_a_second_task() {
    for reused in [false, true] {
        let rig = Rig::new();
        rig.write("a/n.md", if reused { "- [ ] Pay rent ^mine\n" } else { "- [ ] Pay rent\n" });
        rig.api().faults.push(("POST", "/tasks", Fault::LoseReply));
        rig.prepare("a/n.md", 0).unwrap();
        assert!(rig.sync().is_err());
        assert_eq!(rig.api().alive().len(), 1);
        assert_eq!(rig.links()[0].state, PENDING);
        // Changed before the next round: still the same task.
        let block = rig.block("a/n.md");
        rig.write("a/n.md", &format!("- [x] Pay rent ^{block}\n"));
        rig.settle();
        assert_eq!(rig.only_task()["status"], "completed", "reused: {reused}");
        assert_eq!(rig.read("a/n.md"), format!("- [x] Pay rent ^{block}\n"));
        assert_eq!(rig.links()[0].task_id, rig.id());
        assert!(rig.questions().is_empty());
    }
}

#[test]
fn crashes_between_the_two_sides_are_picked_up() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.change(&id, json!({ "title": "From Google" }));
    rig.crash.set(Some("after-note-write"));
    assert!(rig.sync().is_err());
    rig.crash.set(None);
    rig.settle();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] From Google ^{block}")));
    rig.write("a/n.md", &note(&format!("- [x] From Google ^{block}")));
    rig.crash.set(Some("after-patch"));
    assert!(rig.sync().is_err());
    rig.crash.set(None);
    rig.settle();
    assert!(rig.questions().is_empty() && rig.only_task()["status"] == "completed");
}

#[test]
fn offline_and_rate_limits_keep_everything_for_later() {
    let rig = Rig::new();
    // So that there is something to ask for changes since.
    rig.api().add("L1", json!({ "title": "already there" }));
    rig.sync().unwrap();
    rig.write("a/n.md", "- [ ] Pay rent\n");
    rig.prepare("a/n.md", 0).unwrap();
    rig.api().faults.push(("GET", "/users/@me/lists", Fault::HangUp));
    assert_eq!(rig.sync(), Err(Error::Api(ApiError::Offline)));
    for status in [429, 403] {
        for _ in 0..4 {
            rig.api().faults.push(("POST", "/tasks", Fault::Status(status)));
        }
        assert!(matches!(rig.sync(), Err(Error::Api(ApiError::RateLimited { .. }))), "{status}");
    }
    assert!(!rig.clock.slept.lock().unwrap().is_empty(), "backed off");
    assert_eq!(rig.api().alive().len(), 1);
    // Google did nothing: the next round does not read every list whole for it.
    let before = rig.fake.seen("/tasks/v1/lists/L1/tasks").len();
    rig.api().faults.push(("POST", "/tasks", Fault::Status(429)));
    for _ in 0..3 {
        rig.api().faults.push(("POST", "/tasks", Fault::Status(429)));
    }
    assert!(rig.sync().is_err());
    let asked = rig.fake.seen("/tasks/v1/lists/L1/tasks")[before..].iter().find(|s| s.method == "GET").cloned().unwrap();
    assert!(asked.field("updatedMin").is_some());
    let status = rig.env(|env| rig.engine.status(env.google, env.state));
    assert_eq!((status.waiting, status.error.is_some()), (1, true));
    rig.settle();
    assert_eq!(rig.api().alive().len(), 2);
    let status = rig.env(|env| rig.engine.status(env.google, env.state));
    assert_eq!((status.waiting, status.questions, status.error), (0, 0, None));
    assert!(status.last_sync.is_some());
}

#[test]
fn a_refused_change_is_not_sent_over_and_over() {
    let (rig, _, block) = sent("- [ ] Pay rent");
    rig.write("a/n.md", &note(&format!("- [ ] Other words ^{block}")));
    rig.api().faults.push(("PATCH", "/tasks/", Fault::Status(400)));
    rig.sync().unwrap();
    let writes = rig.fake.writes().len();
    rig.settle();
    assert_eq!(rig.fake.writes().len(), writes);
    assert!(rig.env(|env| rig.engine.status(env.google, env.state)).error.unwrap().starts_with("n.md: "));
    // Another text is another request.
    rig.write("a/n.md", &note(&format!("- [ ] Third ^{block}")));
    rig.settle();
    assert_eq!(rig.only_task()["title"], "Third");
}

// ------------------------------------------------------------------ disconnecting

#[test]
fn a_disconnect_or_another_sign_in_during_a_round_stops_all_writes() {
    for again in [false, true] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        rig.change(&id, json!({ "title": "From Google" }));
        rig.write("a/n.md", &note(&format!("- [x] Pay rent ^{block}")));
        let mine = rig.read("a/n.md");
        let writes = rig.fake.writes().len();
        let done = std::rc::Rc::new(Cell::new(false));
        let flag = done.clone();
        *rig.on_busy.borrow_mut() = Some(Box::new(move |g: &Google| {
            if !flag.replace(true) {
                g.disconnect().unwrap();
                if again {
                    g.connect(GoogleParts { tasks: true, calendar: false }, &browser).unwrap();
                }
            }
        }));
        assert!(rig.sync().is_err(), "again: {again}");
        assert!(done.get());
        assert_eq!(rig.read("a/n.md"), mine);
        assert_eq!(rig.fake.writes().len(), writes);
        assert_eq!(rig.tmp.join("google/sync.db").exists(), again, "not made again by the old round");
    }
}

#[test]
fn without_tasks_access_nothing_is_asked_of_google() {
    let rig = Rig::new();
    rig.google.disconnect().unwrap();
    let requests = rig.fake.requests();
    assert!(rig.sync().is_ok());
    assert!(!rig.tmp.join("google/sync.db").exists());
    rig.google.connect(GoogleParts { tasks: false, calendar: true }, &browser).unwrap();
    let requests_after = rig.fake.requests();
    assert!(rig.sync().is_ok());
    assert_eq!(rig.fake.requests(), requests_after);
    assert!(requests <= requests_after);
}

// ------------------------------------------------------------------ tasks only in Google

fn google_list(rig: &Rig, bucket: Bucket) -> notedeck_types::google::GoogleTaskList {
    let filter = TaskFilter { bucket, today: "2026-06-15".into(), ..TaskFilter::default() };
    rig.run(|r| tasks_ops::google_only(&Store::existing(rig.google.dir()).unwrap().unwrap(), &r.sub, &filter)).unwrap()
}

#[test]
fn google_only_tasks_are_listed_and_edited_through_the_queue() {
    let rig = Rig::new();
    let (a, b) = {
        let mut api = rig.api();
        let a = api.add("L1", json!({ "title": "old #x", "due": "2026-06-01T00:00:00.000Z" }));
        (a, api.add("L1", json!({ "title": "someday" })))
    };
    rig.settle();
    assert_eq!(google_list(&rig, Bucket::Overdue).counts, [1, 0, 0, 1, 0]);
    let tagged = TaskFilter { tag: "x".into(), bucket: Bucket::Overdue, today: "2026-06-15".into(), ..TaskFilter::default() };
    let in_folder = TaskFilter { folder: "f".into(), ..tagged.clone() };
    rig.run(|r| {
        let store = Store::existing(rig.google.dir()).unwrap().unwrap();
        assert_eq!(tasks_ops::google_only(&store, &r.sub, &tagged).unwrap().tasks.len(), 1);
        assert!(tasks_ops::google_only(&store, &r.sub, &in_folder).unwrap().tasks.is_empty());
        r.edit_google(&a, &GoogleTaskChange::Checked(true)).unwrap();
        r.edit_google(&b, &GoogleTaskChange::Due(Some("2026-06-20".into()))).unwrap();
        assert!(r.edit_google(&b, &GoogleTaskChange::Due(Some("2026-02-30".into()))).is_err());
    });
    // Shown as wanted before Google has it.
    assert_eq!(google_list(&rig, Bucket::Done).tasks[0].id, a);
    assert!(google_list(&rig, Bucket::Upcoming).tasks[0].waiting);
    assert!(rig.fake.writes().is_empty());
    rig.settle();
    assert_eq!(rig.api().tasks[&a].1["status"], "completed");
    assert_eq!(rig.api().tasks[&b].1["due"], "2026-06-20T00:00:00.000Z");
    rig.run(|r| {
        r.edit_google(&a, &GoogleTaskChange::Checked(false)).unwrap();
        r.edit_google(&b, &GoogleTaskChange::Delete).unwrap();
    });
    rig.settle();
    assert_eq!(rig.api().tasks[&a].1["status"], "needsAction");
    assert_eq!(rig.api().tasks[&b].1["deleted"], true);
}

#[test]
fn google_only_tasks_are_found_by_date_for_the_calendar() {
    let rig = Rig::new();
    let (a, b) = {
        let mut api = rig.api();
        let a = api.add("L1", json!({ "title": "first", "due": "2026-06-01T00:00:00.000Z" }));
        let b = api.add("L1", json!({ "title": "moved", "due": "2026-05-01T00:00:00.000Z" }));
        api.add("L1", json!({ "title": "no date" }));
        api.add("L1", json!({ "title": "later", "due": "2026-07-01T00:00:00.000Z" }));
        (a, b)
    };
    rig.settle();
    let between = || rig.run(|r| tasks_ops::google_between(&Store::existing(rig.google.dir()).unwrap().unwrap(), &r.sub, "2026-06-01", "2026-06-30")).unwrap();
    assert_eq!(between().iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["first"]);
    // A waiting date and tick are shown as wanted; a task being deleted is not shown.
    rig.run(|r| {
        r.edit_google(&b, &GoogleTaskChange::Due(Some("2026-06-30".into()))).unwrap();
        r.edit_google(&b, &GoogleTaskChange::Checked(true)).unwrap();
        r.edit_google(&a, &GoogleTaskChange::Delete).unwrap();
    });
    let found = between();
    assert_eq!(found.iter().map(|t| (t.title.as_str(), t.checked, t.waiting)).collect::<Vec<_>>(), [("moved", true, true)]);
}

#[test]
fn a_date_changed_on_both_sides_of_a_google_task_is_asked() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "t", "due": "2026-06-01T00:00:00.000Z" }));
    rig.settle();
    rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Due(Some("2026-06-02".into())))).unwrap();
    rig.change(&a, json!({ "due": "2026-06-03T00:00:00.000Z" }));
    rig.settle();
    assert!(rig.fake.writes().is_empty());
    let q = rig.questions().remove(0);
    assert_eq!((q.title.as_str(), q.note_value.as_str(), q.google_value.as_str(), q.root), ("t", "2026-06-02", "2026-06-03", None));
    rig.answer(q.id, Answer::UseNote);
    assert_eq!(rig.api().tasks[&a].1["due"], "2026-06-02T00:00:00.000Z");
    assert!(rig.questions().is_empty());
    rig.settle();
}

#[test]
fn add_to_note_writes_one_line_and_links_it() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "Call  Bob", "due": "2026-06-01T00:00:00.000Z", "notes": "his number" }));
    rig.write("b/inbox.md", "# Inbox\r\n");
    rig.settle();
    rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Due(Some("2026-06-09".into())))).unwrap();
    let note = rig.run(|r| r.add_to_note(&a, Some((2, "inbox.md".into())))).unwrap();
    assert_eq!((note.root, note.path.as_str()), (2, "inbox.md"));
    let block = rig.block("b/inbox.md");
    assert_eq!(rig.read("b/inbox.md"), format!("# Inbox\r\n- [ ] Call Bob 📅 2026-06-09 ^{block}\r\n"));
    let again = rig.run(|r| r.add_to_note(&a, None)).unwrap();
    assert_eq!(again.path, "inbox.md");
    rig.settle();
    assert_eq!(rig.api().tasks[&a].1["notes"], format!("his number\nNoteDeck ^{block}"), "the user's notes stay");
    assert_eq!(rig.api().tasks[&a].1["due"], "2026-06-09T00:00:00.000Z");
    assert_eq!(rig.links().len(), 1);
    assert!(google_list(&rig, Bucket::Overdue).tasks.is_empty());
}

#[test]
fn add_to_note_uses_todays_daily_note() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "t", "status": "completed" }));
    rig.settle();
    let note = rig.run(|r| r.add_to_note(&a, None)).unwrap();
    assert_eq!(note.root, 1);
    assert!(note.path.starts_with("Daily/"), "{}", note.path);
    let text = rig.read(&format!("a/{}", note.path));
    assert!(text.starts_with("- [x] t ^gt-"), "{text:?}");
    rig.settle();
}

#[test]
fn add_to_note_refuses_what_it_cannot_write() {
    let rig = Rig::new();
    let bad = rig.api().add("L1", json!({ "title": "due:2026-01-01" }));
    let good = rig.api().add("L1", json!({ "title": "fine" }));
    rig.write("a/code.md", "```\nopen fence\n");
    rig.settle();
    assert!(rig.run(|r| r.add_to_note(&bad, None)).is_err());
    assert!(rig.run(|r| r.add_to_note(&good, Some((1, "code.md".into())))).is_err());
    assert!(rig.run(|r| r.add_to_note(&good, Some((1, "../x.md".into())))).is_err());
    assert_eq!(rig.read("a/code.md"), "```\nopen fence\n");
    assert!(rig.links().is_empty());
    rig.settle();
}

#[test]
fn no_crash_while_adding_writes_the_line_twice() {
    for stop in ["add-recorded", "add-written"] {
        for retry in [false, true] {
            let rig = Rig::new();
            let a = rig.api().add("L1", json!({ "title": "Call Bob" }));
            rig.write("a/n.md", "x\n");
            rig.settle();
            rig.crash.set(Some(stop));
            assert!(rig.run(|r| r.add_to_note(&a, Some((1, "n.md".into())))).is_err());
            rig.crash.set(None);
            if retry {
                rig.run(|r| r.add_to_note(&a, Some((1, "n.md".into())))).unwrap();
            }
            rig.sync().unwrap();
            rig.later(GRACE + 1);
            rig.settle();
            let text = rig.read("a/n.md");
            let lines = text.matches("Call Bob").count();
            let linked = retry || stop == "add-written";
            assert_eq!((lines, rig.links().len()), (usize::from(linked), usize::from(linked)), "{stop} {retry}: {text:?}");
            assert_eq!(rig.api().alive().len(), 1);
            assert_eq!(google_list(&rig, Bucket::NoDate).tasks.len(), usize::from(!linked));
        }
    }
}

#[test]
fn linked_tasks_are_marked_in_lists() {
    let (rig, _, _) = sent("- [ ] Pay rent");
    rig.reindex();
    let sources: Vec<tasks::Source> =
        rig.state.roots().into_iter().map(|root| tasks::Source { db: rig.state.db(root.id).unwrap(), root, editable: true }).collect();
    let filter = TaskFilter { bucket: Bucket::NoDate, today: "2026-06-15".into(), ..TaskFilter::default() };
    let mut list = tasks::list(&sources, &filter).unwrap();
    let store = Store::existing(rig.google.dir()).unwrap().unwrap();
    let sub = rig.run(|r| r.sub.clone());
    tasks_ops::mark_linked(&store, &sub, &rig.state.roots(), list.tasks.iter_mut()).unwrap();
    assert_eq!(list.tasks.iter().map(|t| (t.task.text.as_str(), t.linked)).collect::<Vec<_>>(), [("Pay rent", true), ("other", false)]);
}

#[test]
fn nothing_is_linked_before_a_list_is_chosen() {
    let rig = Rig::new();
    rig.run(|r| r.set_lists(None, &["L1".into()])).unwrap();
    rig.write("a/n.md", "- [ ] a\n");
    assert!(rig.prepare("a/n.md", 0).unwrap_err().contains("list"));
    assert_eq!(rig.read("a/n.md"), "- [ ] a\n");
    assert!(rig.links().is_empty());
}

#[test]
fn several_tasks_of_one_note_are_sent_together() {
    let rig = Rig::new();
    rig.write("a/n.md", "- [ ] same\n- [ ] same\n- [ ] third\n");
    let picked: Vec<TaskRef> = (0..3).map(|n| rig.task("a/n.md", n)).collect();
    let made = rig.run(|r| r.prepare_send_all(&picked));
    assert!(made.iter().all(Result::is_ok), "{made:?}");
    rig.settle();
    assert_eq!(rig.api().alive().len(), 3);
    let text = rig.read("a/n.md");
    assert_eq!(text.matches("^gt-").count(), 3, "{text}");
    assert_eq!(rig.links().len(), 3);
}

#[test]
fn an_id_still_written_somewhere_is_not_gone() {
    for still in ["- [-] Pay rent ^ID", "- Pay rent ^ID", "Pay rent ^ID"] {
        for place in ["a/n.md", "b/other.md"] {
            let (rig, _, block) = sent("- [ ] Pay rent");
            let text = format!("{}\n", still.replace("ID", &block));
            rig.write("a/n.md", "nothing\n");
            rig.write(place, &text);
            rig.settle();
            // Not gone; said to be not found, which offers nothing but to unlink.
            assert_eq!(kinds(&rig), [QuestionKind::NotFound], "{still} in {place}");
        }
    }
    // A link to the line is not the line.
    let (rig, _, block) = sent("- [ ] Pay rent");
    rig.write("a/n.md", &format!("see [[n#^{block}]]\n"));
    rig.settle();
    assert_eq!(rig.questions()[0].kind, QuestionKind::Gone);
}

#[test]
fn a_half_added_line_waits_for_a_note_that_cannot_be_read() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "Call Bob" }));
    rig.write("a/n.md", "x\n");
    rig.settle();
    rig.crash.set(Some("add-written"));
    assert!(rig.run(|r| r.add_to_note(&a, Some((1, "n.md".into())))).is_err());
    rig.crash.set(None);
    let text = rig.read("a/n.md");
    fs::remove_file(rig.file("a/n.md")).unwrap();
    rig.later(GRACE + 1);
    rig.settle();
    assert_eq!(rig.links().len(), 1);
    rig.write("a/n.md", &text);
    rig.settle();
    assert_eq!((rig.links()[0].state.as_str(), rig.read("a/n.md")), (ACTIVE, text));
}

#[test]
fn a_new_sign_in_by_another_notedeck_stops_a_round() {
    let (rig, _, _) = sent("- [ ] Pay rent");
    rig.run(|r| {
        let store = Store::existing(rig.google.dir()).unwrap().unwrap();
        store.set_value(&r.sub, GENERATION, Some("from elsewhere")).unwrap();
        assert_eq!(r.local(|_| Ok(())), Err(Error::OtherAccount));
    });
}

#[cfg(unix)]
#[test]
fn unsaved_text_is_known_by_the_path_the_window_has() {
    let rig = Rig::new();
    fs::create_dir_all(rig.tmp.join("a/real")).unwrap();
    std::os::unix::fs::symlink("real", rig.tmp.join("a/link")).unwrap();
    fs::write(rig.tmp.join("a/real/n.md"), "- [ ] t\n").unwrap();
    // What `unsaved::on_disk` gives: the library resolved, the path as the window has it.
    rig.busy.borrow_mut().insert(rig.tmp.join("a").join("link/n.md"));
    assert!(rig.prepare("a/link/n.md", 0).unwrap_err().contains("unsaved"));
}

#[test]
fn lists_are_read_whole_at_the_start_and_once_a_day() {
    let (rig, _, _) = sent("- [ ] Pay rent");
    let whole = || {
        let before = rig.fake.seen("/tasks/v1/lists/L1/tasks").len();
        rig.sync().unwrap();
        let seen = rig.fake.seen("/tasks/v1/lists/L1/tasks");
        seen[before..].iter().filter(|s| s.method == "GET").all(|s| s.field("updatedMin").is_none())
    };
    whole();
    assert!(!whole(), "changes only");
    rig.later(24 * 60 * 60);
    assert!(whole());
    // As after a restart: what was read before this run counts for nothing.
    rig.run(|r| r.local(|s| s.conn.execute("UPDATE lists SET full_at = 0", []).map_err(super::store::err)).unwrap());
    assert!(whole());
}

// ------------------------------------------------------------------ review: round two

fn kinds(rig: &Rig) -> Vec<QuestionKind> {
    rig.questions().iter().map(|q| q.kind).collect()
}

fn status(rig: &Rig) -> notedeck_types::google::SyncStatus {
    rig.env(|env| rig.engine.status(env.google, env.state))
}

/// 1: the values agreed on are those of the moment the line was written.
#[test]
fn a_resumed_add_to_note_never_overwrites_newer_google_values() {
    for queued in [false, true] {
        let rig = Rig::new();
        let a = rig.api().add("L1", json!({ "title": "Call Bob", "due": "2026-06-01T00:00:00.000Z" }));
        rig.write("a/n.md", "x\n");
        rig.settle();
        if queued {
            rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Due(Some("2026-06-05".into())))).unwrap();
        }
        rig.crash.set(Some("add-written"));
        assert!(rig.run(|r| r.add_to_note(&a, Some((1, "n.md".into())))).is_err());
        rig.crash.set(None);
        rig.change(&a, json!({ "title": "Call Alice", "status": "completed" }));
        rig.settle();
        let block = rig.block_of_last("a/n.md");
        let due = if queued { "2026-06-05" } else { "2026-06-01" };
        assert_eq!(rig.read("a/n.md"), format!("x\n- [x] Call Alice 📅 {due} ^{block}\n"), "queued: {queued}");
        let task = rig.only_task();
        assert_eq!((task["title"].as_str(), task["status"].as_str()), (Some("Call Alice"), Some("completed")));
        assert_eq!(task["due"], format!("{due}T00:00:00.000Z"));
    }
    // Both changed the date: asked, not overwritten.
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "Call Bob", "due": "2026-06-01T00:00:00.000Z" }));
    rig.write("a/n.md", "x\n");
    rig.settle();
    rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Due(Some("2026-06-05".into())))).unwrap();
    rig.crash.set(Some("add-written"));
    assert!(rig.run(|r| r.add_to_note(&a, Some((1, "n.md".into())))).is_err());
    rig.crash.set(None);
    rig.change(&a, json!({ "due": "2026-07-07T00:00:00.000Z" }));
    rig.settle();
    assert_eq!(kinds(&rig), [QuestionKind::Conflict]);
    assert_eq!(rig.only_task()["due"], "2026-07-07T00:00:00.000Z");
}

#[test]
fn add_to_note_waits_for_an_open_question() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "t", "due": "2026-06-01T00:00:00.000Z" }));
    rig.settle();
    rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Due(Some("2026-06-02".into())))).unwrap();
    rig.change(&a, json!({ "due": "2026-06-03T00:00:00.000Z" }));
    rig.settle();
    assert!(rig.run(|r| r.add_to_note(&a, None)).unwrap_err().contains("question"));
    assert!(rig.links().is_empty());
}

/// 2: links follow renames made in the app and recognised outside ones.
#[test]
fn a_link_follows_renames_and_moves_made_in_the_app() {
    use crate::commands::{import_local, keeper, move_entry_sync, rename_entry_sync};
    let rig = Rig::new();
    rig.write("a/dir/n.md", "- [ ] one ^mine\n");
    rig.send("a/dir/n.md", 0);
    let id = rig.id();
    let check = |path: &str, title: &str| {
        rig.reindex();
        rig.change(&id, json!({ "title": title }));
        rig.settle();
        assert_eq!(rig.read(path), format!("- [ ] {title} ^mine\n"));
        assert!(rig.questions().is_empty(), "{:?}", rig.questions());
    };
    let k = |root| keeper(&rig.state, root).unwrap();
    rename_entry_sync(&rig.state, &k(1), 1, "dir/n.md".into(), "m.md".into()).unwrap();
    check("a/dir/m.md", "renamed");
    rename_entry_sync(&rig.state, &k(1), 1, "dir".into(), "folder".into()).unwrap();
    check("a/folder/m.md", "folder renamed");
    fs::create_dir_all(rig.file("a/other")).unwrap();
    move_entry_sync(&rig.state, &k(1), 1, "folder".into(), "other".into()).unwrap();
    check("a/other/folder/m.md", "folder moved");
    let from = rig.file("a/other/folder/m.md").to_string_lossy().into_owned();
    import_local(&rig.state, &k(2), 2, "", vec![from], "move").unwrap();
    check("b/m.md", "other library");
}

#[test]
fn a_link_follows_a_rename_made_by_another_program() {
    let rig = Rig::new();
    rig.write("a/n.md", "- [ ] one ^mine\n");
    rig.send("a/n.md", 0);
    let id = rig.id();
    fs::rename(rig.file("a/n.md"), rig.file("a/renamed.md")).unwrap();
    let (gone, fresh) = indexer::index_root(&rig.file("a/x").parent().unwrap().to_path_buf(), &rig.state.db(1).unwrap(), false);
    follow_outside(&rig.state, 1, &gone, &fresh);
    rig.change(&id, json!({ "title": "two" }));
    rig.settle();
    assert_eq!(rig.read("a/renamed.md"), "- [ ] two ^mine\n");
    assert!(rig.questions().is_empty());
}

#[test]
fn sending_a_line_whose_note_vanished_adopts_the_old_link() {
    for block in ["mine", "gt-zz11zz"] {
        let rig = Rig::new();
        rig.write("a/n.md", &format!("- [ ] one ^{block}\n"));
        rig.send("a/n.md", 0);
        let id = rig.id();
        assert!(!rig.links()[0].ours);
        // Renamed and edited by another program: not recognised.
        fs::remove_file(rig.file("a/n.md")).unwrap();
        rig.write("a/new.md", &format!("intro\n\n- [ ] one ^{block}\n"));
        rig.send("a/new.md", 0);
        rig.settle();
        assert_eq!(rig.api().alive().len(), 1, "{block}");
        assert_eq!(rig.links().len(), 1);
        assert_eq!((rig.links()[0].task_id.as_str(), rig.links()[0].path.as_str()), (id.as_str(), "new.md"));
    }
}

#[test]
fn sending_is_refused_while_the_old_home_cannot_be_looked_at() {
    let rig = Rig::new();
    rig.write("a/n.md", "- [ ] one ^mine\n");
    rig.send("a/n.md", 0);
    rig.write("b/m.md", "- [ ] one ^mine\n");
    rig.move_away("a", rig.tmp.join("away"));
    assert!(rig.prepare("b/m.md", 0).is_err());
    assert_eq!(rig.api().alive().len(), 1);
}

/// 3: a library folder moved on disk and added again.
#[test]
fn a_moved_library_is_found_again_when_the_match_is_unique() {
    for copies in [1, 2] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        let text = rig.read("a/n.md");
        rig.move_away("a", rig.tmp.join("moved"));
        rig.state.config.lock().unwrap().roots[0] = Root { id: 3, path: rig.tmp.join("moved").to_string_lossy().into_owned(), name: "3".into() };
        if copies == 2 {
            fs::write(rig.tmp.join("b/copy.md"), &text).unwrap();
            rig.index(2);
        }
        rig.change(&id, json!({ "title": "Changed" }));
        rig.settle();
        assert!(rig.questions().is_empty(), "not before the library is indexed");
        rig.index(3);
        rig.settle();
        if copies == 1 {
            assert_eq!(rig.read("moved/n.md"), note(&format!("- [ ] Changed ^{block}")));
            assert!(rig.questions().is_empty(), "{:?}", rig.questions());
        } else {
            assert_eq!(kinds(&rig), [QuestionKind::Duplicate]);
            assert_eq!(rig.read("moved/n.md"), text);
        }
    }
}

#[test]
fn a_link_that_cannot_be_found_is_shown_and_can_be_removed() {
    // The library was removed from NoteDeck.
    let (rig, _, _) = sent("- [ ] Pay rent");
    rig.state.config.lock().unwrap().roots.remove(0);
    rig.settle();
    assert_eq!(kinds(&rig), [QuestionKind::NotFound]);
    assert!(status(&rig).error.unwrap().contains("not found"));
    assert_eq!(rig.links().len(), 1, "never removed by itself");
    rig.answer(rig.questions()[0].id, Answer::Unlink);
    assert!(rig.links().is_empty() && rig.questions().is_empty());
    assert_eq!(rig.api().alive().len(), 1);
    assert_eq!(status(&rig).error, None);

    // A note that is in the trash: shown, and settled by itself when it comes back.
    let (rig, _, _) = sent("- [ ] Pay rent");
    let text = rig.read("a/n.md");
    fs::remove_file(rig.file("a/n.md")).unwrap();
    rig.reindex();
    rig.settle();
    assert_eq!(kinds(&rig), [QuestionKind::NotFound]);
    rig.write("a/n.md", &text);
    rig.settle();
    assert!(rig.questions().is_empty());
    assert_eq!(status(&rig).error, None);

    // A library whose folder is missing: said in the status, nothing to decide.
    rig.move_away("a", rig.tmp.join("away"));
    rig.settle();
    assert!(rig.questions().is_empty());
    assert!(status(&rig).error.unwrap().contains("not available"));
}

/// 4: an answer belongs to what was shown.
#[test]
fn a_stale_answer_is_refused_for_every_kind() {
    // Conflict.
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.change(&id, json!({ "title": "From Google" }));
    rig.write("a/n.md", &note(&format!("- [ ] From note ^{block}")));
    rig.sync().unwrap();
    let seen = rig.questions().remove(0);
    rig.change(&id, json!({ "title": "Newer" }));
    rig.sync().unwrap();
    assert!(rig.run(|r| r.answer(seen.id, &seen.revision, &Answer::UseGoogle)).unwrap_err().contains("changed"));
    rig.sync().unwrap();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] From note ^{block}")));

    // Delete in Google.
    let (rig, id, _) = sent("- [ ] Pay rent");
    rig.write("a/n.md", "nothing\n");
    rig.sync().unwrap();
    let seen = rig.questions().remove(0);
    rig.change(&id, json!({ "title": "Important now" }));
    rig.sync().unwrap();
    assert!(rig.run(|r| r.answer(seen.id, &seen.revision, &Answer::DeleteInGoogle)).is_err());
    rig.sync().unwrap();
    assert_eq!(rig.api().alive().len(), 1);
    // Changed after the answer and before it is carried out: dropped, and asked again.
    let seen = rig.questions().remove(0);
    rig.run(|r| r.answer(seen.id, &seen.revision, &Answer::DeleteInGoogle)).unwrap();
    rig.change(&id, json!({ "title": "Even more" }));
    rig.sync().unwrap();
    assert_eq!(rig.api().alive().len(), 1);
    assert_eq!(rig.questions().len(), 1);

    // Line.
    let (rig, _, block) = sent("- [ ] Pay rent");
    rig.write("b/copy.md", &format!("- [ ] copy ^{block}\n"));
    rig.sync().unwrap();
    let seen = rig.questions().remove(0);
    let line = seen.lines.iter().find(|l| l.path == "n.md").unwrap().clone();
    rig.write("b/copy.md", &format!("- [ ] something else now ^{block}\n"));
    rig.sync().unwrap();
    let pick = Answer::Line { root: line.root, path: line.path, line: line.line };
    assert!(rig.run(|r| r.answer(seen.id, &seen.revision, &pick)).is_err());
    assert_eq!(rig.read("b/copy.md"), format!("- [ ] something else now ^{block}\n"));
}

/// 5: a library that can't be looked at may hold the line.
#[test]
fn nothing_is_gone_while_a_library_is_missing() {
    let (rig, _, block) = sent("- [ ] Pay rent");
    rig.write("b/m.md", &format!("- [ ] Pay rent ^{block}\n"));
    rig.move_away("b", rig.tmp.join("away"));
    fs::write(rig.file("a/n.md"), "nothing\n").unwrap();
    rig.reindex();
    rig.settle();
    assert!(!kinds(&rig).contains(&QuestionKind::Gone), "{:?}", rig.questions());
}

/// 6: the old id's task was deleted in Google, and the user sends the line again.
#[test]
fn sending_a_line_with_the_id_of_a_deleted_task_gets_a_new_id() {
    let rig = Rig::new();
    let old = rig.api().add("L1", json!({ "title": "t", "notes": "NoteDeck ^gt-zz11zz" }));
    rig.change(&old, json!({ "deleted": true }));
    rig.write("a/n.md", "\u{feff}- [ ] t 📅 2026-01-02 ^gt-zz11zz\r\nrest\r\n");
    rig.settle();
    assert_eq!(rig.read("a/n.md"), "\u{feff}- [ ] t 📅 2026-01-02 ^gt-zz11zz\r\nrest\r\n", "not without being sent");
    rig.send("a/n.md", 0);
    rig.settle();
    let block = rig.block("a/n.md");
    assert_ne!(block, "gt-zz11zz");
    assert_eq!(rig.read("a/n.md"), "\u{feff}- [ ] t 📅 2026-01-02 ^ID\r\nrest\r\n".replace("ID", &block));
    assert!(rig.links()[0].ours && rig.links()[0].block == block);
}

/// 7: a queued delete of a task that changed since.
#[test]
fn a_queued_delete_asks_when_the_task_changed() {
    for delete in [true, false] {
        let rig = Rig::new();
        let a = rig.api().add("L1", json!({ "title": "t" }));
        rig.settle();
        rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Delete)).unwrap();
        rig.change(&a, json!({ "title": "much more important" }));
        rig.settle();
        assert_eq!(rig.api().alive().len(), 1);
        assert_eq!(kinds(&rig), [QuestionKind::DeleteChanged]);
        assert_eq!(rig.questions()[0].title, "much more important");
        rig.answer(rig.questions()[0].id, if delete { Answer::DeleteInGoogle } else { Answer::UseGoogle });
        rig.settle();
        assert_eq!(rig.api().alive().len(), usize::from(!delete));
        assert!(rig.questions().is_empty() && status(&rig).waiting == 0);
    }
    // A tick queued before the delete is no change by somebody else.
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "t" }));
    rig.settle();
    rig.run(|r| {
        r.edit_google(&a, &GoogleTaskChange::Checked(true)).unwrap();
        r.edit_google(&a, &GoogleTaskChange::Delete).unwrap();
    });
    rig.settle();
    assert!(rig.api().alive().is_empty() && rig.questions().is_empty());
}

/// 8: what may drop a waiting change.
#[test]
fn only_a_refusal_of_the_change_itself_drops_it() {
    for (status_code, reason, kept) in [(403, "quotaExceeded", true), (403, "dailyLimitExceeded", true), (403, "forbidden", true), (400, "invalid", false)] {
        let rig = Rig::new();
        let a = rig.api().add("L1", json!({ "title": "secret words" }));
        rig.settle();
        rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Due(Some("2026-06-02".into())))).unwrap();
        rig.api().faults.push(("PATCH", "/tasks/", Fault::Reason(status_code, reason)));
        let _ = rig.sync();
        let now = status(&rig);
        assert_eq!(now.waiting, u32::from(kept), "{reason}");
        let error = now.error.expect(reason);
        assert!(!error.contains("secret"));
        if !kept {
            assert!(error.contains("due date"), "{error}");
        }
        rig.settle();
        assert_eq!(rig.api().tasks[&a].1.get("due").is_some(), kept, "{reason}");
    }
}

/// A task Google won't let anyone change waits by itself; the others go on.
#[test]
fn one_forbidden_change_does_not_stop_the_other_tasks() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "locked" }));
    rig.settle();
    rig.write("a/n.md", "- [ ] t\n");
    rig.send("a/n.md", 0);
    rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Checked(true))).unwrap();
    rig.api().faults.push(("PATCH", "/tasks/", Fault::Reason(403, "forbidden")));
    rig.sync().unwrap();
    assert_eq!(rig.api().alive().len(), 2, "the note's task was sent all the same");
    assert_eq!(status(&rig).waiting, 1, "the refused change is kept");
    assert!(status(&rig).error.is_some());
}

#[test]
fn a_refused_insert_is_tried_again_for_another_list() {
    let rig = Rig::new();
    rig.api().lists.push(("L2".into(), "Other".into()));
    rig.run(|r| {
        r.fetch().unwrap();
        r.set_lists(Some("L1".into()), &["L1".into()]).unwrap();
    });
    rig.write("a/n.md", "- [ ] t\n");
    rig.api().faults.push(("POST", "/tasks", Fault::Status(400)));
    rig.send("a/n.md", 0);
    rig.sync().unwrap();
    assert!(rig.api().alive().is_empty());
    rig.run(|r| r.set_lists(Some("L2".into()), &["L1".into()])).unwrap();
    rig.sync().unwrap();
    assert_eq!(rig.api().alive().len(), 1);
}

/// 9: a move between lists while the lists are being read looks like a deletion.
#[test]
fn a_task_moved_between_lists_during_a_fetch_is_not_deleted() {
    let rig = Rig::new();
    rig.api().lists.push(("L2".into(), "Other".into()));
    rig.run(|r| {
        r.fetch().unwrap();
        r.set_lists(Some("L2".into()), &["L2".into()]).unwrap();
    });
    rig.write("a/n.md", "- [ ] t\n");
    rig.send("a/n.md", 0);
    rig.settle();
    let (id, block) = (rig.id(), rig.block("a/n.md"));
    rig.api().advance(600);
    // L1 has been read when this happens, just before L2 is.
    let (old, notes) = (id.clone(), format!("NoteDeck ^{block}"));
    rig.api().on_list = Some((
        "L2".into(),
        Box::new(move |api| {
            api.change(&old, json!({ "deleted": true }));
            api.add("L1", json!({ "title": "t", "notes": notes }));
        }),
    ));
    rig.sync().unwrap();
    rig.settle();
    assert_eq!(rig.read("a/n.md"), format!("- [ ] t ^{block}\n"));
    assert_eq!(rig.links().len(), 1);
    assert_ne!(rig.links()[0].task_id, id);
}

/// 10: left out of a full list is not deleted, also for waiting changes.
#[test]
fn a_full_list_without_the_task_keeps_its_queued_change() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "t" }));
    rig.settle();
    rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Checked(true))).unwrap();
    rig.api().unlisted.push(a.clone());
    rig.later(2 * 24 * 60 * 60);
    rig.settle();
    assert_eq!(rig.api().tasks[&a].1["status"], "completed");
}

/// 11: one link per Google task, also with two processes.
#[test]
fn two_processes_adding_the_same_task_write_one_line() {
    for point in ["add-recorded", "add-written", "before-add"] {
        let rig = Rig::new();
        let a = rig.api().add("L1", json!({ "title": "Call Bob" }));
        rig.write("a/n.md", "x\n");
        rig.write("a/m.md", "y\n");
        rig.settle();
        let other = rig.another();
        let task = a.clone();
        *rig.at.borrow_mut() = Some((
            point,
            Box::new(move |_: &Rig| {
                let _ = other.run(|r| r.add_to_note(&task, Some((1, "n.md".into()))));
            }),
        ));
        let _ = rig.run(|r| r.add_to_note(&a, Some((1, "n.md".into()))));
        assert!(rig.at.borrow().is_none(), "{point} was reached");
        rig.settle();
        assert_eq!(rig.read("a/n.md").matches("Call Bob").count(), 1, "{point}: {:?}", rig.read("a/n.md"));
        assert_eq!(rig.links().len(), 1);
    }
}

#[test]
fn a_second_process_sending_during_a_send_or_a_round_makes_one_task() {
    for point in ["send-recorded", "send-marked", "before-insert", "after-insert"] {
        let rig = Rig::new();
        rig.write("a/n.md", "- [ ] one\n");
        let other = rig.another();
        *rig.at.borrow_mut() = Some((
            point,
            Box::new(move |_: &Rig| {
                let task = other.task("a/n.md", 0);
                let _ = other.run(|r| r.prepare_send(&task));
            }),
        ));
        let task = rig.task("a/n.md", 0);
        let _ = rig.run(|r| r.prepare_send(&task));
        let _ = rig.sync();
        rig.later(GRACE + 1);
        rig.settle();
        assert_eq!(rig.api().alive().len(), 1, "{point}");
        assert_eq!(rig.links().len(), 1, "{point}");
        assert_eq!(rig.read("a/n.md"), format!("- [ ] one ^{}\n", rig.block("a/n.md")), "{point}");
    }
}

/// 12: pairing does not swallow what was waiting for the task.
#[test]
fn a_queued_change_survives_pairing() {
    for delete in [true, false] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        forget_and_sign_in(&rig);
        rig.run(|r| r.fetch()).unwrap();
        let change = if delete { GoogleTaskChange::Delete } else { GoogleTaskChange::Checked(true) };
        rig.run(|r| r.edit_google(&id, &change)).unwrap();
        rig.settle();
        if delete {
            assert!(rig.api().alive().is_empty());
            assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay rent ^{block}")));
        } else {
            assert_eq!(rig.only_task()["status"], "completed");
            assert_eq!(rig.read("a/n.md"), note(&format!("- [x] Pay rent ^{block}")));
        }
    }
}

/// 13: a problem goes when what it was about does.
#[test]
fn problems_are_cleared_when_they_are_over() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.write("a/n.md", &note(&format!("- [ ] Other ^{block}")));
    rig.api().faults.push(("PATCH", "/tasks/", Fault::Status(400)));
    rig.sync().unwrap();
    assert!(status(&rig).error.is_some());
    // Google is changed to the same words: nothing is left to say.
    rig.change(&id, json!({ "title": "Other" }));
    rig.settle();
    assert_eq!(status(&rig).error, None);

    let rig = Rig::new();
    rig.write("a/n.md", "- [ ] t\n");
    rig.prepare("a/n.md", 0).unwrap();
    let block = rig.block("a/n.md");
    rig.write("a/n.md", &format!("- [ ] {} ^{block}\n", "x".repeat(1100)));
    rig.sync().unwrap();
    assert!(status(&rig).error.is_some());
    rig.write("a/n.md", &format!("- [ ] short ^{block}\n"));
    rig.settle();
    assert_eq!(status(&rig).error, None);
}

/// 14: lists come from what is stored, and a disconnect ends a pause.
#[test]
fn lists_do_not_wait_for_google() {
    let rig = Rig::new();
    for _ in 0..8 {
        rig.api().faults.push(("GET", "/users/@me/lists", Fault::Status(429)));
    }
    let requests = rig.fake.requests();
    assert_eq!(rig.run(|r| r.lists()).unwrap().len(), 1);
    assert_eq!(rig.fake.requests(), requests);
    assert!(rig.clock.slept.lock().unwrap().is_empty());
}

#[test]
fn nothing_is_sent_after_a_change_of_account_data_during_a_pause() {
    let rig = Rig::new();
    rig.write("a/n.md", "- [ ] t\n");
    rig.prepare("a/n.md", 0).unwrap();
    for _ in 0..4 {
        rig.api().faults.push(("POST", "/tasks", Fault::Status(429)));
    }
    let dir = rig.tmp.join("google");
    *rig.clock.on_sleep.lock().unwrap() = Some(Box::new(move || {
        // As when another NoteDeck disconnects.
        Store::delete(&dir).unwrap();
    }));
    assert!(rig.sync().is_err());
    assert_eq!(rig.fake.writes().len(), 1, "not sent again");
}

#[test]
fn a_disconnect_at_any_point_of_a_round_stops_it() {
    for point in ["after-fetch", "before-insert", "after-insert", "after-note-write", "before-patch", "after-patch"] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        rig.write("a/n.md", &format!("- [x] Pay rent ^{block}\n- [ ] second\n"));
        rig.prepare("a/n.md", 1).unwrap();
        rig.change(&id, json!({ "title": "From Google" }));
        type Seen = (Vec<(PathBuf, Vec<u8>)>, usize);
        let seen: std::rc::Rc<RefCell<Option<Seen>>> = Default::default();
        let keep = seen.clone();
        *rig.at.borrow_mut() = Some((
            point,
            Box::new(move |rig: &Rig| {
                rig.google.disconnect().unwrap();
                *keep.borrow_mut() = Some((rig.notes(), rig.fake.writes().len()));
            }),
        ));
        let _ = rig.sync();
        let (notes, writes) = seen.borrow_mut().take().unwrap_or_else(|| panic!("{point} not reached"));
        // An insert that had started may be the last thing.
        let more = usize::from(point == "before-insert" && rig.fake.writes().len() > writes);
        assert_eq!(rig.fake.writes().len(), writes + more, "{point}");
        assert_eq!(more, 0, "{point}: sent after the disconnect");
        assert_eq!(rig.notes(), notes, "{point}");
        assert!(!rig.tmp.join("google/sync.db").exists(), "{point}");
    }
}

#[test]
fn incremental_fetches_leave_old_changes_out() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "old" }));
    rig.api().advance(600);
    rig.api().add("L1", json!({ "title": "newer" }));
    rig.sync().unwrap();
    rig.sync().unwrap();
    let seen = rig.fake.seen("/tasks/v1/lists/L1/tasks");
    let min = seen.last().unwrap().field("updatedMin").expect("incremental").to_string();
    assert!(rig.api().tasks[&a].1["updated"].as_str().unwrap() < min.as_str(), "the old task is outside");
    assert_eq!(rig.run(|r| r.local(|s| s.remotes(&r.sub))).unwrap().len(), 2, "and still known");
}

/// The process that takes over the app lock starts syncing.
#[test]
fn a_due_round_waits_for_whoever_holds_the_lock() {
    let rig = Rig::new();
    let engine = Engine::default();
    engine.indexed(1);
    engine.indexed(2);
    engine.request();
    assert!(!engine.wait(&rig.state, || 1000, || true, || false));
    assert!(engine.wait(&rig.state, || 1002, || true, || true));
}

/// Calls `wait` on a thread of its own and tells when each call returns.
fn waiting_thread<'a>(
    scope: &'a std::thread::Scope<'a, '_>,
    work: impl Fn() -> bool + Send + 'a,
    calls: usize,
) -> std::sync::mpsc::Receiver<bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    scope.spawn(move || {
        for _ in 0..calls {
            let _ = tx.send(work());
        }
    });
    rx
}

#[test]
fn without_an_account_the_sync_sleeps_until_something_is_asked() {
    let rig = Rig::new();
    let engine = Engine::default();
    let connected = std::sync::atomic::AtomicBool::new(false);
    let is_connected = || connected.load(std::sync::atomic::Ordering::SeqCst);
    let state = &rig.state;
    std::thread::scope(|scope| {
        let rounds = waiting_thread(scope, || engine.wait(state, || 1000, is_connected, || true), 2);
        let calendar = waiting_thread(scope, || { engine.wait_calendar(|| true); true }, 1);
        // With a timer they would be back after one and two seconds.
        assert!(rounds.recv_timeout(Duration::from_millis(2600)).is_err(), "no wake-up");
        assert!(calendar.try_recv().is_err(), "no wake-up");
        // Waking them changes nothing while there is still no account.
        engine.wake_up();
        assert!(rounds.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(calendar.try_recv().is_err());
        engine.request_calendar();
        assert!(calendar.recv_timeout(Duration::from_secs(5)).unwrap(), "a request is served");
        // An account appears (another NoteDeck signed in): the timers run again.
        connected.store(true, std::sync::atomic::Ordering::SeqCst);
        engine.wake_up();
        assert!(rounds.recv_timeout(Duration::from_secs(10)).is_ok());
        assert!(rounds.recv_timeout(Duration::from_secs(10)).is_ok(), "and keep running");
    });
}

#[test]
fn an_absent_library_is_still_looked_for_without_an_account() {
    let rig = Rig::new();
    let engine = Engine::default();
    let state = &rig.state;
    std::thread::scope(|scope| {
        let rounds = waiting_thread(scope, || engine.wait(state, || 1000, || false, || true), 3);
        assert!(rounds.recv_timeout(Duration::from_millis(300)).is_err(), "asleep");
        // Marking it wakes the sleeper, which from then on looks every two seconds.
        engine.mark_absent(1);
        assert!(rounds.recv_timeout(Duration::from_secs(1)).is_ok());
        assert_eq!(engine.take_returned(state).iter().map(|r| r.id).collect::<Vec<_>>(), [1], "its folder is there again");
        // If the thread was already looking again, that look ends with its timer. After that nothing
        // is absent. On a busy computer it may not have come that far, and sleeps at once.
        let under_way = rounds.recv_timeout(Duration::from_secs(3)).is_ok();
        assert!(rounds.recv_timeout(Duration::from_millis(2600)).is_err(), "asleep again");
        for _ in 0..if under_way { 1 } else { 2 } {
            engine.request();
            assert!(rounds.recv_timeout(Duration::from_secs(5)).unwrap(), "until asked");
        }
    });
}

/// 15: the screens are told which answers can't be used.
#[test]
fn a_conflict_says_which_answer_is_impossible() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.change(&id, json!({ "title": "due:2026-01-01" }));
    rig.settle();
    let q = rig.questions().remove(0);
    assert_eq!((q.can_use_note, q.can_use_google), (true, false));
    assert!(rig.run(|r| r.answer(q.id, &q.revision, &Answer::UseGoogle)).is_err());
    // Both sides changed, and the note's title is too long for Google.
    rig.write("a/n.md", &note(&format!("- [ ] {} ^{block}", "y".repeat(1100))));
    rig.change(&id, json!({ "title": "fine" }));
    rig.settle();
    let q = rig.questions().remove(0);
    assert_eq!((q.can_use_note, q.can_use_google), (false, true));
}

#[test]
fn a_real_pause_ends_at_once_when_the_request_is_over() {
    let started = std::time::Instant::now();
    super::http::SystemClock.pause(std::time::Duration::from_secs(60), &|| false);
    assert!(started.elapsed().as_secs() < 30);
}

#[test]
fn a_confirmed_deletion_is_not_confirmed_again_every_round() {
    let (rig, id, _) = sent("- [ ] Pay rent");
    rig.api().add("L1", json!({ "title": "stays" }));
    // The note is away, so the link has to wait with its task deleted.
    fs::remove_file(rig.file("a/n.md")).unwrap();
    rig.reindex();
    rig.change(&id, json!({ "deleted": true }));
    rig.settle();
    let (lists, gets) = (rig.fake.seen("/tasks/v1/lists/L1/tasks").len(), rig.fake.seen(&format!("/tasks/v1/lists/L1/tasks/{id}")).len());
    rig.sync().unwrap();
    let seen = rig.fake.seen("/tasks/v1/lists/L1/tasks");
    assert!(seen[lists..].iter().all(|s| s.field("updatedMin").is_some()), "no full read");
    assert_eq!(rig.fake.seen(&format!("/tasks/v1/lists/L1/tasks/{id}")).len(), gets);
}

// ------------------------------------------------------------------ final review

fn error_of(rig: &Rig) -> String {
    status(rig).error.unwrap_or_default()
}

/// 1: a pause that ends by itself does not let an old copy speak for the task.
#[test]
fn an_old_copy_left_after_a_duplicate_is_asked_about() {
    for google_newer in [false, true] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        // The line is edited and synced; an old copy of it turns up, and the line goes.
        rig.write("a/n.md", &note(&format!("- [ ] Pay the new rent ^{block}")));
        rig.settle();
        rig.write("b/old.md", &format!("- [ ] Pay rent ^{block}\n"));
        rig.settle();
        assert_eq!(kinds(&rig), [QuestionKind::Duplicate]);
        if google_newer {
            rig.change(&id, json!({ "title": "Newest from Google" }));
        }
        rig.write("a/n.md", "nothing\n");
        let writes = rig.fake.writes().len();
        rig.settle();
        let google = if google_newer { "Newest from Google" } else { "Pay the new rent" };
        assert_eq!(rig.only_task()["title"], google);
        assert_eq!(rig.fake.writes().len(), writes);
        assert_eq!(rig.read("b/old.md"), format!("- [ ] Pay rent ^{block}\n"));
        assert_eq!(kinds(&rig), [QuestionKind::Conflict], "google newer: {google_newer}");
        // Asked until answered.
        rig.settle();
        rig.answer(rig.questions()[0].id, Answer::UseGoogle);
        assert_eq!(rig.read("b/old.md"), format!("- [ ] {google} ^{block}\n"));
        rig.settle();
    }
}

/// 2: the user's own change is not a conflict with the user.
#[test]
fn a_change_made_while_another_is_on_its_way_is_not_a_conflict() {
    for lost_reply in [false, true] {
        for then in ["due", "delete"] {
            let rig = Rig::new();
            let a = rig.api().add("L1", json!({ "title": "t", "due": "2026-06-01T00:00:00.000Z" }));
            rig.settle();
            let first = if then == "due" { GoogleTaskChange::Due(Some("2026-06-02".into())) } else { GoogleTaskChange::Checked(true) };
            let second = if then == "due" { GoogleTaskChange::Due(Some("2026-06-03".into())) } else { GoogleTaskChange::Delete };
            rig.run(|r| r.edit_google(&a, &first)).unwrap();
            if lost_reply {
                rig.api().faults.push(("PATCH", "/tasks/", Fault::LoseReply));
                assert!(rig.sync().is_err() || lost_reply);
                rig.run(|r| r.edit_google(&a, &second)).unwrap();
            } else {
                let (task, change) = (a.clone(), second.clone());
                *rig.at.borrow_mut() = Some(("queued-patch", Box::new(move |rig: &Rig| {
                    rig.run(|r| r.edit_google(&task, &change)).unwrap();
                })));
                rig.sync().unwrap();
            }
            rig.settle();
            assert!(rig.questions().is_empty(), "{then}, lost: {lost_reply}: {:?}", rig.questions());
            if then == "due" {
                assert_eq!(rig.api().tasks[&a].1["due"], "2026-06-03T00:00:00.000Z");
            } else {
                assert_eq!(rig.api().tasks[&a].1["deleted"], true);
            }
            assert_eq!(status(&rig).waiting, 0);
        }
    }
}

/// 3
#[test]
fn a_refusal_is_no_longer_reported_when_it_is_over() {
    // Kept, and accepted at the next round.
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "t" }));
    rig.settle();
    rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Checked(true))).unwrap();
    rig.api().faults.push(("PATCH", "/tasks/", Fault::Status(409)));
    rig.sync().unwrap();
    assert!(!error_of(&rig).is_empty());
    rig.settle();
    assert_eq!(error_of(&rig), "");
    // Dropped, and the task is deleted afterwards.
    rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Due(Some("2026-06-02".into())))).unwrap();
    rig.api().faults.push(("PATCH", "/tasks/", Fault::Status(400)));
    rig.sync().unwrap();
    assert!(error_of(&rig).contains("due date"));
    rig.change(&a, json!({ "deleted": true }));
    rig.settle();
    assert_eq!(error_of(&rig), "");
}

/// 4: "Stop syncing" on another computer that shares the notes takes the ID off the line.
#[test]
fn a_line_that_lost_its_id_is_not_reported_as_gone() {
    for link_again in [true, false] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        rig.write("a/n.md", &note("- [ ] Pay rent"));
        let writes = rig.fake.writes().len();
        rig.settle();
        assert_eq!(kinds(&rig), [QuestionKind::IdRemoved]);
        let q = rig.questions().remove(0);
        assert!(q.choose_line && q.lines.len() == 1, "{q:?}");
        assert!(rig.run(|r| r.answer(q.id, &q.revision, &Answer::DeleteInGoogle)).is_err());
        assert_eq!(rig.fake.writes().len(), writes);
        if link_again {
            let l = q.lines[0].clone();
            rig.answer(q.id, Answer::Line { root: l.root, path: l.path, line: l.line });
            assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay rent ^{block}")));
            rig.change(&id, json!({ "title": "Again" }));
            rig.settle();
            assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Again ^{block}")));
        } else {
            rig.answer(q.id, Answer::Unlink);
            rig.settle();
            assert!(rig.links().is_empty());
            assert_eq!(rig.read("a/n.md"), note("- [ ] Pay rent"));
        }
        assert!(rig.questions().is_empty());
        assert_eq!(rig.api().alive().len(), 1);
    }
    // Two lines that could be it: only stopping is offered.
    let (rig, _, _) = sent("- [ ] Pay rent");
    rig.write("a/n.md", "- [ ] Pay rent\n- [ ] Pay rent\n");
    rig.settle();
    let q = rig.questions().remove(0);
    assert_eq!((q.kind, q.choose_line), (QuestionKind::IdRemoved, false));
    // A text that was seen in the line but never agreed on.
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.busy.borrow_mut().insert(rig.file("a/n.md"));
    rig.write("a/n.md", &note(&format!("- [ ] Pay rent today ^{block}")));
    rig.settle();
    rig.write("a/n.md", &note("- [ ] Pay rent today"));
    rig.busy.borrow_mut().clear();
    let _ = id;
    rig.settle();
    assert_eq!(kinds(&rig), [QuestionKind::IdRemoved]);
}

/// 5
#[test]
fn a_library_that_is_missing_at_start_holds_nothing_up_and_is_taken_when_it_appears() {
    let rig = Rig::new();
    rig.move_away("b", rig.tmp.join("away"));
    let engine = Engine::default();
    engine.mark_absent(2);
    engine.indexed(1);
    assert!(engine.ready(&rig.state));
    assert!(engine.take_returned(&rig.state).is_empty());
    fs::rename(rig.tmp.join("away"), rig.tmp.join("b")).unwrap();
    assert!(engine.ready(&rig.state), "not held up before it is activated");
    let back = engine.take_returned(&rig.state);
    assert_eq!(back.iter().map(|r| r.id).collect::<Vec<_>>(), [2]);
    assert!(engine.take_returned(&rig.state).is_empty(), "once");
    assert!(!engine.ready(&rig.state), "being indexed now");
    engine.indexed(2);
    assert!(engine.ready(&rig.state));
}

/// 6
#[test]
fn an_unreadable_note_is_named_and_only_blocks_when_it_may_hold_the_line() {
    // Only a mention in it: the readable home line goes on.
    let (rig, id, block) = sent("- [ ] Pay rent");
    fs::write(rig.file("b/x.md"), [format!("about ^{block}\n").as_bytes(), &[0xff]].concat()).unwrap();
    rig.reindex();
    rig.change(&id, json!({ "title": "New" }));
    rig.settle();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] New ^{block}")));
    // A task line with the ID in it: may be a duplicate, so wait and say which file.
    fs::write(rig.file("b/x.md"), [format!("- [ ] copy ^{block}\n").as_bytes(), &[0xff]].concat()).unwrap();
    rig.reindex();
    rig.change(&id, json!({ "title": "Newer" }));
    rig.settle();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] New ^{block}")));
    assert!(error_of(&rig).contains("x.md"), "{}", error_of(&rig));
    fs::remove_file(rig.file("b/x.md")).unwrap();
    rig.reindex();
    rig.settle();
    assert_eq!(error_of(&rig), "");
    // The home note itself.
    fs::write(rig.file("a/n.md"), [0xff, 0xfe]).unwrap();
    rig.reindex();
    rig.settle();
    assert!(error_of(&rig).contains("n.md"));
    assert!(rig.questions().is_empty());
}

/// Three tasks sent from one note: their Google IDs.
fn three() -> (Rig, Vec<String>) {
    let rig = Rig::new();
    rig.write("a/n.md", "- [ ] one\n- [ ] two\n- [ ] three\n- [ ] four\n");
    for n in 0..4 {
        rig.send("a/n.md", n);
    }
    rig.settle();
    let ids = rig.links().into_iter().map(|l| l.task_id).collect();
    (rig, ids)
}

/// 7
#[test]
fn one_task_that_keeps_failing_does_not_starve_the_others() {
    let (rig, ids) = three();
    rig.api().broken.push((format!("tasks/{}", ids[0]), 500));
    rig.change(&ids[0], json!({ "title": "one!" }));
    rig.change(&ids[1], json!({ "title": "two!" }));
    rig.sync().unwrap();
    assert!(rig.read("a/n.md").contains("two!"));
    assert!(error_of(&rig).contains("n.md"), "{}", error_of(&rig));
    // Several in a row: something bigger is wrong, and the round stops.
    for id in &ids[1..3] {
        rig.api().broken.push((format!("tasks/{id}"), 500));
    }
    rig.change(&ids[1], json!({ "title": "two!!" }));
    rig.change(&ids[2], json!({ "title": "three!" }));
    rig.change(&ids[3], json!({ "title": "four!" }));
    assert!(rig.sync().is_err());
    assert!(!rig.read("a/n.md").contains("four!"), "stopped before the fourth");
    rig.api().broken.clear();
    rig.settle();
    assert!(rig.read("a/n.md").contains("four!"));
    assert_eq!(error_of(&rig), "");
}

/// 8
#[test]
fn a_400_for_the_wrong_list_still_finds_the_task_or_says_why_not() {
    let rig = Rig::new();
    rig.api().lists.push(("L2".into(), "Other".into()));
    rig.run(|r| {
        r.fetch().unwrap();
        r.set_lists(Some("L2".into()), &["L2".into()]).unwrap();
    });
    rig.write("a/n.md", "- [ ] t\n");
    rig.send("a/n.md", 0);
    rig.settle();
    let (id, block) = (rig.id(), rig.block("a/n.md"));
    // The copy is gone from the full list, and asking the first list says 400.
    let forget = |rig: &Rig| {
        rig.run(|r| {
            r.local(|s| {
                s.conn.execute("DELETE FROM remote", []).map_err(super::store::err)?;
                s.conn.execute("UPDATE links SET list_id = 'L1'", []).map_err(super::store::err)
            })
        })
        .unwrap();
    };
    rig.api().unlisted.push(id.clone());
    rig.api().broken.push((format!("lists/L1/tasks/{id}"), 400));
    forget(&rig);
    rig.sync().unwrap();
    assert_eq!(rig.run(|r| r.local(|s| s.remote(&r.sub, &id))).unwrap().unwrap().list_id, "L2");
    // Nowhere answers but with 400: said, and nothing is concluded from it.
    rig.api().broken.push((format!("lists/L2/tasks/{id}"), 400));
    forget(&rig);
    rig.settle();
    assert!(error_of(&rig).contains("400"), "{}", error_of(&rig));
    assert_eq!(rig.read("a/n.md"), format!("- [ ] t ^{block}\n"));
    assert_eq!(rig.links().len(), 1);
}

/// 9
#[test]
fn a_google_title_that_would_run_or_load_something_is_not_written_silently() {
    for bad in [
        "<img src=https://evil.example/x> hi",
        "<script>fetch('https://evil.example')</script>",
        "![](https://evil.example/p.png)",
        "see ![[Secret]]",
        "<a href=https://evil.example>x</a>",
        "[x](javascript:alert(1))",
        "vector<int> size",
        "a <!-- b",
    ] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        rig.change(&id, json!({ "title": bad }));
        rig.settle();
        if bad == "a <!-- b" {
            // Harmless alone: an unclosed comment is shown as written.
            continue;
        }
        assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] Pay rent ^{block}")), "{bad}");
        let q = rig.questions().remove(0);
        assert!(q.detail.contains("HTML") && q.can_use_google && q.can_use_note, "{bad}: {q:?}");
        assert_eq!(q.google_value, bad);
        // The user may still want it.
        rig.answer(q.id, Answer::UseGoogle);
        assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] {bad} ^{block}")));
        rig.settle();
        assert!(rig.questions().is_empty());
    }
    for fine in ["a < b", "x > 3 && y < 4", "R&D <3", "mail me@example.com", "https://example.com/a?b=1&c=2", "`<b>` in code", "[docs](https://example.com)", "C++ templates"] {
        let (rig, id, block) = sent("- [ ] Pay rent");
        rig.change(&id, json!({ "title": fine }));
        rig.settle();
        assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] {fine} ^{block}")), "{fine}");
    }
}

#[test]
fn such_a_title_is_not_added_to_a_note() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "<img src=https://evil.example/x>" }));
    rig.write("a/n.md", "text\n");
    rig.settle();
    assert!(rig.run(|r| r.add_to_note(&a, Some((1, "n.md".into())))).unwrap_err().contains("HTML"));
    assert_eq!(rig.read("a/n.md"), "text\n");
    assert!(rig.links().is_empty());
}

#[test]
fn control_and_direction_characters_are_left_out_without_a_loop() {
    let (rig, id, block) = sent("- [ ] Pay rent");
    rig.change(&id, json!({ "title": "in\u{202e}voice\u{7} \u{2066}now \u{1f469}\u{200d}\u{1f4bb}" }));
    rig.settle();
    assert_eq!(rig.read("a/n.md"), note(&"- [ ] invoice now \u{1f469}\u{200d}\u{1f4bb} ^ID".replace("ID", &block)));
    assert!(rig.questions().is_empty());
    // A note with such characters and a Google title without them are the same.
    let (rig, _, _) = sent("- [ ] a\u{202e}b");
    assert_eq!(rig.only_task()["title"], "ab");
    rig.settle();
    assert!(rig.read("a/n.md").contains("a\u{202e}b"), "the note is not rewritten for it");
}

/// A second process working while a round is held up at Google.
#[test]
fn a_second_process_on_its_own_thread_during_a_round() {
    for add in [false, true] {
        let rig = Rig::new();
        let a = rig.api().add("L1", json!({ "title": "Call Bob" }));
        rig.write("a/n.md", "- [ ] one\n");
        rig.settle();
        rig.fake.hold(Some("/tasks/v1/users/@me/lists"));
        let asked = rig.fake.seen("/tasks/v1/users/@me/lists").len();
        let (tmp, fake, api, clock, keyring) = (rig.tmp.clone(), rig.fake.clone(), rig.api.clone(), rig.clock.clone(), rig.keyring.clone());
        let task = a.clone();
        let other = std::thread::spawn(move || {
            while fake.seen("/tasks/v1/users/@me/lists").len() == asked {
                std::thread::yield_now();
            }
            let state = AppState::for_test(&tmp.join("state2"), &[&tmp.join("a"), &tmp.join("b")]);
            state.config.lock().unwrap().daily_root = 1;
            let other = Rig::build(tmp, state, fake, api, clock, keyring, true);
            for root in other.state.roots() {
                other.index(root.id);
            }
            if add {
                other.run(|r| r.add_to_note(&task, Some((2, "added.md".into())))).map(|_| ()).unwrap();
            } else {
                let line = other.task("a/n.md", 0);
                other.run(|r| r.prepare_send(&line)).map(|_| ()).unwrap();
            }
            other.fake.hold(None);
        });
        if add {
            fs::write(rig.file("b/added.md"), "").unwrap();
        }
        let _ = rig.sync();
        other.join().unwrap();
        rig.reindex();
        rig.later(GRACE + 1);
        rig.settle();
        assert_eq!(rig.links().len(), 1, "add: {add}");
        assert_eq!(rig.api().alive().len(), if add { 1 } else { 2 });
        let (path, text) = if add { ("b/added.md", "Call Bob") } else { ("a/n.md", "one") };
        assert_eq!(rig.read(path).matches(text).count(), 1);
        assert_eq!(rig.read(path).matches("^gt-").count(), 1);
    }
}

#[test]
fn a_400_when_only_asking_never_drops_a_queued_change() {
    let rig = Rig::new();
    let a = rig.api().add("L1", json!({ "title": "t" }));
    rig.settle();
    rig.run(|r| r.edit_google(&a, &GoogleTaskChange::Checked(true))).unwrap();
    rig.api().broken.push((format!("lists/L1/tasks/{a}"), 400));
    rig.sync().unwrap();
    assert_eq!(status(&rig).waiting, 1);
    assert!(error_of(&rig).contains("kept"), "{}", error_of(&rig));
    rig.api().broken.clear();
    rig.settle();
    assert_eq!(rig.api().tasks[&a].1["status"], "completed");
    assert_eq!(error_of(&rig), "");
}

#[test]
fn a_line_that_cannot_take_its_id_back_is_said() {
    let (rig, _, _) = sent("- [ ] Pay rent");
    rig.write("a/n.md", "- [ ] Pay rent \\\nmore\n");
    rig.settle();
    let q = rig.questions().remove(0);
    assert_eq!(q.kind, QuestionKind::IdRemoved);
    let l = q.lines[0].clone();
    rig.answer(q.id, Answer::Line { root: l.root, path: l.path, line: l.line });
    rig.settle();
    assert_eq!(kinds(&rig), [QuestionKind::IdRemoved], "asked again, not retried silently");
    assert!(!error_of(&rig).is_empty());
}

#[test]
fn a_line_looked_for_while_a_library_is_missing_is_said() {
    let (rig, _, _) = sent("- [ ] Pay rent");
    rig.move_away("b", rig.tmp.join("away"));
    rig.write("a/n.md", "nothing\n");
    rig.settle();
    assert!(rig.questions().is_empty());
    assert!(error_of(&rig).contains("not available"), "{}", error_of(&rig));
    fs::rename(rig.tmp.join("away"), rig.tmp.join("b")).unwrap();
    rig.reindex();
    rig.settle();
    assert_eq!(kinds(&rig), [QuestionKind::Gone]);
    assert_eq!(error_of(&rig), "");
}

#[test]
fn a_linked_task_given_its_own_block_id_stays_linked() {
    let (rig, id, block) = sent("- [ ] t");
    // "Copy link to block" puts the block's own id before the sync's.
    rig.write("a/n.md", &note(&format!("- [ ] t ^k3f9a2 ^{block}")));
    rig.sync().unwrap();
    assert_eq!(rig.links().len(), 1);
    assert_eq!(rig.links()[0].block, block);
    rig.change(&id, json!({ "title": "renamed in Google" }));
    rig.sync().unwrap();
    assert_eq!(rig.read("a/n.md"), note(&format!("- [ ] renamed in Google ^k3f9a2 ^{block}")));
    // Found again after a move into another note.
    rig.write("a/m.md", &format!("- [ ] renamed in Google ^k3f9a2 ^{block}\n"));
    rig.write("a/n.md", "# Home\n\n- [ ] other\n");
    rig.sync().unwrap();
    assert_eq!(rig.links()[0].path, "m.md");
    let task = rig.task("a/m.md", 0);
    rig.run(|r| r.unlink(&task)).unwrap();
    assert_eq!(rig.read("a/m.md"), "- [ ] renamed in Google ^k3f9a2\n");
    assert!(rig.links().is_empty());
}
