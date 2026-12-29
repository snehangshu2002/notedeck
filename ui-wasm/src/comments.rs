//! Comments on Markdown notes: the panel on the right, and what keeps it and the viewer of the
//! note in step. The comments are the backend's (`comments.rs` there); the note is never changed.

use std::collections::HashMap;
use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::comments::{CommentAnchor, CommentMove, NoteComment};
use serde_json::{json, Value};
use wasm_bindgen::JsCast;

use crate::dialogs::confirm_box;
use crate::state::{use_store, Current, MainView, Store};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{base_name, icon_view, query, spawn, timeout, toast_err};

/// What the viewer of the note can do for the comments.
#[derive(Clone)]
pub struct Surface {
    /// Mark these threads (`set`).
    pub set: Rc<dyn Fn(Value)>,
    /// Make a thread the active one; with `true` also bring its place on screen.
    pub show: Rc<dyn Fn(Option<String>, bool)>,
    /// Editors only: the draft's anchor as the text is now, and forget the draft.
    pub draft_anchor: Option<Rc<dyn Fn() -> Option<CommentAnchor>>>,
    pub end_draft: Option<Rc<dyn Fn()>>,
    /// Editors only: comment on the selected text or block.
    pub comment_selection: Option<Rc<dyn Fn()>>,
}

#[derive(Clone, Copy)]
pub struct Comments {
    pub open: RwSignal<bool>,
    /// The note whose comments `list` holds.
    pub target: RwSignal<Option<(u32, String)>>,
    pub list: RwSignal<Vec<NoteComment>>,
    /// Where each thread is, in the order of the text; -1: its text is gone.
    pub places: RwSignal<HashMap<String, i64>>,
    pub active: RwSignal<Option<String>>,
    /// The comment being written, and its text.
    pub draft: RwSignal<Option<CommentAnchor>>,
    pub draft_text: RwSignal<String>,
    /// Replies being written, by thread: the list may be drawn again meanwhile.
    replies: RwSignal<HashMap<String, String>>,
    pub resolved: RwSignal<bool>,
    surface: StoredValue<Option<(u64, Surface)>, LocalStorage>,
    /// Bumped when a surface comes or goes.
    pub surfaces: RwSignal<u64>,
    turn: StoredValue<u64>,
}

impl Comments {
    pub fn new() -> Self {
        Comments {
            open: RwSignal::new(false),
            target: RwSignal::new(None),
            list: RwSignal::new(Vec::new()),
            places: RwSignal::new(HashMap::new()),
            active: RwSignal::new(None),
            draft: RwSignal::new(None),
            draft_text: RwSignal::new(String::new()),
            replies: RwSignal::new(HashMap::new()),
            resolved: RwSignal::new(false),
            surface: StoredValue::new_local(None),
            surfaces: RwSignal::new(0),
            turn: StoredValue::new(0),
        }
    }

    /// A viewer of the note is there; the number is for `remove_surface`.
    pub fn set_surface(self, surface: Surface) -> u64 {
        let id = self.turn.get_value() + 1;
        self.turn.set_value(id);
        self.surface.set_value(Some((id, surface)));
        self.surfaces.update(|n| *n += 1);
        id
    }

    pub fn remove_surface(self, id: u64) {
        if self.surface.with_value(|s| s.as_ref().is_some_and(|(now, _)| *now == id)) {
            self.surface.set_value(None);
            self.surfaces.update(|n| *n += 1);
        }
    }

    fn surface(self) -> Option<Surface> {
        self.surface.with_value(|s| s.as_ref().map(|(_, s)| s.clone()))
    }

    pub fn open_count(self) -> usize {
        self.list.with(|l| l.iter().filter(|c| c.id == c.thread && c.resolved == 0).count())
    }
}

/// The threads for a viewer to mark.
fn marks(list: &[NoteComment]) -> Value {
    list.iter()
        .filter(|c| c.id == c.thread)
        .filter_map(|c| Some(json!({ "id": c.id, "anchor": c.anchor.as_ref()?, "resolved": c.resolved > 0 })))
        .collect()
}

fn is_note(current: &Option<Current>) -> Option<(u32, String)> {
    match current {
        Some(Current::Entry { root, path, kind, is_dir: false, .. }) if kind == "markdown" => Some((*root, path.clone())),
        _ => None,
    }
}

impl Store {
    /// The open file is one that can have comments.
    pub fn can_comment(self) -> bool {
        matches!(self.main.get(), MainView::File(_)) && self.current.with(|c| is_note(c).is_some())
    }

    pub fn comments_visible(self) -> bool {
        self.comments.open.get() && self.can_comment()
    }

    /// The panel takes the place of the companion-note drawer.
    pub fn show_comments(self, on: bool) {
        if on && self.notes_open.get_untracked() {
            self.toggle_notes(Some(false));
        }
        self.comments.open.set(on);
    }

    pub async fn load_comments(self) {
        let c = self.comments;
        let Some((root, path)) = c.target.get_untracked() else { return };
        let list = invoke::<_, Vec<NoteComment>>("comment_list", &json!({ "root": root, "path": path })).await;
        if c.target.get_untracked() != Some((root, path)) {
            return;
        }
        match list {
            Ok(list) => {
                if c.list.with_untracked(|old| *old != list) {
                    c.list.set(list);
                }
            }
            // A file outside the folder's own, say: it simply has none.
            Err(e) => {
                c.list.set(Vec::new());
                web_sys::console::warn_1(&e.into());
            }
        }
    }

    /// From the editor: a comment is being written for this place.
    pub fn draft_comment(self, anchor: CommentAnchor) {
        self.show_comments(true);
        self.comments.resolved.set(false);
        self.comments.draft_text.set(String::new());
        self.comments.draft.set(Some(anchor));
        timeout(0, || focus("#comment-draft"));
    }

    /// A marked place was clicked.
    pub fn open_comment(self, id: String) {
        let c = self.comments;
        self.show_comments(true);
        c.resolved.set(c.list.with_untracked(|l| l.iter().any(|x| x.id == id && x.resolved > 0)));
        c.active.set(Some(id.clone()));
        if let Some(s) = c.surface() {
            (s.show)(Some(id.clone()), false);
        }
        timeout(0, move || {
            if let Some(el) = query(&format!("#thread-{id}")) {
                let opts = web_sys::ScrollIntoViewOptions::new();
                opts.set_block(web_sys::ScrollLogicalPosition::Nearest);
                el.scroll_into_view_with_scroll_into_view_options(&opts);
            }
        });
    }

    fn show_thread(self, id: &str) {
        self.comments.active.set(Some(id.to_string()));
        if let Some(s) = self.comments.surface() {
            (s.show)(Some(id.to_string()), true);
        }
    }

    fn end_draft(self) {
        self.comments.draft.set(None);
        self.comments.draft_text.set(String::new());
        if let Some(end) = self.comments.surface().and_then(|s| s.end_draft) {
            end();
        }
    }

    async fn submit_comment(self) {
        let c = self.comments;
        let (Some((root, path)), Some(draft)) = (c.target.get_untracked(), c.draft.get_untracked()) else { return };
        let body = c.draft_text.get_untracked();
        if body.trim().is_empty() {
            return;
        }
        // The text may have been typed in since the comment was started.
        let anchor = c.surface().and_then(|s| s.draft_anchor).and_then(|f| f()).unwrap_or(draft);
        match invoke::<_, String>("comment_add", &json!({ "root": root, "path": path, "anchor": anchor, "body": body })).await {
            Ok(id) => {
                self.end_draft();
                c.active.set(Some(id));
                self.load_comments().await;
            }
            Err(e) => toast_err(e),
        }
    }

    /// One of the commands that change a comment; true when it was done.
    async fn change_comment(self, command: &'static str, mut args: Value) -> bool {
        let Some((root, _)) = self.comments.target.get_untracked() else { return false };
        args["root"] = root.into();
        let done = invoke_unit(command, &args).await;
        if let Err(e) = &done {
            toast_err(e.clone());
        }
        self.load_comments().await;
        done.is_ok()
    }
}

/// Store the anchors that editing has changed, after the note `path` was saved.
pub fn save_anchors(root: u32, path: String, moves: Vec<CommentMove>) {
    if moves.is_empty() {
        return;
    }
    spawn_local(async move {
        if let Err(e) = invoke_unit("comment_anchors", &json!({ "root": root, "path": path, "moves": moves })).await {
            toast_err(format!("Cannot keep the places of comments: {e}"));
        }
    });
}

/// Keep the list in step with the note that is open, and the viewer in step with the list.
pub fn install(store: Store) {
    let c = store.comments;
    Effect::new(move |_| {
        let target = store.current.with(is_note);
        if c.target.get_untracked() != target {
            c.target.set(target);
            c.list.set(Vec::new());
            c.places.set(HashMap::new());
            c.active.set(None);
            c.draft.set(None);
            c.draft_text.set(String::new());
            c.replies.set(HashMap::new());
            c.resolved.set(false);
        }
    });
    Effect::new(move |_| {
        // Also after the folder changed: a `git pull` may have brought comments.
        let _ = (c.target.get(), store.index_rev.get());
        spawn(async move { store.load_comments().await });
    });
    Effect::new(move |_| {
        let _ = c.surfaces.get();
        let list = c.list.with(|l| marks(l));
        if let Some(s) = c.surface() {
            (s.set)(list);
        }
    });
    spawn_local(async move {
        let _ = crate::tauri::listen("comments-changed", move |p: wasm_bindgen::JsValue| {
            #[derive(serde::Deserialize)]
            struct Changed {
                root: u32,
                path: String,
            }
            if let Ok(m) = serde_wasm_bindgen::from_value::<Changed>(p) {
                if c.target.get_untracked() == Some((m.root, m.path)) {
                    spawn(async move { store.load_comments().await });
                }
            }
        })
        .await;
    });
}

fn focus(selector: &str) {
    if let Some(el) = query(selector).and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = el.focus();
    }
}

fn when(ms: i64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
    let day = date.to_locale_date_string("default", &js_sys::Object::new());
    let time = format!("{:02}:{:02}", date.get_hours(), date.get_minutes());
    format!("{day} {time}")
}

/// What a thread is about, in a line.
fn about(anchor: &CommentAnchor) -> String {
    match anchor.kind.as_str() {
        "page" => "The whole page".into(),
        "block" if anchor.quote.is_empty() => "A block".into(),
        _ => anchor.quote.clone(),
    }
}

/// Ctrl+Enter sends, Escape gives up.
fn compose_key(ev: web_sys::KeyboardEvent, send: impl FnOnce(), cancel: impl FnOnce()) {
    if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) {
        ev.prevent_default();
        send();
    } else if ev.key() == "Escape" {
        ev.prevent_default();
        ev.stop_propagation();
        cancel();
    }
}

/// One comment of a thread: its text, or the box it is edited in.
#[component]
fn Comment(comment: NoteComment, editing: RwSignal<Option<(String, String)>>) -> impl IntoView {
    let store = use_store();
    let id = comment.id.clone();
    let body = comment.body.clone();
    let first = comment.id == comment.thread;
    let edited = comment.edited > comment.created;
    let time = format!("{}{}", when(comment.created), if edited { " \u{b7} edited" } else { "" });
    let is_editing = {
        let id = id.clone();
        Memo::new(move |_| editing.with(|e| e.as_ref().is_some_and(|(of, _)| *of == id)))
    };
    let save = move || {
        spawn(async move {
            let Some((id, body)) = editing.get_untracked() else { return };
            if store.change_comment("comment_edit", json!({ "id": id, "body": body })).await {
                editing.set(None);
            }
        });
    };
    let (edit_id, edit_body, delete_id) = (id.clone(), body.clone(), id.clone());
    view! {
        <div class="comment" class:reply=!first>
            <div class="comment-meta">
                <time>{time}</time>
                <span class="comment-tools">
                    <button class="comment-link" on:click=move |_| {
                        editing.set(Some((edit_id.clone(), edit_body.clone())));
                        timeout(0, || focus("#comment-edit"));
                    }>"Edit"</button>
                    <button class="comment-link danger" on:click=move |_| {
                        let id = delete_id.clone();
                        spawn(async move {
                            let (title, what) = if first {
                                ("Delete comment", "Delete this comment and its replies? They can't be restored.")
                            } else {
                                ("Delete reply", "Delete this reply? It can't be restored.")
                            };
                            if confirm_box(title, what, "Delete", true).await {
                                store.change_comment("comment_delete", json!({ "id": id })).await;
                            }
                        });
                    }>"Delete"</button>
                </span>
            </div>
            {move || if is_editing.get() {
                view! {
                    <textarea id="comment-edit" class="comment-input" aria-label="Edit comment"
                        prop:value=move || editing.with_untracked(|e| e.as_ref().map(|e| e.1.clone()).unwrap_or_default())
                        on:input=move |ev| {
                            let text = event_target_value(&ev);
                            editing.update(|e| if let Some(e) = e { e.1 = text });
                        }
                        on:keydown=move |ev| compose_key(ev, save, move || editing.set(None))></textarea>
                    <div class="comment-actions">
                        <button class="btn small" on:click=move |_| editing.set(None)>"Cancel"</button>
                        <button class="btn primary small" on:click=move |_| save()>"Save"</button>
                    </div>
                }.into_any()
            } else {
                view! { <div class="comment-body">{body.clone()}</div> }.into_any()
            }}
        </div>
    }
}

#[component]
fn Thread(root: NoteComment, replies: Vec<NoteComment>, removed: bool, editing: RwSignal<Option<(String, String)>>) -> impl IntoView {
    let store = use_store();
    let c = store.comments;
    let id = root.id.clone();
    let resolved = root.resolved > 0;
    let quote = root.anchor.as_ref().map(about).unwrap_or_default();
    let page = root.anchor.as_ref().is_some_and(|a| a.kind == "page");
    let reply = {
        let id = id.clone();
        Memo::new(move |_| c.replies.with(|r| r.get(&id).cloned().unwrap_or_default()))
    };
    let type_reply = {
        let id = id.clone();
        move |text: String| {
            let id = id.clone();
            c.replies.update(|r| {
                r.insert(id, text);
            });
        }
    };
    let clear_reply = {
        let id = id.clone();
        move || {
            c.replies.update(|r| {
                r.remove(&id);
            })
        }
    };
    let send = {
        let id = id.clone();
        move || {
            let id = id.clone();
            spawn(async move {
                let body = c.replies.with_untracked(|r| r.get(&id).cloned().unwrap_or_default());
                let Some((_, path)) = c.target.get_untracked() else { return };
                if !body.trim().is_empty() && store.change_comment("comment_reply", json!({ "path": path, "thread": id, "body": body })).await {
                    c.replies.update(|r| {
                        r.remove(&id);
                    });
                }
            });
        }
    };
    let active = {
        let id = id.clone();
        move || c.active.with(|a| a.as_deref() == Some(id.as_str()))
    };
    let (show_id, key_id, resolve_id) = (id.clone(), id.clone(), id.clone());
    let send_key = send.clone();
    let label = format!("Comment on {quote}");
    view! {
        <article class="comment-thread" id=format!("thread-{id}") class:active=active class:removed=removed tabindex="0"
            aria-label=label
            on:click=move |ev| {
                // Not for what is typed or pressed in the thread.
                let own = ev.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                    .is_some_and(|t| t.closest("button, textarea").ok().flatten().is_none());
                if own {
                    store.show_thread(&show_id);
                }
            }
            on:keydown=move |ev| {
                let here = ev.target() == ev.current_target();
                if here && ev.key() == "Enter" {
                    ev.prevent_default();
                    store.show_thread(&key_id);
                }
            }>
            <blockquote class="comment-quote" class:page=page>{quote}</blockquote>
            <Comment comment=root editing=editing/>
            {replies.into_iter().map(|r| view! { <Comment comment=r editing=editing/> }).collect_view()}
            <textarea class="comment-input comment-reply" rows="1" placeholder="Reply\u{2026}" aria-label="Reply"
                prop:value=move || reply.get() on:input=move |ev| type_reply(event_target_value(&ev))
                on:keydown=move |ev| compose_key(ev, &send_key, clear_reply.clone())></textarea>
            <div class="comment-actions">
                <button class="btn small" on:click=move |_| {
                    let id = resolve_id.clone();
                    spawn(async move { store.change_comment("comment_resolve", json!({ "id": id, "resolved": !resolved })).await; });
                }>{if resolved { "Reopen" } else { "Resolve" }}</button>
                <button class="btn primary small" hidden=move || reply.with(|r| r.trim().is_empty()) on:click=move |_| send()>"Reply"</button>
            </div>
        </article>
    }
}

#[component]
pub fn CommentsPanel() -> impl IntoView {
    let store = use_store();
    let c = store.comments;
    let editing: RwSignal<Option<(String, String)>> = RwSignal::new(None);
    let draft_area = NodeRef::<html::Textarea>::new();

    // The threads of the chosen filter, in the order of the text, and those whose text is gone.
    let threads = Memo::new(move |_| {
        let (list, places, resolved) = (c.list.get(), c.places.get(), c.resolved.get());
        let mut roots: Vec<NoteComment> =
            list.iter().filter(|x| x.id == x.thread && (x.resolved > 0) == resolved).cloned().collect();
        let place = |x: &NoteComment| {
            places.get(&x.id).copied().unwrap_or_else(|| x.anchor.as_ref().map_or(0, |a| i64::from(a.pos)))
        };
        roots.sort_by_key(|x| (place(x), x.created));
        let with_replies = |root: NoteComment| {
            let replies: Vec<NoteComment> = list.iter().filter(|x| x.thread == root.id && x.id != root.id).cloned().collect();
            (root, replies)
        };
        let (gone, here): (Vec<_>, Vec<_>) = roots.into_iter().partition(|x| places.get(&x.id) == Some(&-1));
        (here.into_iter().map(with_replies).collect::<Vec<_>>(), gone.into_iter().map(with_replies).collect::<Vec<_>>())
    });

    let submit = move || spawn(async move { store.submit_comment().await });
    let thread = move |(root, replies): (NoteComment, Vec<NoteComment>), removed: bool| {
        view! { <Thread root=root replies=replies removed=removed editing=editing/> }
    };
    let can_select = move || {
        c.surfaces.track();
        c.surface().is_some_and(|s| s.comment_selection.is_some())
    };
    view! {
        <aside id="comments-panel" aria-label="Comments" hidden=move || !store.comments_visible()>
            <div class="notes-head">
                <div class="notes-title">
                    <strong>"Comments"</strong>
                    <span>{move || c.target.with(|t| t.as_ref().map(|(_, p)| base_name(p).to_string()).unwrap_or_default())}</span>
                </div>
                <div class="seg" role="group" aria-label="Filter">
                    <button class="seg-btn" id="comments-open" class:active=move || !c.resolved.get() aria-pressed=move || (!c.resolved.get()).to_string()
                        on:click=move |_| c.resolved.set(false)>"Open"</button>
                    <button class="seg-btn" id="comments-resolved" class:active=move || c.resolved.get() aria-pressed=move || c.resolved.get().to_string()
                        on:click=move |_| c.resolved.set(true)>"Resolved"</button>
                </div>
                <button class="icon-btn small" id="comments-close" title="Close comments" aria-label="Close comments" on:click=move |_| store.show_comments(false)>{icon_view("x", "")}</button>
            </div>
            <div class="comments-new">
                <button class="btn small" id="comment-selection" title="Comment on the selected text, or the block with the cursor (Ctrl+Shift+M)"
                    hidden=move || !can_select()
                    // The selection in the note stays.
                    on:mousedown=|ev| ev.prevent_default()
                    on:click=move |_| {
                        if let Some(f) = c.surface().and_then(|s| s.comment_selection) {
                            f();
                        }
                    }>"Comment on selection"</button>
                <button class="btn small" id="comment-page" on:click=move |_| {
                    store.draft_comment(CommentAnchor { kind: "page".into(), ..Default::default() });
                }>"Comment on this page"</button>
            </div>
            <div class="comments-list">
                {move || c.draft.get().map(|a| view! {
                    <div class="comment-thread active draft">
                        <blockquote class="comment-quote" class:page=a.kind == "page">{about(&a)}</blockquote>
                        <textarea node_ref=draft_area id="comment-draft" class="comment-input" placeholder="Write a comment\u{2026}" aria-label="New comment"
                            prop:value=move || c.draft_text.get_untracked()
                            on:input=move |ev| c.draft_text.set(event_target_value(&ev))
                            on:keydown=move |ev| compose_key(ev, submit, move || store.end_draft())></textarea>
                        <div class="comment-actions">
                            <button class="btn small" id="comment-cancel" on:click=move |_| store.end_draft()>"Cancel"</button>
                            <button class="btn primary small" id="comment-send" disabled=move || c.draft_text.with(|t| t.trim().is_empty())
                                title="Ctrl+Enter" on:click=move |_| submit()>"Comment"</button>
                        </div>
                    </div>
                })}
                {move || {
                    let (here, gone) = threads.get();
                    if here.is_empty() && gone.is_empty() {
                        return c.draft.with(Option::is_none).then(|| view! {
                            <p class="comments-empty">{if c.resolved.get() {
                                "No resolved comments."
                            } else {
                                "No open comments. Select some text and press Ctrl+Shift+M, or comment on the page."
                            }}</p>
                        }).into_any();
                    }
                    let lost = (!gone.is_empty()).then(|| view! {
                        <h3 class="comments-section">"Text removed"</h3>
                        {gone.into_iter().map(|t| thread(t, true)).collect_view()}
                    });
                    view! {
                        {here.into_iter().map(|t| thread(t, false)).collect_view()}
                        {lost}
                    }.into_any()
                }}
            </div>
            <div class="notes-foot"><span>"Kept by NoteDeck, not in the file"</span></div>
        </aside>
    }
}
