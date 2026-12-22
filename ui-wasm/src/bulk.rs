//! Find and replace in all files, and renaming or merging a tag: preview with a tick box for every file and match, then
//! apply, with one Undo for the whole operation.

use std::collections::HashSet;

use leptos::prelude::*;
use notedeck_types::{BulkFile, BulkOp, BulkPick, BulkPreview, BulkReport, BulkSkip};
use serde_json::json;

use crate::dialogs::{focused, refocus};
use crate::state::{use_store, Current, Store};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{by_id, spawn, timeout, toast_err};

thread_local! {
    static OPENER: std::cell::RefCell<Option<web_sys::HtmlElement>> = const { std::cell::RefCell::new(None) };
}

impl Store {
    pub fn open_bulk(self, tags: bool) {
        self.close_search();
        self.bulk_tags.set(tags);
        OPENER.with(|o| *o.borrow_mut() = focused());
        self.bulk_open.set(true);
        timeout(0, || {
            if let Some(el) = by_id("bulk-first").and_then(|e| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(e).ok()) {
                let _ = el.focus();
            }
        });
    }

    /// Not while files are being written: the report would be lost.
    pub fn close_bulk(self) {
        if self.bulk_open.get_untracked() && !self.bulk_busy.get_untracked() {
            self.bulk_open.set(false);
            refocus(OPENER.with(|o| o.borrow_mut().take()));
        }
    }
}

/// Tell the backend which file of this window has text that isn't on disk: bulk changes leave
/// it alone.
pub async fn report_unsaved(dirty: bool, current: Option<Current>) {
    let file = match current {
        Some(Current::Entry { root, path, is_dir: false, .. }) if dirty => Some((root, path)),
        _ => None,
    };
    let _ = invoke_unit("set_unsaved", &json!({ "file": file })).await;
}

/// Before files are read or written. With autosave the open file is saved; without it, what was
/// typed stays unsaved and the file is left out. Either way the backend knows which it is.
async fn settle(store: Store) {
    if store.dirty.get_untracked() && store.config.with_untracked(|c| c.autosave) {
        store.save(false).await;
    }
    report_unsaved(store.dirty.get_untracked(), store.current.get_untracked()).await;
}

/// What can be unticked: a match or a stored tag of one file.
type Item = (usize, usize);

/// The preview on screen, with the operation it was made for.
#[derive(Clone)]
struct Shown {
    op: BulkOp,
    preview: BulkPreview,
}

/// Stored tags are listed after the matches of their file.
fn items(f: &BulkFile) -> usize {
    f.matches.len() + f.stored.len()
}

fn picks(p: &BulkPreview, off: &HashSet<Item>) -> Vec<BulkPick> {
    p.files
        .iter()
        .enumerate()
        .map(|(n, f)| BulkPick {
            root: f.root,
            path: f.path.clone(),
            version: f.version.clone(),
            ranges: f.matches.iter().enumerate().filter(|(i, _)| !off.contains(&(n, *i))).map(|(_, m)| (m.start, m.end)).collect(),
            stored: f.stored.iter().enumerate().filter(|(i, _)| !off.contains(&(n, f.matches.len() + i))).map(|(_, t)| t.clone()).collect(),
        })
        .filter(|p| !p.ranges.is_empty() || !p.stored.is_empty())
        .collect()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[component]
pub fn BulkPanel() -> impl IntoView {
    let store = use_store();
    let find = RwSignal::new(String::new());
    let with = RwSignal::new(String::new());
    let match_case = RwSignal::new(false);
    let whole_word = RwSignal::new(false);
    let library = RwSignal::new(None::<u32>);
    let old_tag = RwSignal::new(String::new());
    let new_tag = RwSignal::new(String::new());
    let tags = store.bulk_tags;
    let shown = RwSignal::new(None::<Shown>);
    let off = RwSignal::new(HashSet::<Item>::new());
    let report = RwSignal::new(None::<(&'static str, BulkReport)>);
    // What Undo would undo, in words.
    let undoable = RwSignal::new(None::<String>);
    let find_undoable = move || async move {
        if let Ok(label) = invoke::<_, Option<String>>("bulk_undo_label", &json!({})).await {
            undoable.set(label);
        }
    };
    let busy = store.bulk_busy;
    // A preview belongs to what was typed when it was made.
    let stale = move || {
        shown.set(None);
        report.set(None);
    };

    Effect::new(move |_| {
        if !store.bulk_open.get() {
            return;
        }
        spawn(find_undoable());
        // Files may have changed since the panel was last open.
        stale();
    });

    let label = move |root: u32, path: &str| {
        let lib = store.root_name(root);
        if path.is_empty() { lib } else { format!("{lib} / {path}") }
    };

    let preview = move || {
        if busy.get_untracked() {
            return;
        }
        let op = if tags.get_untracked() {
            BulkOp::Tag { old: old_tag.get_untracked(), new: new_tag.get_untracked() }
        } else {
            BulkOp::Replace {
                find: find.get_untracked(),
                with: with.get_untracked(),
                match_case: match_case.get_untracked(),
                whole_word: whole_word.get_untracked(),
            }
        };
        stale();
        busy.set(true);
        spawn(async move {
            // The preview reads the files.
            settle(store).await;
            match invoke::<_, BulkPreview>("bulk_preview", &json!({ "op": op, "root": library.get_untracked() })).await {
                Ok(preview) => {
                    off.set(HashSet::new());
                    shown.set(Some(Shown { op, preview }));
                }
                Err(e) => toast_err(e),
            }
            busy.set(false);
        });
    };

    let finish = move |title: &'static str, result: Result<BulkReport, String>| {
        match result {
            Ok(r) => {
                spawn(find_undoable());
                shown.set(None);
                report.set(Some((title, r)));
                spawn(async move {
                    store.load_outside_change().await;
                    // Stored tags change without any file changing.
                    store.load_overview().await;
                    if let Some(t) = store.current_target().filter(|t| !t.is_dir) {
                        store.load_meta(t.root, &t.path);
                    }
                });
            }
            Err(e) => toast_err(e),
        }
        busy.set(false);
    };
    let apply = move || {
        let Some(s) = shown.get_untracked() else { return };
        let chosen = off.with_untracked(|off| picks(&s.preview, off));
        if chosen.is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn(async move {
            settle(store).await;
            let r = invoke::<_, BulkReport>("bulk_apply", &json!({ "op": s.op, "picks": chosen })).await;
            finish("Changed", r);
        });
    };
    let undo = move || {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn(async move {
            settle(store).await;
            let r = invoke::<_, BulkReport>("bulk_undo", &json!({})).await;
            finish("Undone", r);
        });
    };

    let skipped = move |list: &[BulkSkip], title: &str| {
        (!list.is_empty()).then(|| {
            view! {
                <details class="bulk-skipped" open>
                    <summary>{format!("{title} ({})", list.len())}</summary>
                    <ul>{list.iter().map(|s| view! { <li><b>{label(s.root, &s.path)}</b>": "{s.reason.clone()}</li> }).collect_view()}</ul>
                </details>
            }
        })
    };

    let tick = move |item: Item, checked: bool| {
        off.update(|o| {
            if checked {
                o.remove(&item);
            } else {
                o.insert(item);
            }
        })
    };

    let file_list = move |s: Shown| {
        s.preview
            .files
            .iter()
            .enumerate()
            .map(|(n, f)| {
                let count = items(f);
                let all_on = move || off.with(|o| (0..count).all(|i| !o.contains(&(n, i))));
                let some_on = move || off.with(|o| (0..count).any(|i| !o.contains(&(n, i))));
                let matches = f
                    .matches
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let m = m.clone();
                        let removed = m.result.is_empty() && matches!(s.op, BulkOp::Tag { .. });
                        view! {
                            <label class="bulk-match">
                                <input type="checkbox" prop:checked=move || off.with(|o| !o.contains(&(n, i)))
                                    on:change=move |ev| tick((n, i), event_target_checked(&ev))/>
                                <span class="bulk-line">{m.line}</span>
                                <code>{m.before}<del>{m.text}</del><ins>{m.result}</ins>{m.after}</code>
                                {removed.then(|| view! { <small>"removed: already listed"</small> })}
                            </label>
                        }
                    })
                    .collect_view();
                let new_name = match &s.op {
                    BulkOp::Tag { old, new } => (old.clone(), new.clone()),
                    _ => Default::default(),
                };
                let stored = f
                    .stored
                    .iter()
                    .enumerate()
                    .map(|(j, t)| {
                        let i = f.matches.len() + j;
                        let t = t.clone();
                        // Nested tags keep what follows the renamed part.
                        let old = new_name.0.trim_start_matches('#').to_lowercase();
                        let to = format!("{}{}", new_name.1.trim().trim_start_matches('#').to_lowercase(), t.get(old.len()..).unwrap_or(""));
                        view! {
                            <label class="bulk-match">
                                <input type="checkbox" prop:checked=move || off.with(|o| !o.contains(&(n, i)))
                                    on:change=move |ev| tick((n, i), event_target_checked(&ev))/>
                                <span class="bulk-line">"tag"</span>
                                <code>"Stored tag "<del>{format!("#{t}")}</del><ins>{format!("#{to}")}</ins></code>
                            </label>
                        }
                    })
                    .collect_view();
                let hidden = (f.hidden > 0).then(|| view! { <p class="bulk-hidden">{plural(f.hidden as usize, "more match is", "more matches are")}" not listed and will not be changed."</p> });
                view! {
                    <div class="bulk-file">
                        <label class="bulk-name">
                            <input type="checkbox" prop:checked=all_on prop:indeterminate=move || some_on() && !all_on()
                                on:change=move |ev| {
                                    let on = event_target_checked(&ev);
                                    (0..count).for_each(|i| tick((n, i), on));
                                }/>
                            <span>{label(f.root, &f.path)}</span>
                        </label>
                        {matches}
                        {stored}
                        {hidden}
                    </div>
                }
            })
            .collect_view()
    };

    let body = move || {
        if busy.get() {
            return view! { <p class="bulk-note">"Working\u{2026}"</p> }.into_any();
        }
        if let Some((title, r)) = report.get() {
            let total: u32 = r.changed.iter().map(|c| c.count).sum();
            let done = format!("{title}: {} in {}.", plural(total as usize, "place", "places"), plural(r.changed.len(), "file", "files"));
            return view! {
                <p class="bulk-note"><b>{done}</b></p>
                <ul class="bulk-done">{r.changed.iter().map(|c| view! { <li>{label(c.root, &c.path)}" ("{c.count}")"</li> }).collect_view()}</ul>
                {skipped(&r.skipped, "Left alone")}
                {r.notes.iter().map(|n| view! { <p class="bulk-note">{n.clone()}</p> }).collect_view()}
            }
            .into_any();
        }
        let Some(s) = shown.get() else {
            let about = if tags.get() {
                "Renames the tag in Markdown front matter, in #tags in the text and in tags added in the app. Tags under it (#old/draft) follow. A # in code, links, headings, HTML or math is left alone. Nothing changes until you press the button below. Libraries opened over SSH are not included."
            } else {
                "Plain text is found in Markdown, HTML, LaTeX and text files. Nothing changes until you press Replace. Libraries opened over SSH are not included, nor are companion notes."
            };
            return view! { <p class="bulk-note">{about}</p> }.into_any();
        };
        let empty = s.preview.files.is_empty();
        view! {
            {s.preview.notes.iter().map(|n| view! { <p class="bulk-note warn">{n.clone()}</p> }).collect_view()}
            {skipped(&s.preview.skipped, "Not searched")}
            {empty.then(|| view! { <p class="bulk-note">"Nothing found."</p> })}
            {file_list(s)}
        }
        .into_any()
    };

    let summary = move || {
        shown.with(|s| {
            s.as_ref().map(|s| {
                let chosen = off.with(|o| picks(&s.preview, o));
                let places: usize = chosen.iter().map(|p| p.ranges.len() + p.stored.len()).sum();
                (places, chosen.len())
            })
        })
    };

    view! {
        <Show when=move || store.bulk_open.get()>
            <div class="bulk-overlay" on:mousedown=move |ev: web_sys::MouseEvent| { if ev.target() == ev.current_target() { store.close_bulk(); } }>
                <div class="bulk-panel" role="dialog" aria-modal="true" aria-label="Bulk changes">
                    <h2>{move || if tags.get() { "Rename or merge a tag" } else { "Find and replace in all files" }}</h2>
                    <form on:submit=move |ev: web_sys::SubmitEvent| { ev.prevent_default(); preview(); }>
                        <input id="bulk-first" spellcheck="false" autocomplete="off" disabled=move || busy.get()
                            list=move || if tags.get() { "tag-options" } else { "" }
                            placeholder=move || if tags.get() { "Tag to rename" } else { "Find" }
                            aria-label=move || if tags.get() { "Tag to rename" } else { "Find" }
                            prop:value=move || if tags.get() { old_tag.get() } else { find.get() }
                            on:input=move |ev| {
                                let v = event_target_value(&ev);
                                if tags.get_untracked() { old_tag.set(v) } else { find.set(v) }
                                stale();
                            }/>
                        <input spellcheck="false" autocomplete="off" disabled=move || busy.get()
                            placeholder=move || if tags.get() { "New name (an existing tag merges)" } else { "Replace with" }
                            aria-label=move || if tags.get() { "New tag name" } else { "Replace with" }
                            prop:value=move || if tags.get() { new_tag.get() } else { with.get() }
                            on:input=move |ev| {
                                let v = event_target_value(&ev);
                                if tags.get_untracked() { new_tag.set(v) } else { with.set(v) }
                                stale();
                            }/>
                        <div class="bulk-options">
                            <label hidden=move || tags.get()><input type="checkbox" disabled=move || busy.get() prop:checked=move || match_case.get()
                                on:change=move |ev| { match_case.set(event_target_checked(&ev)); stale(); }/>"Match case"</label>
                            <label hidden=move || tags.get()><input type="checkbox" disabled=move || busy.get() prop:checked=move || whole_word.get()
                                on:change=move |ev| { whole_word.set(event_target_checked(&ev)); stale(); }/>"Whole word"</label>
                            <select aria-label="Library" disabled=move || busy.get() on:change=move |ev| { library.set(event_target_value(&ev).parse().ok()); stale(); }>
                                <option value="">"All libraries"</option>
                                {move || store.config.with(|c| c.roots.clone()).into_iter()
                                    .map(|r| view! { <option value=r.id.to_string() selected=library.get_untracked() == Some(r.id)>{r.name}</option> })
                                    .collect_view()}
                            </select>
                            <button type="submit" class="btn small" disabled=move || {
                                busy.get() || if tags.get() {
                                    old_tag.with(|t| t.trim().is_empty()) || new_tag.with(|t| t.trim().is_empty())
                                } else {
                                    find.with(|f| f.is_empty())
                                }
                            }>"Preview"</button>
                        </div>
                    </form>
                    <div class="bulk-body">{body}</div>
                    <p class="bulk-note" hidden=move || undoable.with(Option::is_none)>
                        "Undo puts the last bulk change back. It is available until the next bulk change or until NoteDeck is closed."
                    </p>
                    <div class="bulk-actions">
                        <button class="btn" hidden=move || undoable.with(Option::is_none) disabled=move || busy.get() on:click=move |_| undo()>
                            {move || undoable.get().map(|what| format!("Undo: {what}"))}
                        </button>
                        <span class="bulk-spacer"></span>
                        <button class="btn" disabled=move || busy.get() on:click=move |_| store.close_bulk()>"Close"</button>
                        <button class="btn primary" hidden=move || summary().is_none()
                            disabled=move || busy.get() || summary().is_none_or(|s| s.0 == 0)
                            on:click=move |_| apply()>
                            {move || summary().map(|(places, files)| {
                                let verb = if tags.get() { "Change" } else { "Replace" };
                                format!("{verb} {} in {}", plural(places, "place", "places"), plural(files, "file", "files"))
                            })}
                        </button>
                    </div>
                </div>
            </div>
        </Show>
    }
}
