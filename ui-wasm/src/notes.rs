//! Companion-notes drawer (port of the notes section of `ui/app.js`).

use std::cell::RefCell;
use std::rc::Rc;

use leptos::prelude::*;
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::state::{use_store, Current, Store};
use crate::tauri::{delete_pdf_annotation, get_backlinks, invoke, list_pdf_annotations, update_pdf_annotation};
use crate::util::{
    add_listener, base_name, body_class, icon_view, query, set_root_var, spawn, storage_set, time_hm, timeout, toast, toast_err,
};
use notedeck_types::{Backlink, PdfAnnotation};

impl Store {
    /// The drawer is shown for an open file while notes are switched on.
    pub fn notes_visible(self) -> bool {
        self.notes_open.get() && self.current.with(|c| matches!(c, Some(Current::Entry { is_dir: false, .. })))
    }

    pub fn toggle_notes(self, force: Option<bool>) {
        let on = force.unwrap_or(!self.notes_open.get_untracked());
        self.notes_open.set(on);
        storage_set("notesOpen", if on { "1" } else { "0" });
        if on {
            spawn(async move { self.sync_notes_drawer().await });
            timeout(0, move || {
                if !self.notes_preview.get_untracked() {
                    if let Some(el) = query("#notes-editor").and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
                        let _ = el.focus();
                    }
                }
            });
        }
    }

    pub async fn render_notes_preview(self) {
        let body = self.notes_body.get_untracked();
        if body.trim().is_empty() {
            self.notes_html.set(r#"<p class="notes-preview-empty">No companion note yet.</p>"#.into());
            return;
        }
        match invoke::<_, String>("render_markdown", &json!({"text": body})).await {
            Ok(h) => self.notes_html.set(h),
            Err(_) => self.notes_html.set(crate::util::esc(&body)),
        }
    }

    pub async fn flush_notes_save(self) {
        if !self.notes_dirty.get_value() {
            return;
        }
        let Some(target) = self.notes_target.get_untracked() else { return };
        self.notes_timer.with_value(|t| t.clear());
        let body = self.notes_body.get_untracked();
        self.save_note_now(target.clone(), body.clone()).await;
        if self.notes_dirty.get_value() {
            self.draft_note_seal(&target, body).await; // the save failed
        }
    }

    pub async fn save_note_now(self, target: (u32, String), body: String) {
        let mark = self.draft_note_mark();
        match invoke::<_, bool>("save_file_note", &json!({"root": target.0, "path": target.1, "body": body})).await {
            Ok(has_note) => {
                self.draft_note_saved(&target, &body, mark).await;
                if self.notes_target.get_untracked().as_ref() == Some(&target) {
                    self.notes_dirty.set_value(false);
                    self.notes_status.set(if has_note { format!("Saved {}", time_hm()) } else { "Empty".into() });
                }
                if self.is_current(target.0, &target.1) {
                    self.meta.update(|m| m.has_note = has_note);
                }
            }
            Err(e) => {
                self.draft_note_failed(&target, body).await;
                self.notes_status.set("Save failed".into());
                toast(format!("Couldn't save companion note: {e}"), "error");
            }
        }
    }

    pub async fn sync_notes_drawer(self) {
        let Some(Current::Entry { root, path, is_dir: false, .. }) = self.current.get_untracked() else {
            self.notes_target.set(None);
            return;
        };
        let target = (root, path);
        self.notes_target.set(Some(target.clone()));
        if !self.notes_open.get_untracked() {
            return;
        }
        // What the drawer had and could not save is not in the loaded text.
        self.draft_detach(target.0, &target.1, Some("note")).await;
        if self.notes_target.get_untracked().as_ref() != Some(&target) {
            return;
        }
        self.notes_dirty.set_value(false);
        self.notes_status.set("Loading\u{2026}".into());
        self.notes_body.set(String::new());
        match invoke::<_, String>("get_file_note", &json!({"root": target.0, "path": target.1})).await {
            Ok(body) => {
                if self.notes_target.get_untracked().as_ref() != Some(&target) {
                    return;
                }
                let has = !body.trim().is_empty();
                self.notes_body.set(body);
                self.meta.update(|m| m.has_note = has);
                self.notes_status.set(if has { "Saved".into() } else { "Empty".into() });
                if self.notes_preview.get_untracked() {
                    self.render_notes_preview().await;
                }
            }
            Err(_) => self.notes_status.set("Unavailable".into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotesTab {
    Note,
    Highlights,
    Backlinks,
}

#[component]
pub fn NotesDrawer() -> impl IntoView {
    let store = use_store();
    let active_tab = RwSignal::new(NotesTab::Note);
    let backlinks: RwSignal<Vec<Backlink>> = RwSignal::new(Vec::new());
    let backlinks_loading: RwSignal<bool> = RwSignal::new(false);
    let pdf_annots: RwSignal<Vec<PdfAnnotation>> = RwSignal::new(Vec::new());

    let is_pdf_target = move || {
        store.notes_target.with(|t| {
            t.as_ref().is_some_and(|(_, p)| p.to_ascii_lowercase().ends_with(".pdf"))
        })
    };

    // Refresh backlinks whenever the open file changes or the drawer is opened.
    Effect::new(move |_| {
        let open = store.notes_open.get();
        let target = store.notes_target.get();
        let _tick = store.annot_rev.get();
        if !open {
            return;
        }
        let Some((root, path)) = target else {
            backlinks.set(Vec::new());
            pdf_annots.set(Vec::new());
            return;
        };
        backlinks_loading.set(true);
        let expected = (root, path.clone());
        let is_pdf = path.to_ascii_lowercase().ends_with(".pdf");
        spawn(async move {
            let res = get_backlinks(root, &path).await.unwrap_or_default();
            if store.notes_target.get_untracked().as_ref() == Some(&expected) {
                backlinks.set(res);
                backlinks_loading.set(false);
            }
            if is_pdf {
                let annots = list_pdf_annotations(root, &path).await.unwrap_or_default();
                if store.notes_target.get_untracked().as_ref() == Some(&expected) {
                    pdf_annots.set(annots);
                }
            } else {
                pdf_annots.set(Vec::new());
                if active_tab.get_untracked() == NotesTab::Highlights {
                    active_tab.set(NotesTab::Note);
                }
            }
        });
    });

    let set_preview = move |on: bool| {
        store.notes_preview.set(on);
        if on {
            spawn(async move { store.render_notes_preview().await });
        }
    };
    let on_input = move |ev: web_sys::Event| {
        let Some(target) = store.notes_target.get_untracked() else { return };
        let v = event_target_value(&ev);
        store.notes_body.set(v.clone());
        store.notes_dirty.set_value(true);
        store.draft_note_changed(target.clone(), v.clone());
        store.notes_status.set("Saving\u{2026}".into());
        store.notes_timer.with_value(|t| {
            t.set(600, move || {
                spawn(async move { store.save_note_now(target, v).await });
            })
        });
    };
    let pointerdown = move |ev: web_sys::PointerEvent| {
        let Some(el) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        let _ = el.set_pointer_capture(ev.pointer_id());
        body_class("resizing-notes", true);
        let et: web_sys::EventTarget = el.into();
        let handles: Rc<RefCell<Vec<crate::util::Listener>>> = Rc::new(RefCell::new(Vec::new()));
        let mv = add_listener(&et, "pointermove", move |e| {
            let Ok(pe) = e.dyn_into::<web_sys::PointerEvent>() else { return };
            let iw = web_sys::window().and_then(|w| w.inner_width().ok()).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let w = ((iw - pe.client_x() as f64) as i64).clamp(280, 480) as u32;
            store.notes_width.set(w);
            set_root_var("--notes-w", &format!("{w}px"));
        });
        handles.borrow_mut().push(mv);
        let h2 = handles.clone();
        let up = add_listener(&et, "pointerup", move |_| {
            for h in h2.borrow_mut().drain(..) {
                h.remove();
            }
            body_class("resizing-notes", false);
            storage_set("notesWidth", &store.notes_width.get_untracked().to_string());
        });
        handles.borrow_mut().push(up);
    };
    view! {
        <div id="notes-resizer" hidden=move || !store.notes_visible() on:pointerdown=pointerdown></div>
        <aside id="notes-drawer" hidden=move || !store.notes_visible()>
            <div class="notes-head">
                <div class="notes-title">
                    <strong>"Companion note"</strong>
                    <span id="notes-file-label">{move || store.notes_target.with(|t| t.as_ref().map(|(_, p)| base_name(p).to_string()).unwrap_or_else(|| "No file selected".into()))}</span>
                </div>
                <div class="seg">
                    <button class="seg-btn" id="notes-mode-edit" title="Edit note" class:active=move || !store.notes_preview.get() on:click=move |_| set_preview(false)>{icon_view("edit", "")}</button>
                    <button class="seg-btn" id="notes-toggle-preview" title="Preview note" class:active=move || store.notes_preview.get() on:click=move |_| set_preview(!store.notes_preview.get_untracked())>{icon_view("eye", "")}</button>
                </div>
                <button class="icon-btn small" id="notes-history" title="Version history of this note" aria-label="Version history of this note" on:click=move |_| {
                    if let Some((root, path)) = store.notes_target.get_untracked() {
                        store.show_versions(root, path, true);
                    }
                }>{icon_view("clock", "")}</button>
                <button class="icon-btn small" id="notes-close" title="Close notes (Alt+N)" on:click=move |_| store.toggle_notes(Some(false))>{icon_view("x", "")}</button>
            </div>
            <div class="notes-tabs" role="tablist" aria-label="Drawer sections">
                <button class="notes-tab" class:active=move || active_tab.get() == NotesTab::Note
                    on:click=move |_| active_tab.set(NotesTab::Note)>"Companion Note"</button>
                {move || is_pdf_target().then(|| view! {
                    <button class="notes-tab" class:active=move || active_tab.get() == NotesTab::Highlights
                        on:click=move |_| active_tab.set(NotesTab::Highlights)>
                        "PDF Highlights"
                        <span class="notes-tab-count">{move || pdf_annots.with(|a| a.len())}</span>
                    </button>
                })}
                <button class="notes-tab" class:active=move || active_tab.get() == NotesTab::Backlinks
                    on:click=move |_| active_tab.set(NotesTab::Backlinks)>
                    "Backlinks"
                    <span class="notes-tab-count">{move || backlinks.with(|b| b.len())}</span>
                </button>
            </div>
            <div class="notes-body" hidden=move || active_tab.get() != NotesTab::Note>
                <textarea id="notes-editor" class="notes-editor" placeholder="Notes on this file, in Markdown" spellcheck="true"
                    hidden=move || store.notes_preview.get()
                    prop:value=move || store.notes_body.get() on:input=on_input></textarea>
                <div id="notes-preview" class="notes-preview" hidden=move || !store.notes_preview.get() inner_html=move || store.notes_html.get()
                    on:click=move |ev| {
                        let scope = query("#notes-preview");
                        crate::viewers::docx::intercept_link(ev, scope, true, Rc::new(|e: String| toast_err(e)));
                    }></div>
            </div>
            {move || (is_pdf_target() && active_tab.get() == NotesTab::Highlights).then(|| view! {
                <div class="notes-annots">
                    <div class="notes-backlinks-head">
                        <strong>"PDF Highlights"</strong>
                        <span class="notes-bl-count">{move || pdf_annots.with(|a| a.len())}</span>
                    </div>
                    <div class="notes-backlinks-list">
                        {move || {
                            let items = pdf_annots.get();
                            if items.is_empty() {
                                return view! { <div class="notes-bl-empty">"No highlights yet."</div> }.into_any();
                            }
                            items.into_iter().map(|a| {
                                let id_del = a.id.clone();
                                let id_upd = a.id.clone();
                                let id_col = a.id.clone();
                                let color = a.color.clone();
                                let color_u = a.color.clone();
                                let color_sel = a.color.clone();
                                let comment_col = a.comment.clone();
                                let orig_c = a.comment.clone();
                                let page_num = a.page.max(1) as u32;
                                let page_lbl = format!("p. {}", a.page);
                                view! {
                                    <div class="notes-annot-item">
                                        <div class="notes-bl-row">
                                            <span class="notes-annot-dot" style=format!("background: {color};")></span>
                                            <button class="notes-annot-jump" title="Jump to page" on:click=move |_| {
                                                if let Some(go) = store.viewer.get_value().and_then(|v| v.goto_line) {
                                                    go(page_num);
                                                }
                                            }>{page_lbl}</button>
                                            <select class="notes-annot-color" aria-label="Highlight color"
                                                prop:value=color_sel
                                                on:change=move |ev| {
                                                    let next_col = event_target_value(&ev);
                                                    let Some((root, _)) = store.notes_target.get_untracked() else { return };
                                                    let id = id_col.clone();
                                                    let cm = comment_col.clone();
                                                    spawn(async move {
                                                        if let Err(e) = update_pdf_annotation(root, &id, &cm, &next_col).await {
                                                            toast_err(e);
                                                        } else {
                                                            store.annot_rev.update(|t| *t += 1);
                                                        }
                                                    });
                                                }>
                                                <option value="yellow">"Yellow"</option>
                                                <option value="green">"Green"</option>
                                                <option value="blue">"Blue"</option>
                                                <option value="pink">"Pink"</option>
                                            </select>
                                            <button class="notes-annot-del" title="Delete highlight" on:click=move |_| {
                                                let Some((root, _)) = store.notes_target.get_untracked() else { return };
                                                let id = id_del.clone();
                                                spawn(async move {
                                                    if let Err(e) = delete_pdf_annotation(root, &id).await {
                                                        toast_err(e);
                                                    } else {
                                                        store.annot_rev.update(|t| *t += 1);
                                                    }
                                                });
                                            }>"\u{00d7}"</button>
                                        </div>
                                        {(!a.quote.is_empty()).then(|| view! { <div class="notes-annot-quote">{a.quote}</div> })}
                                        <input class="fdb-cell-input notes-annot-comment" placeholder="Add comment\u{2026}"
                                            value=a.comment
                                            on:blur=move |ev| {
                                                let next = event_target_value(&ev);
                                                if next == orig_c {
                                                    return;
                                                }
                                                let Some((root, _)) = store.notes_target.get_untracked() else { return };
                                                let id = id_upd.clone();
                                                let c = color_u.clone();
                                                spawn(async move {
                                                    if let Err(e) = update_pdf_annotation(root, &id, &next, &c).await {
                                                        toast_err(e);
                                                    } else {
                                                        store.annot_rev.update(|t| *t += 1);
                                                    }
                                                });
                                            }/>
                                    </div>
                                }
                            }).collect_view().into_any()
                        }}
                    </div>
                </div>
            })}
            <div class="notes-backlinks" hidden=move || active_tab.get() != NotesTab::Backlinks>
                <div class="notes-backlinks-head">
                    <strong>"Backlinks"</strong>
                    <span class="notes-bl-count">{move || backlinks.with(|b| b.len())}</span>
                </div>
                <div class="notes-backlinks-list">
                    {move || {
                        if backlinks_loading.get() {
                            return view! { <div class="notes-bl-empty">"Loading\u{2026}"</div> }.into_any();
                        }
                        let items = backlinks.get();
                        if items.is_empty() {
                            return view! { <div class="notes-bl-empty">"No linked mentions yet."</div> }.into_any();
                        }
                        items.into_iter().map(|b| {
                            let src = b.src_path.clone();
                            let title = if b.title.is_empty() { base_name(&b.src_path).to_string() } else { b.title };
                            let kind = if b.kind.is_empty() { "link".to_string() } else { b.kind };
                            let snippet = b.snippet;
                            let on_click = move |_| {
                                if let Some((root, _)) = store.notes_target.get_untracked() {
                                    let p = src.clone();
                                    spawn(async move { store.open_entry(root, &p, None).await });
                                }
                            };
                            view! {
                                <button class="notes-bl-item" title=b.src_path.clone() on:click=on_click>
                                    <div class="notes-bl-row">
                                        <span class="notes-bl-title">{title}</span>
                                        <span class="notes-bl-badge">{kind}</span>
                                    </div>
                                    {(!snippet.is_empty()).then(|| view! {
                                        <div class="notes-bl-snippet">{snippet}</div>
                                    })}
                                </button>
                            }
                        }).collect_view().into_any()
                    }}
                </div>
            </div>
            <div class="notes-foot"><span id="notes-status">{move || store.notes_status.get()}</span><span>"Markdown"</span></div>
        </aside>
    }
}
