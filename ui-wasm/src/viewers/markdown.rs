//! Markdown viewer (viewers.js `markdownView`) and editor entry point. OWNER: text-viewers agent.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{page, HeadingItem, ImageImport};
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, HtmlIFrameElement};

use crate::comments::Surface;
use crate::minimap::{HeadingMinimap, ScrollSpy};
use super::disk::Disk;
use super::text::editor_disk_api;
use super::common::{dir_url, frame, next_token, preview_url, show_load_error};
use super::editor_bridge::{EditorCallbacks, ensure_editor_loaded, EditorConfig, EditorHandle};
use super::note_links::{add_dropped_images, ask_app, embed_html, flip_task, missing_links, open_link, open_original, save_pasted_image};
use super::text_util::{
    build_md_doc, drop_preview, listen_frame, markdown_css, md_wide, on_load_once, post, read_text, recall_line,
    remember_line, render_md, set_md_wide, set_preview, typing_delay, FindWaiter,
    FrameMsg, Local, MsgGuard, MD_TOOLS, NOT_UTF8,
};
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::image_drop;
use crate::state::{use_store, Store};
use crate::tauri::{invoke, invoke_unit, list_link_targets};
use crate::util::{base_name, icon, parent_path, sleep, spawn, storage_get, storage_set, toast_err};

/// What a breadcrumb of the note `path` shows.
fn crumbs(store: Store, root: u32, path: &str) -> Vec<String> {
    let folder = store.config.with_untracked(|c| c.roots.iter().find(|r| r.id == root).map(|r| r.name.clone()));
    page::crumbs(&folder.unwrap_or_default(), path)
}

#[derive(serde::Deserialize)]
struct SubPage {
    path: String,
    link: String,
}

/// Message `type: "theme"` with the app theme and the custom-theme preview colours.
pub fn theme_msg(theme: &str, vars: Option<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({ "type": "theme", "theme": theme, "vars": vars })
}

fn wide_title(on: bool) -> &'static str {
    if on { "Use a comfortable line length" } else { "Use the full width" }
}

/// The rendered note, or a hint when there is nothing in it. `key` switches to editing.
fn body_or_empty(text: &str, html: String, key: Option<String>) -> String {
    // A new page holds an empty heading only, which would look like a fault.
    if text.trim().is_empty() || page::is_blank(text) {
        let how = key.map_or("Use the Edit button".to_string(), |k| format!("Press {}", crate::util::esc(&k)));
        format!(r#"<p style="color: var(--muted); text-align: center; margin-top: 20vh">This note is empty. {how} to write in it.</p>"#)
    } else {
        html
    }
}

/// Where a viewer says the comments are.
fn set_places(store: Store, places: serde_json::Value) {
    #[derive(serde::Deserialize)]
    struct Place {
        id: String,
        pos: i64,
    }
    let places: Vec<Place> = serde_json::from_value(places).unwrap_or_default();
    store.comments.places.set(places.into_iter().map(|p| (p.id, p.pos)).collect());
}

fn editor_comments(ed: &EditorHandle) -> Surface {
    let (set, show, anchor, end, selection) = (ed.clone(), ed.clone(), ed.clone(), ed.clone(), ed.clone());
    let nothing = serde_json::Value::Null;
    let (n1, n2, n3) = (nothing.clone(), nothing.clone(), nothing);
    Surface {
        set: Rc::new(move |list| {
            set.comments("setComments", &list);
        }),
        show: Rc::new(move |id, scroll| {
            show.comments(if scroll { "revealComment" } else { "activateComment" }, &serde_json::json!(id));
        }),
        draft_anchor: Some(Rc::new(move || serde_json::from_value(anchor.comments("draftAnchor", &n1)).ok())),
        end_draft: Some(Rc::new(move || {
            end.comments("endDraft", &n2);
        })),
        comment_selection: Some(Rc::new(move || {
            selection.comments("comment", &n3);
        })),
    }
}

/// The rendered note as the comments know it: its frame marks the words.
fn frame_comments(pf: &Rc<RefCell<Option<HtmlIFrameElement>>>, token: &str) -> Surface {
    let send = |msg: fn(serde_json::Value) -> serde_json::Value| {
        let (pf, token) = (pf.clone(), token.to_string());
        move |value: serde_json::Value| {
            if let Some(f) = pf.borrow().as_ref() {
                post(f, &token, msg(value));
            }
        }
    };
    let set = send(|list| serde_json::json!({"type": "comments", "list": list}));
    let show = send(|v| serde_json::json!({"type": "comment-show", "id": v[0], "scroll": v[1]}));
    Surface {
        set: Rc::new(set),
        show: Rc::new(move |id, scroll| show(serde_json::json!([id, scroll]))),
        draft_anchor: None,
        end_draft: None,
        comment_selection: None,
    }
}

/// Messages both the rendered view and the split preview answer the same way.
fn note_msg(store: Store, root: u32, path: &str, pf: &Rc<RefCell<Option<HtmlIFrameElement>>>, token: &str, m: FrameMsg) {
    let (path, pf, token) = (path.to_string(), pf.clone(), token.to_string());
    match m.kind.as_str() {
        "open-wiki" | "open-url" => open_link(store, root, path, m.target),
        "edit-original" => open_original(store, root, path, m.target),
        "comment-open" => store.open_comment(m.target),
        "comment-places" => set_places(store, serde_json::from_str(&m.target).unwrap_or_default()),
        "diagram" => crate::export::diagram_menu_at(root, &path, pf.borrow().as_ref(), m.svg, m.x, m.y),
        "open-path" => {
            let t = js_sys::decode_uri_component(&m.target).map(String::from).unwrap_or(m.target);
            open_link(store, root, path, t);
        }
        "links" => spawn_local(async move {
            let missing = missing_links(store, root, &path, m.list).await;
            if let Some(f) = pf.borrow().as_ref() {
                post(f, &token, serde_json::json!({"type": "links", "missing": missing}));
            }
        }),
        "embeds" => spawn_local(async move {
            let mut items = serde_json::Map::new();
            for t in m.list {
                let html = embed_html(root, &path, &t, false).await;
                items.insert(t, html.into());
            }
            if let Some(f) = pf.borrow().as_ref() {
                post(f, &token, serde_json::json!({"type": "embeds", "items": items}));
            }
        }),
        _ => {}
    }
}

/// Ticking tasks in the rendered note. Every change is made to the text the note was rendered
/// from, and only written while the file still holds exactly that text.
struct Tasks {
    ctx: ViewerCtx,
    store: Store,
    path: Rc<RefCell<String>>,
    pf: Rc<RefCell<Option<HtmlIFrameElement>>>,
    token: String,
    outline: Rc<RefCell<Vec<HeadingItem>>>,
    spy: ScrollSpy,
    locked: RwSignal<bool>,
    text: RefCell<String>,
    queue: RefCell<VecDeque<(usize, bool)>>,
    busy: Cell<bool>,
}

impl Tasks {
    fn toggle(self: Rc<Self>, line: usize, checked: bool) {
        self.queue.borrow_mut().push_back((line, checked));
        if self.busy.replace(true) {
            return;
        }
        spawn_local(async move {
            loop {
                let next = self.queue.borrow_mut().pop_front();
                let Some((line, checked)) = next else { break };
                if let Err(e) = self.write(line, checked).await {
                    self.queue.borrow_mut().clear();
                    toast_err(e);
                }
            }
            self.busy.set(false);
            // Tell the shell about the new time stamp, or it would reload the page we just changed.
            let (root, path) = (self.ctx.root, self.path.borrow().clone());
            self.store.load_tree(root).await;
            if self.store.is_current(root, &path) {
                if let Some(n) = self.store.node_info(root, &path) {
                    self.store.modified.set_value(n.modified);
                }
            }
        });
    }

    async fn write(&self, line: usize, checked: bool) -> Result<(), String> {
        let (root, path) = (self.ctx.root, self.path.borrow().clone());
        let disk = Disk::new(root, String::new(), false);
        let on_disk = disk.read_text(&path).await;
        if on_disk.is_ok() && !disk.editable() {
            return Err(NOT_UTF8.into());
        }
        let shown = self.text.borrow().clone();
        if page::parse_settings(&shown).locked {
            return Err("This page is locked. Unlock it to check off tasks.".into());
        }
        let next = match &on_disk {
            Ok(t) if *t == shown => flip_task(&shown, line, checked),
            _ => None,
        };
        let (text, result) = match (next, on_disk) {
            (Some(next), _) => match disk.write_text(&path, &next).await {
                Ok(()) => (next, Ok(())),
                Err(e) if e.starts_with(notedeck_types::CONFLICT_PREFIX) => (shown, Err("The note changed in the meantime. Tick the task once more.".to_string())),
                Err(e) => (shown, Err(format!("Cannot save the task: {e}"))),
            },
            (None, Ok(t)) => (t, Err("The note changed in the meantime, so it was loaded again. Tick the task once more.".to_string())),
            (None, Err(e)) => (shown, Err(format!("Cannot save the task: {e}"))),
        };
        *self.text.borrow_mut() = text.clone();
        self.locked.set(page::parse_settings(&text).locked);
        if let Ok(r) = render_md(&text).await {
            if let Some(f) = self.pf.borrow().as_ref() {
                let html = page::fill_breadcrumb(&r.html, &crumbs(self.store, root, &path));
                post(f, &self.token, serde_json::json!({"type": "html", "html": body_or_empty(&text, html, self.store.key_of_untracked("view-edit"))}));
            }
            (self.ctx.on_stats)(r.stats);
            (self.ctx.on_outline)(r.outline.clone());
            *self.outline.borrow_mut() = r.outline;
            self.spy.refresh(&self.outline.borrow());
        }
        result
    }
}

#[component]
pub fn MarkdownView(ctx: ViewerCtx) -> impl IntoView {
    let host = NodeRef::<html::Div>::new();
    let token = next_token();
    let destroyed = Rc::new(std::cell::Cell::new(false));
    let pf: Rc<RefCell<Option<HtmlIFrameElement>>> = Rc::new(RefCell::new(None));
    let path = Rc::new(RefCell::new(ctx.path.clone()));
    let outline: Rc<RefCell<Vec<HeadingItem>>> = Rc::new(RefCell::new(Vec::new()));
    let waiter = Rc::new(FindWaiter::default());
    let guard: Rc<RefCell<Option<super::text_util::MsgGuard>>> = Rc::new(RefCell::new(None));
    let store = use_store();
    let wide = RwSignal::new(md_wide());
    let locked = RwSignal::new(false);
    let spy = ScrollSpy::new(recall_line(ctx.root, &ctx.path));
    let comments: Rc<Cell<u64>> = Rc::default();
    (ctx.keep_view)(Rc::new(|| None)); // `recall_line` below knows the place

    // Theme / custom-theme colours: push into the frame whenever they change.
    {
        let pf = pf.clone();
        let token = token.clone();
        Effect::new(move |_| {
            let theme = ctx.theme.get();
            let vars = ctx.preview_vars.get();
            if let Some(f) = pf.borrow().as_ref() {
                post(f, &token, theme_msg(&theme, vars));
            }
        });
    }

    // Originals of synced blocks may have changed.
    {
        let (pf, token) = (pf.clone(), token.clone());
        Effect::new(move |seen: Option<u64>| {
            let rev = store.index_rev.get();
            if let (Some(seen), Some(f)) = (seen, pf.borrow().as_ref()) {
                if seen != rev {
                    post(f, &token, serde_json::json!({"type": "refresh-synced"}));
                }
            }
            rev
        });
    }

    {
        let comments = comments.clone();
        let (destroyed, pf, path, outline, waiter, guard, token, ctx) = (
            destroyed.clone(),
            pf.clone(),
            path.clone(),
            outline.clone(),
            waiter.clone(),
            guard.clone(),
            token.clone(),
            ctx.clone(),
        );
        host.on_load(move |el| {
            // Fetched while the file is read (once per window).
            spawn_local(async {
                let _ = markdown_css().await;
            });
            spawn_local(async move {
                let loaded = async {
                    let text = read_text(ctx.root, &path.borrow().clone()).await?;
                    let css = markdown_css().await?;
                    let r = match super::recent::markdown(&text) {
                        Some(r) => r,
                        None => {
                            let r = render_md(&text).await?;
                            super::recent::keep_markdown(&text, &r);
                            r
                        }
                    };
                    Ok::<_, String>((text, css, r))
                }
                .await;
                if destroyed.get() {
                    return;
                }
                let (text, css, r) = match loaded {
                    Ok(v) => v,
                    Err(e) => {
                        show_load_error(&el, &e);
                        return;
                    }
                };
                (ctx.on_stats)(r.stats);
                (ctx.on_outline)(r.outline.clone());
                *outline.borrow_mut() = r.outline;
                spy.refresh(&outline.borrow());
                locked.set(page::parse_settings(&text).locked);

                let theme = ctx.theme.get_untracked();
                let base = dir_url(ctx.root, &path.borrow());
                let html = page::fill_breadcrumb(&r.html, &crumbs(store, ctx.root, &path.borrow()));
                let doc = build_md_doc(&body_or_empty(&text, html, store.key_of_untracked("view-edit")), &css, &theme, &base, &token, !ctx.remote);
                let f = frame(None, Some(&doc));
                {
                    let (f2, token, ctx2, path2) = (f.clone(), token.clone(), ctx.clone(), path.clone());
                    let (pf2, destroyed, comments) = (pf.clone(), destroyed.clone(), comments.clone());
                    on_load_once(&f, move || {
                        if !destroyed.get() {
                            comments.set(store.comments.set_surface(frame_comments(&pf2, &token)));
                        }
                        let t = ctx2.theme.get_untracked();
                        let v = ctx2.preview_vars.get_untracked();
                        post(&f2, &token, theme_msg(&t, v));
                        if let Some(line) = recall_line(ctx2.root, &path2.borrow()) {
                            post(&f2, &token, serde_json::json!({"type": "scroll-line", "line": line}));
                        }
                    });
                }
                let _ = el.append_child(&f);
                *pf.borrow_mut() = Some(f);

                // Messages from the frame: only from this frame's window, with our token.
                let g = {
                    let pf = pf.clone();
                    let (on_count, waiter) = (ctx.on_find_count.clone(), waiter.clone());
                    let tasks = Rc::new(Tasks {
                        ctx: ctx.clone(),
                        store,
                        path: path.clone(),
                        pf: pf.clone(),
                        token: token.clone(),
                        outline: outline.clone(),
                        spy,
                        locked,
                        text: RefCell::new(text),
                        queue: RefCell::default(),
                        busy: Cell::new(false),
                    });
                    let (path, tk, pf_msg, root, ol_msg) = (path.clone(), token.clone(), pf.clone(), ctx.root, outline.clone());
                    listen_frame(
                        move || pf.borrow().clone(),
                        token.clone(),
                        move |m| {
                            if m.kind == "find-count" {
                                let c = FindCount { current: m.current, total: m.total };
                                on_count(c);
                                waiter.deliver(c);
                            } else if m.kind == "scroll" {
                                remember_line(root, &path.borrow(), m.line);
                                spy.on_scroll(&ol_msg.borrow(), m.line, Some(m.ratio));
                            } else if m.kind == "toggle-task" {
                                tasks.clone().toggle(m.line as usize, m.checked);
                            } else {
                                note_msg(store, root, &path.borrow(), &pf_msg, &tk, m);
                            }
                        },
                    )
                };
                *guard.borrow_mut() = Some(g);

                let api = {
                    let (pf1, tk1, w1) = (pf.clone(), token.clone(), waiter.clone());
                    let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> =
                        Rc::new(move |query, forward, again| {
                            let fut = w1.arm();
                            if let Some(f) = pf1.borrow().as_ref() {
                                post(f, &tk1, serde_json::json!({"type":"find","query":query,"forward":forward,"again":again}));
                            }
                            Box::pin(fut)
                        });
                    let (pf2, tk2) = (pf.clone(), token.clone());
                    let clear: Rc<dyn Fn()> = Rc::new(move || {
                        if let Some(f) = pf2.borrow().as_ref() {
                            post(f, &tk2, serde_json::json!({"type":"clear-find"}));
                        }
                    });
                    let (pf3, tk3, ol) = (pf.clone(), token.clone(), outline.clone());
                    let jump: Rc<dyn Fn(usize)> = Rc::new(move |idx| {
                        let index = ol.borrow().get(idx).map(|h| h.index);
                        // viewers.js posts the number itself as the target for a numeric jump.
                        if let Some(f) = pf3.borrow().as_ref() {
                            post(f, &tk3, serde_json::json!({"type":"scroll-heading","target":idx,"index":index}));
                        }
                    });
                    let (pf4, tk4, path4, root4) = (pf.clone(), token.clone(), path.clone(), ctx.root);
                    let set_path: Rc<dyn Fn(String)> = Rc::new(move |p| {
                        *path4.borrow_mut() = p.clone();
                        if let Some(f) = pf4.borrow().as_ref() {
                            post(f, &tk4, serde_json::json!({"type":"base","href":dir_url(root4, &p)}));
                        }
                    });
                    let (pf5, tk5, path5, root5) = (pf.clone(), token.clone(), path.clone(), ctx.root);
                    let goto: Rc<dyn Fn(u32)> = Rc::new(move |line| {
                        // Also remembered, for a frame that has not loaded yet.
                        remember_line(root5, &path5.borrow(), line as f64);
                        if let Some(f) = pf5.borrow().as_ref() {
                            post(f, &tk5, serde_json::json!({"type": "scroll-line", "line": line, "flash": true}));
                        }
                    });
                    ViewerApi {
                        can_edit: true,
                        find: Some(find),
                        clear_find: Some(clear),
                        focus_find: None,
                        save: None,
                        jump_to_heading: Some(jump),
                        set_path: Some(set_path),
                        goto_line: Some(goto),
                    disk: None,
                    }
                };
                (ctx.register)(api);
            });
        });
    }

    {
        let (destroyed, guard, pf) = (destroyed.clone(), guard.clone(), pf.clone());
        let cleanup = Local::new((destroyed, guard, pf, comments));
        on_cleanup(move || {
            let (destroyed, guard, pf, comments) = cleanup.take();
            destroyed.set(true);
            store.comments.remove_surface(comments.get());
            let g = guard.borrow_mut().take();
            if let Some(g) = g {
                g.remove();
            }
            let f = pf.borrow_mut().take();
            if let Some(f) = f {
                f.remove();
            }
        });
    }

    let on_wide = {
        move |_| {
            let on = !wide.get_untracked();
            wide.set(on);
            set_md_wide(on);
            if let Some(f) = pf.borrow().as_ref() {
                post(f, &token, serde_json::json!({"type": "wide", "on": on}));
            }
        }
    };
    view! {
        <div class="md-view" class:nd-locked=move || locked.get()>
            <div class="nd-host" node_ref=host></div>
            <button
                class="icon-btn md-wide-btn"
                class:active=move || wide.get()
                aria-pressed=move || wide.get().to_string()
                title=move || wide_title(wide.get())
                inner_html=icon("width", "")
                on:click=on_wide
            ></button>
            <HeadingMinimap spy=spy/>
        </div>
    }
}

pub const SYNC_ICON: &str = r#"<svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m7 15 5 5 5-5"/><path d="m7 9 5-5 5 5"/></svg>"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MdMode {
    Live,
    Split,
    Raw,
}

impl MdMode {
    fn from_storage() -> Self {
        match storage_get("ndMdMode").as_deref() {
            Some("split") => Self::Split,
            Some("raw") => Self::Raw,
            _ => Self::Live,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Split => "split",
            Self::Raw => "raw",
        }
    }

    fn cm_mode(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Split | Self::Raw => "raw",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Live => Self::Split,
            Self::Split => Self::Raw,
            Self::Raw => Self::Live,
        }
    }
}

struct MdEd {
    ctx: ViewerCtx,
    token: String,
    path: Rc<RefCell<String>>,
    original: Rc<RefCell<String>>,
    disk: Rc<Disk>,
    editor: RefCell<Option<EditorHandle>>,
    pv: RefCell<Option<HtmlElement>>,
    pf: Rc<RefCell<Option<HtmlIFrameElement>>>,
    frame_ready: Cell<bool>,
    pending_html: RefCell<Option<String>>,
    outline: RefCell<Vec<HeadingItem>>,
    spy: ScrollSpy,
    render_seq: Cell<u64>,
    destroyed: Cell<bool>,
    scroll_sync: Cell<bool>,
    mode: RwSignal<MdMode>,
    preview_debounce: crate::util::Timer,
    guard: RefCell<Option<MsgGuard>>,
    live_tokens: RefCell<HashSet<String>>,
    /// Registration for dropped pictures (`image_drop`).
    drop_target: Cell<Option<u64>>,
    /// This editor as the comments know it.
    comments: Cell<u64>,
    /// The note is a page (`editor: page`). It opens in Live, and its mode choice is its own.
    page: Cell<bool>,
    locked: RwSignal<bool>,
    store: Store,
}

impl MdEd {
    fn post(&self, msg: serde_json::Value) {
        if let Some(f) = self.pf.borrow().as_ref() {
            post(f, &self.token, msg);
        }
    }

    async fn update_preview(self: Rc<Self>, force_init: bool) {
        if self.destroyed.get() {
            return;
        }
        let Some(ed) = self.editor.borrow().clone() else { return };
        let src = ed.get_value();
        let seq = self.render_seq.get() + 1;
        self.render_seq.set(seq);
        let r = match render_md(&src).await {
            Ok(r) => r,
            Err(e) => {
                (self.ctx.set_status)(format!("Preview failed: {e}"));
                return;
            }
        };
        if self.destroyed.get() || seq != self.render_seq.get() {
            return;
        }
        (self.ctx.on_stats)(r.stats);
        (self.ctx.on_outline)(r.outline.clone());
        *self.outline.borrow_mut() = r.outline;
        self.spy.refresh(&self.outline.borrow());

        if self.mode.get_untracked() != MdMode::Split {
            return;
        }
        let Some(pv) = self.pv.borrow().clone() else { return };
        let base = dir_url(self.ctx.root, &self.path.borrow());
        let body = page::fill_breadcrumb(&r.html, &crumbs(self.store, self.ctx.root, &self.path.borrow()));
        let missing = self.pf.borrow().is_none();
        if missing || force_init {
            let css = markdown_css().await.unwrap_or_default();
            if self.destroyed.get() || seq != self.render_seq.get() {
                return;
            }
            self.frame_ready.set(false);
            let theme = self.ctx.theme.get_untracked();
            let doc = build_md_doc(&body, &css, &theme, &base, &self.token, false);
            let pf = frame(None, Some(&doc));
            {
                let me = self.clone();
                on_load_once(&pf, move || {
                    me.frame_ready.set(true);
                    let t = me.ctx.theme.get_untracked();
                    let v = me.ctx.preview_vars.get_untracked();
                    me.post(theme_msg(&t, v));
                    if let Some(html) = me.pending_html.borrow_mut().take() {
                        me.post(serde_json::json!({"type": "html", "html": html}));
                    }
                    me.sync_preview();
                });
            }
            pv.replace_children_with_node_1(&pf);
            *self.pf.borrow_mut() = Some(pf);
        } else if !self.frame_ready.get() {
            *self.pending_html.borrow_mut() = Some(body);
        } else {
            self.post(serde_json::json!({"type": "html", "html": body}));
        }
    }

    /// Bring the split preview to the line at the top of the editor.
    fn sync_preview(&self) {
        if self.scroll_sync.get() && self.mode.get_untracked() == MdMode::Split {
            if let Some(ed) = self.editor.borrow().as_ref() {
                self.post(serde_json::json!({"type": "scroll-line", "line": ed.get_top_line()}));
            }
        }
    }

    fn set_mode(self: &Rc<Self>, m: MdMode) {
        self.mode.set(m);
        // The property may have been typed or removed since (in Source).
        if let Some(ed) = self.editor.borrow().as_ref() {
            let val = ed.get_value();
            self.page.set(page::is_page(&val));
            self.locked.set(page::parse_settings(&val).locked);
            ed.set_page(self.page.get());
            ed.set_mode(m.cm_mode());
        }
        if !self.page.get() {
            storage_set("ndMdMode", m.as_str());
        }
        if m == MdMode::Split {
            let me = self.clone();
            spawn_local(async move {
                me.clone().update_preview(false).await;
                me.sync_preview();
            });
        }
        if let Some(ed) = self.editor.borrow().as_ref() {
            ed.focus();
        }
    }

    async fn save(self: Rc<Self>) -> Result<bool, String> {
        if !self.disk.editable() {
            return Ok(false);
        }
        let _turn = self.disk.turn().await;
        let Some(ed) = self.editor.borrow().clone() else { return Ok(false) };
        let content = ed.get_value();
        let path = self.path.borrow().clone();
        self.disk.write_text(&path, &content).await?;
        *self.original.borrow_mut() = content;
        (self.ctx.on_dirty)(ed.get_value() != *self.original.borrow());
        // What was typed around comments is known to the file now.
        if ed.get_value() == *self.original.borrow() {
            let moves = serde_json::from_value(ed.comments("commentMoves", &serde_json::Value::Null)).unwrap_or_default();
            crate::comments::save_anchors(self.ctx.root, path, moves);
        }
        Ok(true)
    }

    /// The title of a page was left: a file that is still "Untitled" gets its name.
    async fn name_after_title(self: Rc<Self>, title: String) {
        // A save in progress goes first; those asked for meanwhile wait and use the new name.
        let _turn = self.disk.turn().await;
        let Some(ed) = self.editor.borrow().clone() else { return };
        let path = self.path.borrow().clone();
        if self.destroyed.get() || !self.disk.editable() || !is_untitled_file(&path) {
            return;
        }
        let content = ed.get_value();
        if content != *self.original.borrow() {
            // Unsaved text is written first; if that fails the name stays (the next save says why).
            if self.disk.write_text(&path, &content).await.is_err() {
                return;
            }
            *self.original.borrow_mut() = content;
            if !self.destroyed.get() {
                (self.ctx.on_dirty)(ed.get_value() != *self.original.borrow());
            }
        }
        self.store.name_after_title(self.ctx.root, &path, &title).await;
    }

    /// What the "/" menu of a page asks the app for: a sub-page, or files to put in. `id` is
    /// the place in the text that waits for the link.
    async fn command(self: Rc<Self>, name: String, id: u32) {
        let Some(ed) = self.editor.borrow().clone() else { return };
        let (root, note, store) = (self.ctx.root, self.path.borrow().clone(), self.store);
        if name == "page" {
            let sub: SubPage = match invoke("create_subpage", &serde_json::json!({ "root": root, "note": note })).await {
                Ok(sub) => sub,
                Err(e) => return toast_err(e),
            };
            if self.destroyed.get() || !ed.finish_insert(id, std::slice::from_ref(&sub.link)) {
                return toast_err(format!("The page was made as {}, but the note was closed before the link was put in", sub.path));
            }
            // The link must be saved and indexed, so that renaming the new page rewrites it.
            if let Err(e) = self.clone().save().await {
                return toast_err(format!("The page was made, but this note could not be saved: {e}"));
            }
            let _ = invoke_unit("index_note", &serde_json::json!({ "root": root, "path": note })).await;
            crate::viewstate::forget(root, &sub.path);
            crate::viewers::text_util::forget_line(root, &sub.path);
            store.load_tree(root).await;
            store.reveal_in_tree(root, &sub.path);
            store.pin_current();
            store.pin_tab(root, &sub.path);
            store.open_entry(root, &sub.path, Some(true)).await;
            return;
        }
        let paths: Vec<String> = match invoke("pick_attachments", &serde_json::json!({ "kind": name })).await {
            Ok(paths) => paths,
            Err(e) => return toast_err(e),
        };
        let links = if paths.is_empty() {
            Vec::new()
        } else if name == "image" {
            add_dropped_images(root, &note, paths).await
        } else {
            match invoke::<_, ImageImport>("add_attachments", &serde_json::json!({ "root": root, "note": note, "paths": paths })).await {
                Ok(done) => {
                    done.errors.into_iter().for_each(toast_err);
                    done.links
                }
                Err(e) => {
                    toast_err(format!("Cannot add the file: {e}"));
                    Vec::new()
                }
            }
        };
        if links.is_empty() {
            ed.finish_insert(id, &[]);
            return;
        }
        self.insert_images(&ed, id, &links, &note);
        store.load_tree(root).await;
    }

    /// The page is closed with the cursor still in its title: name it after the saved one.
    fn name_on_close(&self) {
        let (store, root, path) = (self.store, self.ctx.root, self.path.borrow().clone());
        if !self.page.get() || store.is_loose(root) || !is_untitled_file(&path) {
            return;
        }
        spawn(async move {
            // After whatever replaces this editor has read the file.
            sleep(300).await;
            let disk = Disk::new(root, String::new(), false);
            let Ok(text) = disk.read_text(&path).await else { return };
            if let Some(title) = page::title(&text).filter(|_| disk.editable() && page::is_page(&text)) {
                store.name_after_title(root, &path, title).await;
            }
        });
    }

    /// Picture files dropped on the editor or its preview.
    fn take_images(self: Rc<Self>, paths: Vec<String>, x: f64, y: f64) {
        let Some(ed) = self.editor.borrow().clone() else { return };
        let id = ed.begin_insert(x, y);
        if id == 0 {
            toast_err("This note cannot be changed right now, so no picture was added");
            return;
        }
        let note = self.path.borrow().clone();
        spawn_local(async move {
            let links = add_dropped_images(self.ctx.root, &note, paths).await;
            if !links.is_empty() {
                self.insert_images(&ed, id, &links, &note);
            } else {
                ed.finish_insert(id, &[]);
            }
        });
    }

    /// Put the links where they were asked for, unless the note has gone elsewhere meanwhile.
    fn insert_images(&self, ed: &EditorHandle, id: u32, links: &[String], note: &str) {
        let same_folder = parent_path(&self.path.borrow()) == parent_path(note);
        if self.destroyed.get() || !same_folder || !ed.finish_insert(id, links) {
            toast_err("The note was closed or changed, so the saved picture was not linked in it");
        }
    }

    fn destroy(&self) {
        self.destroyed.set(true);
        self.name_on_close();
        if let Some(id) = self.drop_target.take() {
            image_drop::unregister(id);
        }
        self.store.comments.remove_surface(self.comments.get());
        self.preview_debounce.clear();
        if let Some(g) = self.guard.borrow_mut().take() {
            g.remove();
        }
        if let Some(ed) = self.editor.borrow_mut().take() {
            ed.destroy();
        }
        if let Some(f) = self.pf.borrow_mut().take() {
            f.remove();
        }
        let tokens: Vec<String> = self.live_tokens.borrow_mut().drain().collect();
        for tok in tokens {
            drop_preview(&tok);
        }
    }
}

pub fn drag_gutter(wrap: &HtmlElement, g: &HtmlElement, e: web_sys::PointerEvent) {
    let _ = g.set_pointer_capture(e.pointer_id());
    let rect = wrap.get_bounding_client_rect();
    let _ = wrap.class_list().add_1("dragging");
    let wrap2 = wrap.clone();
    let mv = wasm_bindgen::prelude::Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |ev: web_sys::PointerEvent| {
        let pct = (((ev.client_x() as f64 - rect.left()) / rect.width()) * 100.0).clamp(20.0, 80.0);
        let _ = wrap2.style().set_property("grid-template-columns", &format!("{pct}% 6px 1fr"));
    });
    let _ = g.add_event_listener_with_callback("pointermove", mv.as_ref().unchecked_ref());
    let (wrap3, g3) = (wrap.clone(), g.clone());
    let up = wasm_bindgen::prelude::Closure::once_into_js(move || {
        let _ = wrap3.class_list().remove_1("dragging");
        let _ = g3.remove_event_listener_with_callback("pointermove", mv.as_ref().unchecked_ref());
        drop(mv);
    });
    let opts = web_sys::AddEventListenerOptions::new();
    opts.set_once(true);
    let _ = g.add_event_listener_with_callback_and_add_event_listener_options("pointerup", up.unchecked_ref(), &opts);
}

fn is_untitled_file(path: &str) -> bool {
    let name = base_name(path);
    page::is_untitled(name.rsplit_once('.').map_or(name, |(stem, _)| stem))
}

#[component]
pub fn MarkdownEditor(ctx: ViewerCtx) -> impl IntoView {
    let wrap_ref = NodeRef::<html::Div>::new();
    let host_ref = NodeRef::<html::Div>::new();
    let pv_ref = NodeRef::<html::Div>::new();
    let gutter_ref = NodeRef::<html::Div>::new();
    let mode_sig = RwSignal::new(MdMode::from_storage());
    let store = use_store();
    let wide = RwSignal::new(md_wide());
    let sync_sig = RwSignal::new(storage_get("ndScrollSync").as_deref() != Some("0"));
    let locked_sig = RwSignal::new(false);
    let spy = ScrollSpy::new(recall_line(ctx.root, &ctx.path));

    let st = Rc::new(MdEd {
        ctx: ctx.clone(),
        token: next_token(),
        path: Rc::new(RefCell::new(ctx.path.clone())),
        original: Rc::new(RefCell::new(String::new())),
        disk: Disk::new(ctx.root, String::new(), ctx.remote),
        editor: RefCell::new(None),
        pv: RefCell::new(None),
        pf: Rc::new(RefCell::new(None)),
        frame_ready: Cell::new(false),
        pending_html: RefCell::new(None),
        outline: RefCell::new(Vec::new()),
        spy,
        render_seq: Cell::new(0),
        destroyed: Cell::new(false),
        scroll_sync: Cell::new(sync_sig.get_untracked()),
        mode: mode_sig,
        preview_debounce: crate::util::Timer::default(),
        guard: RefCell::new(None),
        live_tokens: RefCell::new(HashSet::new()),
        drop_target: Cell::new(None),
        page: Cell::new(false),
        locked: locked_sig,
        comments: Cell::new(0),
        store,
    });

    // React to app theme / custom theme preview vars.
    {
        let st = st.clone();
        Effect::new(move |_| {
            let theme = ctx.theme.get();
            let vars = ctx.preview_vars.get();
            if let Some(ed) = st.editor.borrow().as_ref() {
                ed.set_theme(&theme);
            }
            st.post(theme_msg(&theme, vars));
        });
    }

    // Originals of synced blocks may have changed.
    {
        let st = st.clone();
        Effect::new(move |seen: Option<u64>| {
            let rev = store.index_rev.get();
            if seen.is_some_and(|seen| seen != rev) {
                if let Some(ed) = st.editor.borrow().as_ref() {
                    ed.refresh_synced();
                }
                st.post(serde_json::json!({"type": "refresh-synced"}));
            }
            rev
        });
    }

    // Mount CodeMirror once host exists.
    {
        let st = st.clone();
        let ctx = ctx.clone();
        host_ref.on_load(move |el| {
            let el: web_sys::Element = el.unchecked_into();
            if let Some(pv) = pv_ref.get_untracked() {
                let pv: HtmlElement = pv.unchecked_into();
                let _ = pv.style().set_property("position", "relative");
                *st.pv.borrow_mut() = Some(pv);
            }
            let g = {
                let st2 = st.clone();
                let st3 = st.clone();
                listen_frame(
                    move || st2.pf.borrow().clone(),
                    st.token.clone(),
                    move |m| {
                        if m.kind == "find-count" {
                            (st3.ctx.on_find_count)(FindCount { current: m.current, total: m.total });
                        } else if m.kind == "scroll" {
                            if m.line >= 1.0 || m.ratio > 0.0 {
                                st3.spy.on_scroll(&st3.outline.borrow(), m.line, Some(m.ratio));
                            }
                            if st3.scroll_sync.get() && m.line >= 1.0 {
                                if let Some(ed) = st3.editor.borrow().as_ref() {
                                    ed.scroll_to_line(m.line);
                                }
                            }
                        } else {
                            note_msg(st3.store, st3.ctx.root, &st3.path.borrow(), &st3.pf, &st3.token, m);
                        }
                    },
                )
            };
            *st.guard.borrow_mut() = Some(g);

            // Fetched while the file is read; awaited below.
            spawn_local(async {
                let _ = markdown_css().await;
            });
            spawn_local(async {
                let _ = ensure_editor_loaded(true).await;
            });
            spawn_local(async move {
                let p = st.path.borrow().clone();
                let text = match st.disk.read_text(&p).await {
                    Ok(t) => t,
                    Err(e) => {
                        show_load_error(&el, &e);
                        return;
                    }
                };
                if st.destroyed.get() {
                    return;
                }
                let _ = markdown_css().await;
                if let Err(e) = ensure_editor_loaded(true).await {
                    (ctx.set_status)(format!("Editor failed to load: {e}"));
                    return;
                }
                if st.destroyed.get() {
                    return;
                }
                *st.original.borrow_mut() = text.clone();
                st.page.set(page::is_page(&text));
                st.locked.set(page::parse_settings(&text).locked);
                if st.page.get() {
                    st.mode.set(MdMode::Live);
                }

                let cfg = EditorConfig {
                    value: text.clone(),
                    mode: st.mode.get_untracked().cm_mode().into(),
                    lang: Some("md".into()),
                    line_numbers: false,
                    wrap: true,
                    read_only: !st.disk.editable(),
                    theme: ctx.theme.get_untracked(),
                    page: st.page.get(),
                    collab: (ctx.remote && st.disk.editable()).then(|| (ctx.root, p.clone())),
                    files: st.disk.editable() && !store.is_loose(ctx.root),
                    crumbs: crumbs(store, ctx.root, &p),
                    note: p.clone(),
                };
                if !st.disk.editable() {
                    (ctx.set_status)(NOT_UTF8.into());
                }

                let st_chg = st.clone();
                let st_mode = st.clone();
                let st_link = st.clone();
                let root = ctx.root;
                let cbs = EditorCallbacks {
                    base_url: Some(dir_url(ctx.root, &p)),
                    on_change: Some(Rc::new(move |value: String| {
                        let dirty = value != *st_chg.original.borrow();
                        st_chg.locked.set(page::parse_settings(&value).locked);
                        (st_chg.ctx.on_dirty)(dirty);
                        // Rendering gives the word count and outline too, so it is all
                        // that is needed.
                        let me_p = st_chg.clone();
                        st_chg.preview_debounce.set(typing_delay(value.len(), 180), move || {
                            spawn_local(me_p.update_preview(false));
                        });
                    })),
                    // Ctrl+S and autosave are the shell's: it calls `ViewerApi::save` and says so.
                    on_toggle_mode: Some(Rc::new(move || {
                        let next = st_mode.mode.get_untracked().next();
                        st_mode.set_mode(next);
                    })),
                    on_open_link: Some(Rc::new(move |target: String| {
                        open_link(store, root, st_link.path.borrow().clone(), target);
                    })),
                    on_scroll: {
                        let (st, el) = (st.clone(), el.clone());
                        Some(Rc::new(move |line: f64| {
                            if !el.is_connected() {
                                return; // being removed, which scrolls to the top
                            }
                            remember_line(root, &st.path.borrow(), line);
                            st.spy.on_scroll(&st.outline.borrow(), line, None);
                            if st.scroll_sync.get() && st.mode.get_untracked() == MdMode::Split {
                                st.post(serde_json::json!({"type": "scroll-line", "line": line}));
                            }
                        }))
                    },
                    on_embed: {
                        let st = st.clone();
                        Some(Rc::new(move |t: String| {
                            let from = st.path.borrow().clone();
                            Box::pin(async move { embed_html(root, &from, &t, true).await })
                        }))
                    },
                    on_app: {
                        let st = Rc::downgrade(&st);
                        Some(Rc::new(move |what: String, args: serde_json::Value| {
                            let note = st.upgrade().map(|st| st.path.borrow().clone()).unwrap_or_default();
                            Box::pin(ask_app(store, root, note, what, args))
                        }))
                    },
                    on_paste_image: {
                        let st = st.clone();
                        Some(Rc::new(move |ext: String, bytes: js_sys::Uint8Array| {
                            let (note, st) = (st.path.borrow().clone(), st.clone());
                            Box::pin(async move {
                                let link = save_pasted_image(root, &note, &ext, &bytes).await;
                                let moved = parent_path(&st.path.borrow()) != parent_path(&note);
                                if !link.is_empty() && (st.destroyed.get() || moved) {
                                    toast_err("The note was closed or moved, so the saved picture was not linked in it");
                                    return String::new();
                                }
                                link
                            })
                        }))
                    },
                    on_query_links: Some(Rc::new(move |query: String| {
                        Box::pin(async move {
                            list_link_targets(root, &query).await.unwrap_or_default()
                        })
                    })),
                    on_comment: Some(Rc::new(move |anchor: serde_json::Value| {
                        if let Ok(anchor) = serde_json::from_value(anchor) {
                            store.draft_comment(anchor);
                        }
                    })),
                    on_open_comment: Some(Rc::new(move |id: String| store.open_comment(id))),
                    on_comment_places: Some(Rc::new(move |places: serde_json::Value| set_places(store, places))),
                    on_title_leave: {
                        let st = Rc::downgrade(&st);
                        Some(Rc::new(move |title: String| {
                            if let Some(st) = st.upgrade() {
                                spawn_local(st.name_after_title(title));
                            }
                        }))
                    },
                    on_command: {
                        let st = Rc::downgrade(&st);
                        Some(Rc::new(move |name: String, id: u32| {
                            if let Some(st) = st.upgrade() {
                                spawn_local(st.command(name, id));
                            }
                        }))
                    },
                    on_stage_html: {
                        let st_stage = st.clone();
                        Some(Rc::new(move |html: String| {
                            let st_inner = st_stage.clone();
                            Box::pin(async move {
                                let token = next_token();
                                if set_preview(&token, &html).await.is_ok() {
                                    if st_inner.destroyed.get() {
                                        drop_preview(&token);
                                        return String::new();
                                    }
                                    st_inner.live_tokens.borrow_mut().insert(token.clone());
                                    preview_url(&token, 0)
                                } else {
                                    String::new()
                                }
                            })
                        }))
                    },
                    on_stage_diagram: {
                        let st = st.clone();
                        Some(Rc::new(move |source: String, theme: String| {
                            let st = st.clone();
                            Box::pin(async move {
                                let url = crate::export::stage_diagram(source, theme).await;
                                if let Some(token) = url.split("__preview/").nth(1).and_then(|t| t.split('?').next()) {
                                    // Dropped with the editor if the widget does not release it.
                                    st.live_tokens.borrow_mut().insert(token.to_string());
                                }
                                url
                            })
                        }))
                    },
                    on_diagram: {
                        let st = st.clone();
                        Some(Rc::new(move |svg: String, x: f64, y: f64| {
                            crate::export::diagram_menu(root, &st.path.borrow(), svg, x, y);
                        }))
                    },
                    on_release_html: {
                        let st_rel = st.clone();
                        Some(Rc::new(move |url: String| {
                            if let Some(rest) = url.split("__preview/").nth(1) {
                                let raw_tok = rest.split('?').next().unwrap_or(rest);
                                let tok = js_sys::decode_uri_component(raw_tok)
                                    .map(String::from)
                                    .unwrap_or_else(|_| raw_tok.to_string());
                                st_rel.live_tokens.borrow_mut().remove(&tok);
                                drop_preview(&tok);
                            }
                        }))
                    },
                    ..Default::default()
                };

                let ed = match EditorHandle::mount(&el, cfg, cbs) {
                    Ok(ed) => ed,
                    Err(e) => {
                        (ctx.set_status)(format!("Editor failed to load: {e}"));
                        return;
                    }
                };
                *st.editor.borrow_mut() = Some(ed.clone());
                st.comments.set(store.comments.set_surface(editor_comments(&ed)));
                // A new page: what was typed while it was being made and loaded.
                if let Some(keys) = crate::typeahead::take(ctx.root, &st.path.borrow()) {
                    ed.focus();
                    ed.replay_keys(&keys);
                }
                if st.disk.editable() {
                    if let Some(area) = el.closest(".md-editor-wrap").ok().flatten() {
                        let me = Rc::downgrade(&st);
                        st.drop_target.set(Some(image_drop::register(area, Rc::new(move |paths, x, y| {
                            if let Some(me) = me.upgrade() {
                                me.take_images(paths, x, y);
                            }
                        }))));
                    }
                }
                // Back in the same mode at the same place: with the exact cursor. Else (the other
                // mode was scrolled meanwhile) at the line on top there.
                let line = recall_line(ctx.root, &st.path.borrow());
                match &ctx.saved_view {
                    Some(v) if v.get("top").and_then(|t| t.as_f64()) == line => ed.restore_view(v),
                    _ => {
                        if let Some(line) = line {
                            ed.set_cursor_line(line.ceil());
                            ed.scroll_to_line(line);
                        }
                    }
                }
                {
                    let (st, ed, root) = (st.clone(), ed.clone(), ctx.root);
                    (ctx.keep_view)(Rc::new(move || {
                        let mut v = ed.view_state()?;
                        v["top"] = serde_json::json!(recall_line(root, &st.path.borrow()));
                        Some(v)
                    }));
                }
                // Not awaited: text can be typed already, so the shell must know how to save it.
                spawn_local(st.clone().update_preview(true));
                let st_f = st.clone();
                crate::util::timeout(0, move || {
                    if !st_f.destroyed.get() {
                        if let Some(e) = st_f.editor.borrow().as_ref() {
                            e.focus();
                        }
                    }
                });

                let ed_find = ed.clone();
                let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> = Rc::new(move |_q, _fwd, _again| {
                    ed_find.open_search();
                    Box::pin(async move { FindCount::default() })
                });
                let clear: Rc<dyn Fn()> = Rc::new(|| {});
                let st_sv = st.clone();
                let save: Rc<dyn Fn() -> LocalFuture<Result<bool, String>>> = Rc::new(move || {
                    let me = st_sv.clone();
                    Box::pin(async move { me.save().await })
                });
                let st_ol = st.clone();
                let jump: Rc<dyn Fn(usize)> = Rc::new(move |idx| {
                    let hit = st_ol.outline.borrow().get(idx).cloned();
                    if let Some(hit) = hit {
                        if let Some(e) = st_ol.editor.borrow().as_ref() {
                            e.reveal_line(hit.line as u32 + 1);
                        }
                        if st_ol.mode.get_untracked() == MdMode::Split {
                            st_ol.post(serde_json::json!({"type": "scroll-heading", "target": hit.slug, "index": hit.index}));
                        }
                    }
                });
                let st_sp = st.clone();
                let set_path: Rc<dyn Fn(String)> = Rc::new(move |p| {
                    *st_sp.path.borrow_mut() = p.clone();
                    if let Some(e) = st_sp.editor.borrow().as_ref() {
                        e.set_base_url(&dir_url(st_sp.ctx.root, &p));
                        e.set_crumbs(&crumbs(store, st_sp.ctx.root, &p));
                        e.set_note(&p);
                    }
                    st_sp.post(serde_json::json!({"type": "base", "href": dir_url(st_sp.ctx.root, &p)}));
                });
                let ed_gt = ed.clone();
                let goto_line: Rc<dyn Fn(u32)> = Rc::new(move |line| ed_gt.reveal_line(line));
                let ed_page = ed.clone();
                let mut disk = editor_disk_api(&ctx, st.disk.clone(), st.path.clone(), st.original.clone(), ed);
                if let Some(reload) = disk.reload.take() {
                    // What was loaded may have become a page, or stopped being one.
                    let st = Rc::downgrade(&st);
                    disk.reload = Some(Rc::new(move || {
                        let (st, ed, loaded) = (st.clone(), ed_page.clone(), reload());
                        Box::pin(async move {
                            loaded.await?;
                            if let Some(st) = st.upgrade() {
                                let val = ed.get_value();
                                st.page.set(page::is_page(&val));
                                st.locked.set(page::parse_settings(&val).locked);
                                ed.set_page(st.page.get());
                            }
                            Ok(())
                        })
                    }));
                }
                if let Some(absorb) = disk.absorb.take() {
                    let st = st.clone();
                    disk.absorb = Some(Rc::new(move || {
                        let (st, merged) = (st.clone(), absorb());
                        Box::pin(async move {
                            let added = merged.await;
                            if added {
                                spawn_local(st.update_preview(false));
                            }
                            added
                        })
                    }));
                }
                (ctx.register)(ViewerApi {
                    can_edit: true,
                    find: Some(find),
                    clear_find: Some(clear),
                    focus_find: None,
                    save: Some(save),
                    jump_to_heading: Some(jump),
                    set_path: Some(set_path),
                    goto_line: Some(goto_line),
                    disk: Some(disk),
                });
            });
        });
    }

    {
        let cleanup = Local::new(st.clone());
        on_cleanup(move || cleanup.take().destroy());
    }

    let tool_buttons = MD_TOOLS
        .iter()
        .map(|t| {
            let st = st.clone();
            view! {
                {t.sep.then(|| view! { <span class="sep"></span> })}
                <button class="icon-btn" title=t.title aria-label=t.title inner_html=icon(t.icon, "")
                    on:click=move |_| {
                        if let Some(ed) = st.editor.borrow().as_ref() {
                            ed.format(t.cmd);
                        }
                    }></button>
            }
        })
        .collect_view();
    let on_wide = move |_| {
        let on = !wide.get_untracked();
        wide.set(on);
        set_md_wide(on);
    };

    let (st_live, st_split, st_raw, st_sync) = (st.clone(), st.clone(), st.clone(), st.clone());
    let on_sync = move |_| {
        let on = !sync_sig.get_untracked();
        sync_sig.set(on);
        storage_set("ndScrollSync", if on { "1" } else { "0" });
        st_sync.scroll_sync.set(on);
    };

    view! {
        <div
            class="split md-editor-wrap"
            class:wide=move || wide.get()
            class:mode-live=move || mode_sig.get() == MdMode::Live
            class:mode-raw=move || mode_sig.get() == MdMode::Raw
            class:mode-split=move || mode_sig.get() == MdMode::Split
            class:nd-locked=move || locked_sig.get()
            node_ref=wrap_ref
        >
            <div class="split-edit">
                <div class="edit-tools">
                    <div class="nd-mode-toggle" role="group" aria-label="Editor mode">
                        <button
                            class="nd-mode-btn"
                            class:active=move || mode_sig.get() == MdMode::Live
                            aria-pressed=move || (mode_sig.get() == MdMode::Live).to_string()
                            title="Write in the formatted note (Ctrl+E switches)"
                            on:click=move |_| st_live.set_mode(MdMode::Live)
                        >"Live"</button>
                        <button
                            class="nd-mode-btn"
                            class:active=move || mode_sig.get() == MdMode::Split
                            aria-pressed=move || (mode_sig.get() == MdMode::Split).to_string()
                            title="Markdown and result side by side (Ctrl+E switches)"
                            on:click=move |_| st_split.set_mode(MdMode::Split)
                        >"Split"</button>
                        <button
                            class="nd-mode-btn"
                            class:active=move || mode_sig.get() == MdMode::Raw
                            aria-pressed=move || (mode_sig.get() == MdMode::Raw).to_string()
                            title="Plain Markdown (Ctrl+E switches)"
                            on:click=move |_| st_raw.set_mode(MdMode::Raw)
                        >"Source"</button>
                    </div>
                    <span class="nd-md-fmt-bar" role="toolbar" aria-label="Formatting">
                        {tool_buttons}
                    </span>
                    <span class="grow"></span>
                    <button
                        class="icon-btn sync-btn"
                        class:active=move || sync_sig.get()
                        hidden=move || mode_sig.get() != MdMode::Split
                        title=move || if sync_sig.get() { "Scrolling moves both sides" } else { "Scroll both sides together" }
                        inner_html=SYNC_ICON
                        on:click=on_sync
                    ></button>
                    <button
                        class="icon-btn sync-btn"
                        class:active=move || wide.get()
                        aria-pressed=move || wide.get().to_string()
                        hidden=move || mode_sig.get() != MdMode::Live
                        title=move || wide_title(wide.get())
                        inner_html=icon("width", "")
                        on:click=on_wide
                    ></button>
                </div>
                <div class="editor nd-cm-host" node_ref=host_ref></div>
            </div>
            <div class="split-gutter" node_ref=gutter_ref
                on:pointerdown=move |e: web_sys::PointerEvent| {
                    if let (Some(w), Some(g)) = (wrap_ref.get_untracked(), gutter_ref.get_untracked()) {
                        drag_gutter(w.unchecked_ref(), g.unchecked_ref(), e);
                    }
                }></div>
            <div class="split-preview" node_ref=pv_ref></div>
            <HeadingMinimap spy=spy/>
        </div>
    }
}
