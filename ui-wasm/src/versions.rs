//! Version history dialog: the earlier versions of a file or of its companion note, how each
//! differs from what is there now, Restore and Save as a copy.

use leptos::prelude::*;
use notedeck_types::{HistoryPreview, HistoryVersion, CONFLICT_PREFIX};
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::conflict::diff_html;
use crate::dialogs::{confirm_box, focused, refocus, toast_action, trap_tab, versions_signal};
use crate::state::{use_store, Current, MainView, Store};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{base_name, esc, fmt_size, icon_view, query, spawn, timeout, toast, toast_err};

/// What the dialog shows the history of.
#[derive(Clone, Debug, PartialEq)]
pub struct VersionsOf {
    pub root: u32,
    pub path: String,
    /// The companion note of the file, not the file.
    pub note: bool,
}

impl VersionsOf {
    fn part(&self) -> &'static str {
        if self.note { "note" } else { "" }
    }
}

thread_local! {
    static OPENER: std::cell::RefCell<Option<web_sys::HtmlElement>> = const { std::cell::RefCell::new(None) };
}

pub fn is_open() -> bool {
    versions_signal().get_untracked().is_some()
}

thread_local! {
    static RESTORING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A restore is under way: the dialog stays, and no other file or dialog is opened.
pub fn restoring() -> bool {
    RESTORING.get()
}

pub fn close() {
    if is_open() && !restoring() {
        versions_signal().set(None);
        refocus(OPENER.with(|o| o.borrow_mut().take()));
    }
}

/// Local date and time, with `colon` between hours and minutes.
fn date_time(secs: i64, colon: char) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(secs as f64 * 1000.0));
    format!(
        "{:04}-{:02}-{:02} {:02}{colon}{:02}",
        d.get_full_year(),
        d.get_month() + 1,
        d.get_date(),
        d.get_hours(),
        d.get_minutes()
    )
}

fn reason_label(reason: &str) -> String {
    match reason {
        "save" => "Before a save",
        "keep-mine" => "Before Keep mine",
        "git-pull" => "Before a git pull",
        "git-discard" => "Before a git discard",
        "links" => "Before a link update",
        "restore" => "Before a restore",
        "recovery" => "Before restoring a draft",
        "replace" => "Before a find and replace",
        "replace-undo" => "Before undoing a find and replace",
        "tag-rename" => "Before a tag was renamed",
        "tag-undo" => "Before undoing a tag rename",
        "export" => "Before an export replaced it",
        "ai" => "Before a change by an AI client",
        other => other,
    }
    .to_string()
}

impl Store {
    pub fn show_versions(self, root: u32, path: String, note: bool) {
        if restoring() {
            return;
        }
        spawn(async move {
            if note {
                self.flush_notes_save().await; // so that the comparison is with what was typed
            }
            if !is_open() {
                OPENER.with(|o| *o.borrow_mut() = focused());
            }
            versions_signal().set(Some(VersionsOf { root, path, note }));
        });
    }

    fn has_unsaved(self, of: &VersionsOf) -> bool {
        !of.note && self.is_current(of.root, &of.path) && self.dirty.get_untracked()
    }

    /// Load the restored content into the open viewer or editor.
    async fn show_restored(self, of: &VersionsOf) {
        if of.note {
            self.sync_notes_drawer().await;
            return;
        }
        let shown = self.is_current(of.root, &of.path) && self.main.with_untracked(|m| matches!(m, MainView::File(_)));
        if !shown {
            return;
        }
        if self.dirty.get_untracked() {
            // The editor keeps its text and builds on the old version: its next save asks.
            toast("Restored on disk. The editor has unsaved text, so it was not reloaded.", "error");
            return;
        }
        // Not `load_theirs`: it clears the unsaved mark, also of a file opened meanwhile. A
        // reload marks its own editor saved.
        let Some(api) = self.viewer.get_value().and_then(|v| v.disk) else {
            self.rerender_view();
            return;
        };
        let Some(reload) = &api.reload else {
            self.rerender_view();
            return;
        };
        match reload().await {
            // A co-editing partner's next save must not take this for an outside change.
            Ok(()) => api.disk.announce_saved(&of.path),
            Err(e) => toast(format!("Restored, but the editor could not load it: {e}"), "error"),
        }
    }

    /// Put `version` back. `compared` is the version of what the dialog compared it with.
    /// `Ok(false)`: the user chose not to. A `CONFLICT_PREFIX` error: it changed meanwhile.
    async fn restore_version(self, of: &VersionsOf, version: i64, compared: String) -> Result<bool, String> {
        let name = base_name(&of.path).to_string();
        let mut expected = compared;
        // Saving first changes the file, so the comparison has to be made again.
        let mut saved_first = false; // of a note
        if of.note {
            if self.notes_dirty.get_value() {
                self.flush_notes_save().await;
                if self.notes_dirty.get_value() {
                    return Err("The note has unsaved text that could not be saved. Nothing was restored.".into());
                }
                saved_first = true;
            }
        } else if self.has_unsaved(of) {
            let ask = format!(
                "\u{201c}{name}\u{201d} has unsaved changes. Save them first, then restore? What is saved is kept in the version history."
            );
            if !confirm_box("Save before restoring?", &ask, "Save and restore", false).await {
                return Ok(false);
            }
            if !self.save(false).await || self.dirty.get_untracked() {
                return Ok(false);
            }
            // What the editor saved, not what is there now: a change since then is reported.
            let api = self.viewer.get_value().and_then(|v| v.disk).filter(|_| self.is_current(of.root, &of.path));
            let Some(api) = api else { return Err("The file is no longer open. Nothing was restored.".into()) };
            expected = api.disk.version();
        }
        if !of.note && self.is_current(of.root, &of.path) {
            let busy = self.viewer.get_value().and_then(|v| v.disk).is_some_and(|d| d.reload.is_none() && !(d.can_remount)());
            let ask = "Restoring opens the notebook again, which stops its running kernel.";
            if busy && !confirm_box("Stop the kernel?", ask, "Restore", true).await {
                return Ok(false);
            }
        }
        if !of.note && crate::presence::others_have_open(of.root, &of.path) {
            let ask = format!(
                "Other people have \u{201c}{name}\u{201d} open. Restoring replaces everybody\u{2019}s unsaved text in this file."
            );
            if !confirm_box("Restore for everybody?", &ask, "Restore", true).await {
                return Ok(false);
            }
        }
        if saved_first {
            let args = json!({ "root": of.root, "path": of.path, "version": version, "part": of.part() });
            expected = invoke::<_, HistoryPreview>("history_preview", &args).await?.current;
        }
        // No save of the open editor may run while the file is replaced and loaded again: it
        // still holds the old text.
        while self.saving_now.get_value() {
            crate::util::sleep(30).await;
        }
        if self.has_unsaved(of) {
            return Err("The file was edited meanwhile. Nothing was restored.".into());
        }
        self.autosave_timer.with_value(|t| t.clear());
        self.saving_now.set_value(true);
        let args = json!({ "root": of.root, "path": of.path, "version": version, "expected": expected, "part": of.part() });
        let restored = invoke_unit("history_restore", &args).await;
        if restored.is_ok() {
            // A note's before the drawer reloads, which would set them aside.
            if of.note {
                self.draft_restored(of.root, &of.path, true).await;
            }
            self.show_restored(of).await;
            // Unless the editor kept its unsaved text.
            if !of.note && !self.has_unsaved(of) {
                self.draft_restored(of.root, &of.path, false).await;
            }
        }
        self.saving_now.set_value(false);
        if restored.is_ok() && !of.note {
            self.load_tree(of.root).await; // a file that was gone shows again, also over SSH
        }
        restored.map(|()| true)
    }

    async fn save_version_copy(self, of: &VersionsOf, version: &HistoryVersion) -> Result<(), String> {
        let args = json!({ "root": of.root, "path": of.path, "version": version.id, "stamp": date_time(version.time, '.') });
        let to: String = invoke("history_save_copy", &args).await?;
        let root = of.root;
        close();
        self.load_tree(root).await;
        self.reveal_in_tree(root, &to);
        let message = format!("Saved as {}", base_name(&to));
        toast_action(message, "Open", move || {
            let to = to.clone();
            spawn(async move { self.open_entry(root, &to, None).await });
        });
        Ok(())
    }
}

#[component]
pub fn VersionsPanel() -> impl IntoView {
    let of = versions_signal();
    move || of.get().map(|of| view! { <Panel of=of/> })
}

fn focus(selector: String) {
    timeout(0, move || {
        if let Some(e) = query(&selector).and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = e.focus();
        }
    });
}

#[component]
fn Panel(of: VersionsOf) -> impl IntoView {
    let store = use_store();
    let of = StoredValue::new(of);
    let list = RwSignal::new(None::<Result<Vec<HistoryVersion>, String>>);
    let selected = RwSignal::new(None::<i64>);
    let preview = RwSignal::new(None::<Result<HistoryPreview, String>>);
    let full = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let working = RwSignal::new(false);
    // Why the last Restore or copy did not happen.
    let refused = RwSignal::new(None::<String>);

    // The dialog may be closed while a call is under way: then there is nothing left to set.
    let load_preview = move |id: i64| {
        let Some(of) = of.try_get_value() else { return };
        preview.set(None);
        spawn(async move {
            let args = json!({ "root": of.root, "path": of.path, "version": id, "part": of.part() });
            let got = invoke::<_, HistoryPreview>("history_preview", &args).await;
            if selected.try_get_untracked() == Some(Some(id)) {
                preview.set(Some(got));
            }
        });
    };
    let select = move |id: i64| {
        if selected.get_untracked() != Some(id) {
            selected.set(Some(id));
            refused.set(None);
            load_preview(id);
        }
    };
    spawn(async move {
        let Some(of) = of.try_get_value() else { return };
        let args = json!({ "root": of.root, "path": of.path, "part": of.part() });
        let got = invoke::<_, Vec<HistoryVersion>>("history_list", &args).await;
        if list.try_get_untracked().is_none() {
            return;
        }
        let first = got.as_ref().ok().and_then(|l| l.first().map(|v| v.id));
        list.set(Some(got));
        match first {
            Some(id) => {
                select(id);
                focus(format!("#version-{id}"));
            }
            None => focus("#versions-close".into()),
        }
    });

    let chosen = move || {
        let id = selected.get()?;
        list.with(|l| l.as_ref()?.as_ref().ok()?.iter().find(|v| v.id == id).cloned())
    };
    let on_list_key = move |ev: web_sys::KeyboardEvent| {
        let ids: Vec<i64> = list.with_untracked(|l| l.as_ref().and_then(|l| l.as_ref().ok()).map_or(Vec::new(), |l| l.iter().map(|v| v.id).collect()));
        let Some(last) = ids.len().checked_sub(1) else { return };
        let at = ids.iter().position(|id| Some(*id) == selected.get_untracked()).unwrap_or(0);
        let to = match ev.key().as_str() {
            "ArrowDown" => (at + 1).min(last),
            "ArrowUp" => at.saturating_sub(1),
            "Home" => 0,
            "End" => last,
            _ => return,
        };
        ev.prevent_default();
        select(ids[to]);
        focus(format!("#version-{}", ids[to]));
    };

    let restore = move |_| {
        let (Some(of), Some(id)) = (of.try_get_value(), selected.get_untracked()) else { return };
        let Some(Ok(p)) = preview.get_untracked() else { return };
        busy.set(true);
        working.set(true);
        refused.set(None);
        RESTORING.set(true);
        spawn(async move {
            // Every call in it ends by itself: SSH requests time out (`sftp.rs`).
            let done = store.restore_version(&of, id, p.current).await;
            RESTORING.set(false);
            busy.set(false);
            working.set(false);
            match done {
                Ok(true) => {
                    close();
                    toast(if of.note { "Note restored" } else { "Version restored" }, "info");
                }
                Ok(false) => {}
                Err(e) => {
                    refused.set(Some(if e.starts_with(CONFLICT_PREFIX) {
                        "It changed since you compared it, so nothing was restored. The comparison is new now.".into()
                    } else {
                        e
                    }));
                    load_preview(id);
                }
            }
        });
    };
    let save_copy = move |_| {
        let (Some(of), Some(version)) = (of.try_get_value(), chosen()) else { return };
        busy.set(true);
        spawn(async move {
            if let Err(e) = store.save_version_copy(&of, &version).await {
                toast_err(e);
            }
            if busy.try_get_untracked().is_some() {
                busy.set(false);
            }
        });
    };

    let (note, path) = of.with_value(|o| (o.note, o.path.clone()));
    // A single file has no folder open to put a copy in.
    let loose = of.with_value(|o| o.root >= notedeck_types::LOOSE_ROOT);
    let title = if note { "Version history of the companion note" } else { "Version history" };
    let empty = move || {
        let days = store.config.with(|c| c.history_days);
        let kept = if days == 0 { "Versions are kept until the history reaches its size limit.".to_string() } else { format!("Versions are kept for {days} days, within the size limit.") };
        let when = if note {
            "NoteDeck keeps the earlier text of a note when it is saved, at most once every 5 minutes, and before a restore."
        } else {
            "NoteDeck keeps a version before the first save of a session, then at most one every 5 minutes, and always before a restore, Keep mine, a git pull or discard, and a link update."
        };
        view! { <div class="versions-empty" id="versions-empty"><p>"No earlier versions yet."</p><p>{when}" "{kept}" Settings has the limits."</p></div> }
    };
    let items = move || match list.get() {
        None => view! { <p class="versions-empty">"Loading\u{2026}"</p> }.into_any(),
        Some(Err(e)) => view! { <p class="modal-error" id="versions-error">{e}</p> }.into_any(),
        Some(Ok(l)) if l.is_empty() => empty().into_any(),
        Some(Ok(l)) => view! {
            <div id="versions-list" class="versions-list" role="listbox" aria-label="Versions, newest first" on:keydown=on_list_key>
                {l.into_iter().map(|v| {
                    let id = v.id;
                    let is = move || selected.get() == Some(id);
                    view! {
                        <button class="version-item" id=format!("version-{id}") role="option" data-reason=v.reason.clone()
                            aria-selected=move || is().to_string() tabindex=move || if is() { "0" } else { "-1" }
                            class:active=is on:click=move |_| select(id)>
                            <span>{date_time(v.time, ':')}</span>
                            <small>{reason_label(&v.reason)}" \u{b7} "{if v.size == 0 { "Empty".into() } else { fmt_size(v.size) }}</small>
                        </button>
                    }
                }).collect_view()}
            </div>
        }
        .into_any(),
    };

    let view_pane = move || {
        let Some(version) = chosen() else { return ().into_any() };
        let p = match preview.get() {
            None => return view! { <p class="versions-note">"Loading\u{2026}"</p> }.into_any(),
            Some(Err(e)) => return view! { <p class="modal-error" id="versions-error">{e}</p> }.into_any(),
            Some(Ok(p)) => p,
        };
        let state = if p.current.is_empty() {
            Some(if note { "The note is empty now." } else { "The file is no longer there. Restore creates it again." })
        } else if p.same {
            Some("This version is the same as what is there now.")
        } else {
            None
        };
        let unsaved = of.with_value(|o| store.has_unsaved(o)).then_some("Unsaved changes in the editor are not part of this comparison.");
        let notes = view! {
            {state.map(|s| view! { <p class="versions-note" id="versions-state">{s}</p> })}
            {unsaved.map(|s| view! { <p class="versions-note">{s}</p> })}
        };
        let Some(text) = p.text else {
            let what = format!(
                "No preview for this kind of file. Version of {}, {}. Restore and Save as a copy still work.",
                date_time(version.time, ':'),
                fmt_size(version.size)
            );
            return view! { {notes}<p class="versions-note" id="versions-no-preview">{what}</p> }.into_any();
        };
        let diff = if p.diff.is_empty() {
            let why = if p.same { "No differences." } else { "The text is the same; only line endings or other data differ." };
            esc(why)
        } else {
            diff_html(&p.diff, "Red lines are only in this version, green lines only in what is there now.")
        };
        let cut = p.cut.then(|| view! { <p class="versions-note">"\u{22ef} more text follows"</p> });
        view! {
            {notes}
            <div class="seg versions-switch" role="radiogroup" aria-label="Show">
                <button class="seg-btn" id="versions-show-diff" role="radio" aria-checked=move || (!full.get()).to_string()
                    class:active=move || !full.get() on:click=move |_| full.set(false)>"Changes"</button>
                <button class="seg-btn" id="versions-show-text" role="radio" aria-checked=move || full.get().to_string()
                    class:active=move || full.get() on:click=move |_| full.set(true)>"Full text"</button>
            </div>
            <div id="versions-diff" class="versions-diff" tabindex="0" hidden=move || full.get() inner_html=diff></div>
            <div hidden=move || !full.get()>
                <pre id="versions-text" class="versions-text" tabindex="0">{text}</pre>
                {cut}
            </div>
        }
        .into_any()
    };

    let ready = move || !busy.get() && matches!(preview.get(), Some(Ok(_)));
    view! {
        <div class="settings-backdrop" on:mousedown=move |ev| if ev.target() == ev.current_target() { close() }>
            <div class="versions" id="versions" role="dialog" aria-modal="true" aria-label=title on:keydown=move |ev| trap_tab(&ev, ".versions")>
                <header>
                    <div>
                        <h2>{title}</h2>
                        <small title=path.clone()>{base_name(&path).to_string()}</small>
                    </div>
                    <button class="icon-btn" title="Close (Esc)" aria-label="Close" disabled=move || working.get() on:click=move |_| close()>{icon_view("x", "")}</button>
                </header>
                <div class="versions-body">
                    {items}
                    <div class="versions-view">{view_pane}</div>
                </div>
                {move || refused.get().map(|e| view! { <p class="modal-error" id="versions-refused">{e}</p> })}
                <footer>
                    {move || working.get().then(|| view! { <span class="versions-working" id="versions-working" role="status">"Restoring\u{2026}"</span> })}
                    <button class="btn" id="versions-close" disabled=move || working.get() on:click=move |_| close()>"Close"</button>
                    {(!note && !loose).then(|| view! {
                        <button class="btn" id="versions-copy" disabled=move || !ready() on:click=save_copy>"Save as a copy"</button>
                    })}
                    <button class="btn primary" id="versions-restore"
                        disabled=move || !ready() || matches!(preview.get(), Some(Ok(p)) if p.same)
                        on:click=restore>"Restore"</button>
                </footer>
            </div>
        </div>
    }
}

/// The file that is open, for the command in the search palette.
pub fn show_for_open_file(store: Store) {
    match store.current.get_untracked() {
        Some(Current::Entry { root, path, is_dir: false, .. }) => store.show_versions(root, path, false),
        _ => toast("Open a file first", "info"),
    }
}
