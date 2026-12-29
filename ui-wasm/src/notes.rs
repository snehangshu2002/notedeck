//! Companion-notes drawer (port of the notes section of `ui/app.js`).

use std::cell::RefCell;
use std::rc::Rc;

use leptos::prelude::*;
use serde_json::json;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::image_drop;
use crate::state::{use_store, Current, Store};
use crate::tauri::{delete_pdf_annotation, get_backlinks, invoke, list_pdf_annotations, update_pdf_annotation};
use crate::util::{
    add_listener, base_name, body_class, esc, icon_view, query, set_root_var, spawn, storage_set, time_hm, timeout, toast, toast_err,
};
use crate::viewers::common::dir_url;
use crate::viewers::note_links::{add_dropped_images, save_pasted_image};
use notedeck_types::{Backlink, PdfAnnotation};

impl Store {
    /// The drawer is shown for an open file while notes are switched on.
    pub fn notes_visible(self) -> bool {
        self.notes_open.get() && self.current.with(|c| matches!(c, Some(Current::Entry { is_dir: false, .. })))
    }

    pub fn toggle_notes(self, force: Option<bool>) {
        let on = force.unwrap_or(!self.notes_open.get_untracked());
        if on {
            // One panel on the right at a time.
            self.comments.open.set(false);
        }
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
            Ok(h) => self.notes_html.set(match self.notes_target.get_untracked() {
                Some((root, path)) => local_images(&h, &dir_url(root, &path)),
                None => h,
            }),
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

    /// Before a rename or move, which may rewrite links in the companion note: save what was
    /// typed and take no more until `release_note`, so that no save is left that would go to the
    /// old path or bring the old links back. False when saving failed; the text stays and the
    /// rename must not happen.
    pub async fn hold_note(self) -> bool {
        set_note_locked(true);
        self.flush_notes_save().await;
        self.notes_timer.with_value(|t| t.clear());
        if !self.notes_dirty.get_value() {
            return true;
        }
        set_note_locked(false);
        if let Some(target) = self.notes_target.get_untracked() {
            self.edit_note(target, self.notes_body.get_untracked()); // try again later
        }
        false
    }

    /// After the rename or move: show what is stored now and take typing again.
    pub async fn release_note(self) {
        if !self.notes_dirty.get_value() {
            self.sync_notes_drawer().await;
        }
        set_note_locked(false);
    }

    pub async fn save_note_now(self, target: (u32, String), body: String) {
        let mark = self.draft_note_mark();
        match invoke::<_, bool>("save_file_note", &json!({"root": target.0, "path": target.1, "body": body})).await {
            Ok(has_note) => {
                self.draft_note_saved(&target, &body, mark).await;
                if self.notes_target.get_untracked().as_ref() == Some(&target) {
                    // Text typed while this was being saved is not saved yet.
                    if self.notes_body.with_untracked(|now| *now == body) {
                        self.notes_dirty.set_value(false);
                    }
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

    /// The library changed: show a companion note that something else changed (an AI client,
    /// another window), or the next key typed here would bring the old text back.
    pub async fn reload_note(self, root: u32) {
        let Some(target) = self.notes_target.get_untracked().filter(|t| t.0 == root && self.note_ready(t)) else { return };
        if self.notes_dirty.get_value() {
            return;
        }
        let shown = self.notes_body.get_untracked();
        let Ok(body) = invoke::<_, String>("get_file_note", &json!({"root": target.0, "path": target.1})).await else { return };
        // Nothing may have been typed, saved or opened meanwhile.
        if body == shown || self.notes_dirty.get_value() || !self.note_ready(&target) || self.notes_body.with_untracked(|now| *now != shown) {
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

/// Companion notes are shown in the app's own page, so their pictures need full addresses:
/// relative ones are looked up in the folder of the file the note belongs to.
fn local_images(html: &str, base: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(tag) = rest.find("<img ") {
        let end = rest[tag..].find('>').map_or(rest.len(), |e| tag + e);
        let Some(src) = rest[tag..end].find(" src=\"").map(|s| tag + s + 6) else {
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        };
        let len = rest[src..].find('"').unwrap_or(0);
        let value = rest[src..src + len].replace("&amp;", "&");
        let relative = !value.starts_with(['/', '#']) && !value.split(['/', '?', '#']).next().unwrap_or("").contains(':');
        out.push_str(&rest[..src]);
        match web_sys::Url::new_with_base(&value, base) {
            Ok(url) if relative && !value.is_empty() => out.push_str(&esc(&url.href())),
            _ => out.push_str(&rest[src..src + len]),
        }
        rest = &rest[src + len..];
    }
    out.push_str(rest);
    out
}

impl Store {
    /// The companion note of `target` is loaded in the drawer, so it can be added to. While it
    /// loads (or when that failed) the text is empty, and saving would erase the note.
    fn note_ready(self, target: &(u32, String)) -> bool {
        self.notes_open.get_untracked()
            && self.notes_target.get_untracked().as_ref() == Some(target)
            && !note_area().is_some_and(|a| a.read_only())
            && !self.notes_status.with_untracked(|s| s.starts_with("Loading") || s == "Unavailable")
    }

    fn edit_note(self, target: (u32, String), body: String) {
        self.notes_body.set(body.clone());
        self.notes_dirty.set_value(true);
        self.draft_note_changed(target.clone(), body.clone());
        self.notes_status.set("Saving\u{2026}".into());
        self.notes_timer.with_value(|t| {
            t.set(600, move || {
                spawn(async move { self.save_note_now(target, body).await });
            })
        });
    }

    /// Put picture links into the companion note: after `before`, the text that was left of the
    /// caret when the pictures were given, or at the caret if that text was changed since.
    fn insert_into_note(self, target: (u32, String), links: Vec<String>, before: String) {
        if links.is_empty() {
            return;
        }
        let area = note_area();
        let Some(area) = area.filter(|_| self.note_ready(&target)) else {
            toast_err("The companion note was closed or switched, so the saved picture was not linked in it");
            return;
        };
        let text = links.iter().map(|l| format!("![]({l})")).collect::<Vec<_>>().join("\n\n");
        let value = js_sys::JsString::from(area.value());
        let caret = caret_of(&area);
        let kept = js_sys::JsString::from(before.as_str()).length();
        let at = if area.value().starts_with(&before) { kept } else { caret };
        let _ = area.set_selection_range(at, at);
        // Typing it keeps Ctrl+Z working and reports the change itself (`on_input`).
        if !typed(&area, &text) {
            let new = format!("{}{text}{}", String::from(value.slice(0, at)), String::from(value.slice(at, value.length())));
            area.set_value(&new);
            self.edit_note(target, new);
            if self.notes_preview.get_untracked() {
                spawn(async move { self.render_notes_preview().await });
            }
        }
        // Back to where the user went on typing.
        let added = js_sys::JsString::from(text.as_str()).length();
        let back = if caret >= at { caret + added } else { caret };
        let _ = area.set_selection_range(back, back);
    }

    fn paste_into_note(self, ev: web_sys::ClipboardEvent) {
        let Some(data) = ev.clipboard_data() else { return };
        // Text wins, as in the note editor.
        if data.get_data("text/plain").is_ok_and(|t| !t.is_empty()) {
            return;
        }
        let Some(list) = data.files() else { return };
        let files: Vec<(web_sys::File, &str)> = (0..list.length())
            .filter_map(|i| list.get(i))
            .filter_map(|f| {
                let ext = match f.type_().as_str() {
                    "image/png" => "png",
                    "image/jpeg" => "jpg",
                    "image/gif" => "gif",
                    "image/webp" => "webp",
                    "image/bmp" => "bmp",
                    "image/svg+xml" => "svg",
                    _ => return None,
                };
                Some((f, ext))
            })
            .collect();
        if files.is_empty() {
            return;
        }
        ev.prevent_default();
        let Some(target) = self.notes_target.get_untracked().filter(|t| self.note_ready(t)) else { return };
        let before = note_area().map(|a| before_caret(&a)).unwrap_or_default();
        spawn(async move {
            let mut links = Vec::new();
            for (file, ext) in files {
                match JsFuture::from(file.array_buffer()).await {
                    Ok(buf) => {
                        let link = save_pasted_image(target.0, &target.1, ext, &js_sys::Uint8Array::new(&buf)).await;
                        links.extend((!link.is_empty()).then_some(link));
                    }
                    Err(_) => toast_err("Cannot read the pasted picture"),
                }
            }
            self.insert_into_note(target, links, before);
        });
    }

    fn drop_on_note(self, paths: Vec<String>) {
        let Some(target) = self.notes_target.get_untracked().filter(|t| self.note_ready(t)) else {
            toast_err("The companion note isn't ready, so no picture was added");
            return;
        };
        let before = note_area()
            .map(|a| {
                let _ = a.focus();
                before_caret(&a)
            })
            .unwrap_or_default();
        spawn(async move {
            let links = add_dropped_images(target.0, &target.1, paths).await;
            self.insert_into_note(target, links, before);
        });
    }
}

/// Stop or allow typing in the companion note.
pub fn set_note_locked(on: bool) {
    if let Some(area) = note_area() {
        area.set_read_only(on);
    }
}

fn note_area() -> Option<web_sys::HtmlTextAreaElement> {
    query("#notes-editor").and_then(|e| e.dyn_into().ok())
}

/// The end of the selection, in UTF-16 units.
fn caret_of(area: &web_sys::HtmlTextAreaElement) -> u32 {
    let length = js_sys::JsString::from(area.value()).length();
    area.selection_end().ok().flatten().unwrap_or(length).min(length)
}

fn before_caret(area: &web_sys::HtmlTextAreaElement) -> String {
    js_sys::JsString::from(area.value()).slice(0, caret_of(area)).into()
}

/// WebKitGTK has no undo keys of its own in text fields.
fn undo_key(ev: web_sys::KeyboardEvent) {
    if !(ev.ctrl_key() || ev.meta_key()) || ev.alt_key() {
        return;
    }
    let command = match (ev.key().to_ascii_lowercase().as_str(), ev.shift_key()) {
        ("z", false) => "undo",
        ("z", true) | ("y", false) => "redo",
        _ => return,
    };
    ev.prevent_default();
    let doc = crate::util::document();
    if let Ok(run) = js_sys::Reflect::get(&doc, &"execCommand".into()).and_then(|f| f.dyn_into::<js_sys::Function>()) {
        let _ = run.call1(&doc, &command.into());
    }
}

/// `document.execCommand("insertText")`: false when the field did not take it.
fn typed(area: &web_sys::HtmlTextAreaElement, text: &str) -> bool {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return false };
    if doc.active_element().as_ref() != Some(area.as_ref()) {
        return false;
    }
    let Ok(run) = js_sys::Reflect::get(&doc, &"execCommand".into()).and_then(|f| f.dyn_into::<js_sys::Function>()) else {
        return false;
    };
    run.call3(&doc, &"insertText".into(), &false.into(), &text.into()).is_ok_and(|r| r.is_truthy())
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
        store.edit_note(target, event_target_value(&ev));
    };
    let note_area = NodeRef::<leptos::html::Textarea>::new();
    let drop_target = StoredValue::new(None);
    note_area.on_load(move |el| {
        let take: image_drop::Take = Rc::new(move |paths, _, _| store.drop_on_note(paths));
        drop_target.set_value(Some(image_drop::register(el.into(), take)));
    });
    on_cleanup(move || {
        if let Some(id) = drop_target.get_value() {
            image_drop::unregister(id);
        }
    });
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
        <div id="notes-resizer" hidden=move || !store.notes_visible() && !store.comments_visible() on:pointerdown=pointerdown></div>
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
                <button class="icon-btn small" id="notes-close" title=move || store.tip("Close notes", "companion-note") on:click=move |_| store.toggle_notes(Some(false))>{icon_view("x", "")}</button>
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
                <textarea node_ref=note_area on:paste=move |ev| store.paste_into_note(ev.unchecked_into())
                    on:keydown=undo_key
                    id="notes-editor" class="notes-editor" placeholder="Notes on this file, in Markdown" spellcheck="true"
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
                                            // Leaving the field saves it.
                                            on:keydown=move |ev: web_sys::KeyboardEvent| {
                                                if ev.key() == "Enter" && !ev.is_composing() {
                                                    ev.prevent_default();
                                                    if let Some(i) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok()) {
                                                        let _ = i.blur();
                                                    }
                                                }
                                            }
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
