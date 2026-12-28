//! Crash recovery, the UI side: unsaved content is stored a few seconds after typing
//! (`drafts.rs` in the backend), removed once it is saved or discarded, and offered again by the
//! next start.

use std::cell::{Cell, RefCell};

use leptos::leptos_dom::helpers::{window_event_listener_untyped, TimeoutHandle};
use leptos::prelude::*;
use notedeck_types::{DiffLine, DraftContent, DraftInfo, DraftOutcome};
use serde_json::json;

use crate::conflict::diff_html;
use crate::dialogs::{confirm_box, modal, Btn, ModalRow, ModalSpec};
use crate::state::{Current, Store};
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::util::{shown_path, base_name, esc, fmt_when, spawn, timeout, toast_err};

/// A draft is written this long after the last change ...
const AFTER_MS: f64 = 3000.0;
/// ... and at least this often while typing goes on.
const AT_LEAST_MS: f64 = 10_000.0;

/// The pending write of one kind of draft.
#[derive(Default)]
struct Pending {
    timer: Option<TimeoutHandle>,
    since: Option<f64>,
}

impl Pending {
    fn schedule(&mut self, f: impl FnOnce() + 'static) {
        self.cancel_timer();
        let now = js_sys::Date::now();
        let since = *self.since.get_or_insert(now);
        self.timer = timeout((since + AT_LEAST_MS - now).clamp(0.0, AFTER_MS) as u64, f);
    }

    fn cancel_timer(&mut self) {
        if let Some(t) = self.timer.take() {
            t.clear();
        }
    }

    fn done(&mut self) {
        self.cancel_timer();
        self.since = None;
    }
}

#[derive(Default)]
struct Typing {
    file: Pending,
    note: Pending,
    /// The companion note text that may not be stored yet.
    note_text: Option<((u32, String), String)>,
    /// What was last written for the file, to skip unchanged content.
    last: Option<String>,
    /// The user discarded the text that is still in the editor.
    muted: bool,
}

thread_local! {
    static TYPING: RefCell<Typing> = RefCell::default();
    static REV: Cell<u64> = const { Cell::new(0) };
}

fn typing<T>(f: impl FnOnce(&mut Typing) -> T) -> T {
    TYPING.with(|t| f(&mut t.borrow_mut()))
}

/// Rising, also across reloads of the window.
fn next_rev() -> u64 {
    REV.with(|r| {
        r.set((js_sys::Date::now() as u64).max(r.get() + 1));
        r.get()
    })
}

/// Any typing may leave something unsaved, also where the editor has not said so yet (a
/// spreadsheet cell being typed in). Leaving a field may take it back again (Escape).
pub fn watch_typing(store: Store) {
    for event in ["input", "focusout"] {
        let h = window_event_listener_untyped(event, move |_| store.draft_touch());
        on_cleanup(move || h.remove());
    }
}

/// A new editor is there: what was discarded is gone with the old one.
pub fn new_viewer() {
    typing(|t| t.muted = false);
}

async fn write(root: u32, path: &str, part: &str, kind: &str, base: &str, content: &DraftContent, seal: bool) -> Result<(), String> {
    let args = json!({
        "root": root, "path": path, "part": part, "kind": kind, "base": base,
        "rev": next_rev(), "content": content, "seal": seal,
    });
    invoke_unit("draft_write", &args).await
}

async fn clear(root: u32, path: &str, part: &str, rev: u64) {
    let _ = invoke_unit("draft_clear", &json!({ "root": root, "path": path, "part": part, "rev": rev })).await;
}

impl Store {
    /// Something may have changed: write the draft soon.
    pub fn draft_touch(self) {
        // Also before the editor has registered: the write checks again when it is due.
        typing(|t| t.file.schedule(move || spawn(async move { self.draft_write_now(false).await })));
    }

    /// The editor says it has unsaved changes.
    pub fn draft_changed(self) {
        typing(|t| t.muted = false);
        self.draft_touch();
    }

    async fn draft_write_now(self, seal: bool) {
        typing(|t| t.file.done());
        if crate::versions::restoring() {
            return self.draft_touch(); // the editor may still hold the old text
        }
        if typing(|t| t.muted) {
            return;
        }
        let Some(Current::Entry { root, path, kind, is_dir: false }) = self.current.get_untracked() else { return };
        let Some(api) = self.viewer.get_value().and_then(|v| v.disk) else { return };
        let dirty = self.dirty.get_untracked();
        let content = match (&api.draft, &api.mine) {
            (Some(unsaved), _) if dirty || kind == "sheet" => unsaved(),
            (None, Some(mine)) if dirty => Some(DraftContent::Text { text: mine() }),
            _ => None,
        };
        let Some(content) = content else {
            // What was stored for this file is no longer unsaved: typed and then taken back.
            let file = format!("{root}\0{path}\0");
            if typing(|t| t.last.as_ref().is_some_and(|l| l.starts_with(&file))) {
                self.draft_clear().await;
            }
            return;
        };
        let base = api.disk.version();
        let now = format!("{root}\0{path}\0{base}\0{}", serde_json::to_string(&content).unwrap_or_default());
        if !seal && typing(|t| t.last.as_ref() == Some(&now)) {
            return;
        }
        typing(|t| t.last = Some(now));
        if let Err(e) = write(root, &path, "file", &kind, &base, &content, seal).await {
            typing(|t| t.last = None);
            self.status.set(format!("Unsaved text could not be stored for recovery: {e}"));
        }
    }

    /// Keep what is unsaved now under a name of its own: the file is about to go away.
    pub async fn draft_seal(self) {
        self.draft_write_now(true).await;
    }

    /// The open file's editor content is saved. Which file and up to where is fixed by the
    /// call, not by when the future first runs.
    pub fn draft_clear(self) -> impl std::future::Future<Output = ()> {
        let target = match self.current.get_untracked() {
            Some(Current::Entry { root, path, is_dir: false, .. }) => Some((root, path, next_rev())),
            _ => None,
        };
        if target.is_some() {
            typing(|t| {
                t.file.done();
                t.last = None;
            });
        }
        async move {
            if let Some((root, path, rev)) = target {
                clear(root, &path, "file", rev).await;
                // Something may still be unsaved: a cell typed in while the save was running.
                self.draft_touch();
            }
        }
    }

    /// The user gave up the unsaved changes.
    pub async fn draft_discard(self) {
        typing(|t| t.muted = true);
        self.draft_clear().await;
    }

    /// A version from the history replaced what `of` had: this window's drafts of it are old.
    pub async fn draft_restored(self, root: u32, path: &str, note: bool) {
        typing(|t| {
            if note {
                t.note_text = None;
                t.note.done();
            } else {
                t.file.done();
                t.last = None;
            }
        });
        clear(root, path, if note { "note" } else { "file" }, next_rev()).await;
    }

    /// The text of this window's drafts under `path` is in no editor any more: later saves
    /// must not remove them.
    pub async fn draft_detach(self, root: u32, path: &str, part: Option<&str>) {
        let _ = invoke_unit("draft_detach", &json!({ "root": root, "path": path, "part": part })).await;
    }

    /// A note's save failed: store its latest text now.
    pub async fn draft_note_failed(self, target: &(u32, String), body: String) {
        let latest = typing(|t| {
            t.note.done();
            t.note_text.as_ref().filter(|(to, _)| to == target).map(|(_, b)| b.clone())
        });
        let _ = write(target.0, &target.1, "note", "note", "", &DraftContent::Text { text: latest.unwrap_or(body) }, false).await;
    }

    pub fn draft_note_changed(self, target: (u32, String), body: String) {
        typing(|t| {
            t.note_text = Some((target, body));
            t.note.schedule(move || {
                spawn(async move {
                    typing(|t| t.note.done());
                    if crate::versions::restoring() {
                        return;
                    }
                    if let Some(((root, path), text)) = typing(|t| t.note_text.clone()) {
                        let _ = write(root, &path, "note", "note", "", &DraftContent::Text { text }, false).await;
                    }
                })
            });
        });
    }

    /// Call before saving a note; hand the result to `draft_note_saved`.
    pub fn draft_note_mark(self) -> u64 {
        next_rev()
    }

    pub async fn draft_note_saved(self, target: &(u32, String), body: &str, mark: u64) {
        typing(|t| {
            if t.note_text.as_ref().is_some_and(|(to, b)| to == target && b == body) {
                t.note_text = None;
                t.note.done();
            }
        });
        clear(target.0, &target.1, "note", mark).await;
    }

    /// A note could not be saved and is about to leave the screen.
    pub async fn draft_note_seal(self, target: &(u32, String), body: String) {
        typing(|t| {
            t.note_text = None;
            t.note.done();
        });
        let _ = write(target.0, &target.1, "note", "note", "", &DraftContent::Text { text: body }, true).await;
    }

    /// A file or folder was renamed or moved in the app.
    pub fn draft_moved(self, root: u32, path: &str, dest_root: u32, new_path: &str) {
        let args = json!({ "root": root, "path": path, "destRoot": dest_root, "newPath": new_path });
        spawn(async move {
            if let Err(e) = invoke_unit("draft_moved", &args).await {
                toast_err(format!("Unsaved drafts stayed under the old name: {e}"));
            }
        });
    }

    // ============================================================== at start

    /// Offer the drafts of earlier runs. Closing the dialog keeps them for the next start.
    pub async fn recover_drafts(self) {
        let mut drafts = match invoke::<_, Vec<DraftInfo>>("draft_list", &NoArgs {}).await {
            Ok(d) => d,
            Err(e) => return toast_err(format!("Cannot look for unsaved drafts: {e}")),
        };
        while !drafts.is_empty() {
            let mut spec = ModalSpec::new("Unsaved changes from last time");
            spec.message = "NoteDeck closed before these changes were saved.".into();
            spec.rows = drafts.iter().map(row).collect();
            spec.buttons = vec![Btn { label: "Decide later".into(), ..Default::default() }];
            spec.wide = true;
            let Some(r) = modal(spec).await else { return };
            let Some((action, id)) = r.button.split_once(':') else { return };
            let Some(info) = drafts.iter().find(|d| d.id == id).cloned() else { continue };
            let finished = match action {
                "compare" => {
                    compare(&info).await;
                    false
                }
                "discard" => discard(&info).await,
                _ => self.restore_draft(&info).await,
            };
            if finished {
                drafts.retain(|d| d.id != info.id);
            }
        }
    }

    /// True when the draft is dealt with.
    async fn restore_draft(self, info: &DraftInfo) -> bool {
        let mut mode = "restore";
        loop {
            let outcome = match invoke::<_, DraftOutcome>("draft_restore", &json!({ "id": info.id, "mode": mode })).await {
                Ok(o) => o,
                Err(e) => DraftOutcome::Kept { why: e, copy: false },
            };
            match outcome {
                DraftOutcome::Done { root, path } => {
                    // The draft of a single file: this window has to learn of it first.
                    if self.is_loose(root) {
                        self.ensure_loose(root).await;
                    }
                    self.load_tree(root).await;
                    self.reveal_in_tree(root, &path);
                    if self.is_current(root, &path) && self.is_file_open() {
                        self.rerender_view();
                        self.sync_notes_drawer().await;
                    } else {
                        self.open_entry(root, &path, None).await;
                    }
                    if info.note {
                        self.toggle_notes(Some(true));
                    }
                    // Only once it is on screen. Else the next start finds it stored and drops it.
                    if !self.is_current(root, &path) {
                        return false;
                    }
                    if let Err(e) = invoke_unit("draft_remove", &json!({ "id": info.id })).await {
                        toast_err(e);
                    }
                    return true;
                }
                DraftOutcome::Changed { overwrite, copy } => {
                    let mut spec = ModalSpec::new("The file has changed");
                    spec.message = format!(
                        "<b>{}</b> is no longer the version these changes were made to. Nothing has been written.{}",
                        esc(base_name(&info.path)),
                        if overwrite { " <b>Restore anyway</b> keeps the current version in the version history first." } else { "" }
                    );
                    spec.buttons = vec![Btn::cancel()];
                    if overwrite {
                        spec.buttons.push(Btn { danger: true, ..Btn::plain("Restore anyway", "anyway") });
                    }
                    if copy {
                        spec.buttons.push(Btn::primary("Save as a copy", "copy"));
                    }
                    mode = match modal(spec).await.as_ref().map(|r| r.button.as_str()) {
                        Some("anyway") => "anyway",
                        Some("copy") => "copy",
                        _ => return false,
                    };
                }
                DraftOutcome::Kept { why, copy } => {
                    let mut spec = ModalSpec::new("Not restored");
                    spec.message = format!("{}<br><br>The draft is kept.", esc(&why));
                    spec.buttons = if copy {
                        vec![Btn::cancel(), Btn::primary("Save as a copy", "copy")]
                    } else {
                        vec![Btn::primary("OK", "ok")]
                    };
                    if modal(spec).await.is_none_or(|r| r.button != "copy") {
                        return false;
                    }
                    mode = "copy";
                }
            }
        }
    }
}

fn row(d: &DraftInfo) -> ModalRow {
    if d.damaged {
        let discard = Btn { danger: true, ..Btn::plain("Discard", &format!("discard:{}", d.id)) };
        return ModalRow { label: "A damaged draft".into(), hint: format!("It can't be read and is kept at {}", shown_path(&d.path)), actions: vec![discard], dim: false };
    }
    let action = |label: &str, what: &str| Btn::plain(label, &format!("{what}:{}", d.id));
    ModalRow {
        label: if d.note { format!("{} (companion note)", d.path) } else { d.path.clone() },
        hint: format!("{} \u{b7} {}", shown_path(&d.library), fmt_when(d.time)),
        actions: vec![action("Restore", "restore"), action("Compare", "compare"), Btn { danger: true, ..action("Discard", "discard") }],
        dim: false,
    }
}

async fn compare(info: &DraftInfo) {
    let mut spec = ModalSpec::new(base_name(&info.path));
    spec.message = match invoke::<_, Vec<DiffLine>>("draft_diff", &json!({ "id": info.id })).await {
        Ok(lines) => diff_html(&lines, "Red lines are only in the file, green lines only in the draft."),
        Err(e) => esc(&e),
    };
    spec.buttons = vec![Btn::primary("Back", "back")];
    modal(spec).await;
}

async fn discard(info: &DraftInfo) -> bool {
    let msg = if info.damaged {
        format!("The damaged draft file \u{201c}{}\u{201d} will be deleted. This cannot be undone.", info.path)
    } else {
        format!("The unsaved changes to \u{201c}{}\u{201d} will be deleted. This cannot be undone.", base_name(&info.path))
    };
    if !confirm_box("Discard draft?", &msg, "Discard", true).await {
        return false;
    }
    match invoke_unit("draft_remove", &json!({ "id": info.id })).await {
        Ok(()) => true,
        Err(e) => {
            toast_err(e);
            false
        }
    }
}
