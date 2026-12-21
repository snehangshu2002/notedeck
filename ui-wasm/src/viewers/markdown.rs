//! Markdown viewer (viewers.js `markdownView`) and editor entry point. OWNER: text-viewers agent.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{EmbedContent, HeadingItem};
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, HtmlIFrameElement};

use super::disk::Disk;
use super::text::editor_disk_api;
use super::common::{dir_url, frame, next_token, preview_url};
use super::editor_bridge::{EditorCallbacks, ensure_editor_loaded, EditorConfig, EditorHandle};
use super::text_util::{
    build_md_doc, drop_preview, listen_frame, markdown_css, on_load_once, post, read_text, render_md,
    set_preview, set_timeout, word_stats, Debounce, FindWaiter, Local, MsgGuard, MD_TOOLS, NOT_UTF8,
};
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::tauri::{list_link_targets, resolve_embed, resolve_link};
use crate::util::{file_url, icon, storage_get, storage_set};

/// Message `type: "theme"` with the app theme and the custom-theme preview colours.
pub fn theme_msg(theme: &str, vars: Option<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({ "type": "theme", "theme": theme, "vars": vars })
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

    {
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
            spawn_local(async move {
                let loaded = async {
                    let text = read_text(ctx.root, &path.borrow().clone()).await?;
                    let css = markdown_css().await?;
                    let r = render_md(&text).await?;
                    Ok::<_, String>((css, r))
                }
                .await;
                if destroyed.get() {
                    return;
                }
                let (css, r) = match loaded {
                    Ok(v) => v,
                    Err(e) => {
                        (ctx.set_status)(format!("Cannot open: {e}"));
                        return;
                    }
                };
                (ctx.on_stats)(r.stats);
                (ctx.on_outline)(r.outline.clone());
                *outline.borrow_mut() = r.outline;

                let theme = ctx.theme.get_untracked();
                let base = dir_url(ctx.root, &path.borrow());
                let doc = build_md_doc(&r.html, &css, &theme, &base, &token);
                let f = frame(None, Some(&doc));
                {
                    let (f2, token, ctx2) = (f.clone(), token.clone(), ctx.clone());
                    on_load_once(&f, move || {
                        let t = ctx2.theme.get_untracked();
                        let v = ctx2.preview_vars.get_untracked();
                        post(&f2, &token, theme_msg(&t, v));
                    });
                }
                let _ = el.append_child(&f);
                *pf.borrow_mut() = Some(f);

                // Messages from the frame: only from this frame's window, with our token.
                let g = {
                    let pf = pf.clone();
                    let (on_count, waiter) = (ctx.on_find_count.clone(), waiter.clone());
                    listen_frame(
                        move || pf.borrow().clone(),
                        token.clone(),
                        move |m| {
                            if m.kind == "find-count" {
                                let c = FindCount { current: m.current, total: m.total };
                                on_count(c);
                                waiter.deliver(c);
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
                    ViewerApi {
                        can_edit: true,
                        find: Some(find),
                        clear_find: Some(clear),
                        save: None,
                        jump_to_heading: Some(jump),
                        set_path: Some(set_path),
                        goto_line: None,
                    disk: None,
                    }
                };
                (ctx.register)(api);
            });
        });
    }

    {
        let (destroyed, guard, pf) = (destroyed.clone(), guard.clone(), pf.clone());
        let cleanup = Local::new((destroyed, guard, pf));
        on_cleanup(move || {
            let (destroyed, guard, pf) = cleanup.take();
            destroyed.set(true);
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

    view! { <div class="nd-host" style="display: contents" node_ref=host></div> }
}

const SYNC_ICON: &str = r#"<svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m7 15 5 5 5-5"/><path d="m7 9 5-5 5 5"/></svg>"#;

fn parse_page_fragment(frag: Option<&str>) -> Option<u32> {
    let f = frag?;
    for part in f.split('&') {
        if let Some(rest) = part.trim().strip_prefix("page=") {
            if let Ok(n) = rest.parse::<u32>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// Extract unique `![[target]]` / `![[target#fragment]]` embeds outside fenced code blocks.
fn extract_embeds(src: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut in_fence = false;
    for line in src.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut rest = line;
        while let Some(start) = rest.find("![[") {
            let after = &rest[start + 3..];
            let Some(end) = after.find("]]") else { break };
            let raw = after[..end].split('|').next().unwrap_or("").trim();
            if !raw.is_empty() {
                let (target, frag) = match raw.split_once('#') {
                    Some((t, f)) => (t.trim().to_string(), Some(f.trim().to_string()).filter(|s| !s.is_empty())),
                    None => (raw.to_string(), None),
                };
                if !target.is_empty() && seen.insert((target.clone(), frag.clone())) {
                    out.push((target, frag));
                }
            }
            rest = &after[end + 2..];
        }
    }
    out
}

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
    pf: RefCell<Option<HtmlIFrameElement>>,
    frame_ready: Cell<bool>,
    pending_html: RefCell<Option<String>>,
    outline: RefCell<Vec<HeadingItem>>,
    render_seq: Cell<u64>,
    stats_seq: Cell<u64>,
    destroyed: Cell<bool>,
    scroll_sync: Cell<bool>,
    mode: RwSignal<MdMode>,
    preview_debounce: Debounce,
    stats_debounce: Debounce,
    autosave_debounce: Debounce,
    guard: RefCell<Option<MsgGuard>>,
    live_tokens: RefCell<HashSet<String>>,
    embeds: RwSignal<Vec<EmbedContent>>,
    embed_seq: Cell<u64>,
}

impl MdEd {
    fn post(&self, msg: serde_json::Value) {
        if let Some(f) = self.pf.borrow().as_ref() {
            post(f, &self.token, msg);
        }
    }

    fn refresh_stats(self: &Rc<Self>, text: String) {
        let seq = self.stats_seq.get() + 1;
        self.stats_seq.set(seq);
        let me = self.clone();
        spawn_local(async move {
            if let Ok(s) = word_stats(&text, true).await {
                if seq == me.stats_seq.get() && !me.destroyed.get() {
                    (me.ctx.on_stats)(s);
                }
            }
        });
    }

    fn refresh_embeds(self: &Rc<Self>, text: String) {
        let items = extract_embeds(&text);
        if items.is_empty() {
            self.embeds.set(Vec::new());
            return;
        }
        let seq = self.embed_seq.get() + 1;
        self.embed_seq.set(seq);
        let me = self.clone();
        spawn_local(async move {
            let mut resolved = Vec::new();
            for (target, frag) in items.into_iter().take(12) {
                if let Ok(ec) = resolve_embed(me.ctx.root, &target, frag.as_deref()).await {
                    resolved.push(ec);
                }
            }
            if seq == me.embed_seq.get() && !me.destroyed.get() {
                me.embeds.set(resolved);
            }
        });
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

        if self.mode.get_untracked() != MdMode::Split {
            return;
        }
        let Some(pv) = self.pv.borrow().clone() else { return };
        let base = dir_url(self.ctx.root, &self.path.borrow());
        let body = r.html;
        let missing = self.pf.borrow().is_none();
        if missing || force_init {
            let css = markdown_css().await.unwrap_or_default();
            if self.destroyed.get() || seq != self.render_seq.get() {
                return;
            }
            self.frame_ready.set(false);
            let theme = self.ctx.theme.get_untracked();
            let doc = build_md_doc(&body, &css, &theme, &base, &self.token);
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

    fn set_mode(self: &Rc<Self>, m: MdMode) {
        self.mode.set(m);
        storage_set("ndMdMode", m.as_str());
        if let Some(ed) = self.editor.borrow().as_ref() {
            ed.set_mode(m.cm_mode());
        }
        if m == MdMode::Split {
            let me = self.clone();
            spawn_local(async move {
                me.update_preview(false).await;
            });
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
        Ok(true)
    }

    fn apply_md_tool(self: &Rc<Self>, idx: usize) {
        let Some(ed) = self.editor.borrow().clone() else { return };
        let Some(t) = MD_TOOLS.get(idx) else { return };
        let sel = ed.get_selection_text();
        let insert = if let Some((a, b, ph)) = t.wrap {
            let body = if sel.is_empty() { ph } else { sel.as_str() };
            format!("{a}{body}{b}")
        } else if let Some(line) = t.line {
            format!("{line}{sel}")
        } else {
            return;
        };
        ed.replace_selection(&insert);
        ed.focus();
    }

    fn destroy(&self) {
        self.destroyed.set(true);
        self.preview_debounce.cancel();
        self.stats_debounce.cancel();
        self.autosave_debounce.cancel();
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

fn drag_gutter(wrap: &HtmlElement, g: &HtmlElement, e: web_sys::PointerEvent) {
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

#[component]
pub fn MarkdownEditor(ctx: ViewerCtx) -> impl IntoView {
    let wrap_ref = NodeRef::<html::Div>::new();
    let host_ref = NodeRef::<html::Div>::new();
    let pv_ref = NodeRef::<html::Div>::new();
    let gutter_ref = NodeRef::<html::Div>::new();
    let mode_sig = RwSignal::new(MdMode::from_storage());
    let sync_sig = RwSignal::new(storage_get("ndScrollSync").as_deref() != Some("0"));

    let st = Rc::new(MdEd {
        ctx: ctx.clone(),
        token: next_token(),
        path: Rc::new(RefCell::new(ctx.path.clone())),
        original: Rc::new(RefCell::new(String::new())),
        disk: Disk::new(ctx.root, String::new(), ctx.remote),
        editor: RefCell::new(None),
        pv: RefCell::new(None),
        pf: RefCell::new(None),
        frame_ready: Cell::new(false),
        pending_html: RefCell::new(None),
        outline: RefCell::new(Vec::new()),
        render_seq: Cell::new(0),
        stats_seq: Cell::new(0),
        destroyed: Cell::new(false),
        scroll_sync: Cell::new(sync_sig.get_untracked()),
        mode: mode_sig,
        preview_debounce: Debounce::default(),
        stats_debounce: Debounce::default(),
        autosave_debounce: Debounce::default(),
        guard: RefCell::new(None),
        live_tokens: RefCell::new(HashSet::new()),
        embeds: RwSignal::new(Vec::new()),
        embed_seq: Cell::new(0),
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
                        }
                    },
                )
            };
            *st.guard.borrow_mut() = Some(g);

            spawn_local(async move {
                let p = st.path.borrow().clone();
                let text = match st.disk.read_text(&p).await {
                    Ok(t) => t,
                    Err(e) => {
                        (ctx.set_status)(format!("Cannot open: {e}"));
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

                let cfg = EditorConfig {
                    value: text.clone(),
                    mode: st.mode.get_untracked().cm_mode().into(),
                    lang: Some("md".into()),
                    line_numbers: false,
                    wrap: true,
                    read_only: !st.disk.editable(),
                    theme: ctx.theme.get_untracked(),
                    collab: (ctx.remote && st.disk.editable()).then(|| (ctx.root, p.clone())),
                };
                if !st.disk.editable() {
                    (ctx.set_status)(NOT_UTF8.into());
                }

                let st_chg = st.clone();
                let st_save = st.clone();
                let st_mode = st.clone();
                let st_link = st.clone();
                let open_file = ctx.open_file.clone();
                let root = ctx.root;
                let cbs = EditorCallbacks {
                    on_change: Some(Rc::new(move |value: String| {
                        let dirty = value != *st_chg.original.borrow();
                        (st_chg.ctx.on_dirty)(dirty);
                        let me_s = st_chg.clone();
                        let v_stats = value.clone();
                        st_chg.stats_debounce.call(160, move || me_s.refresh_stats(v_stats));
                        let me_p = st_chg.clone();
                        let v_emb = value.clone();
                        st_chg.preview_debounce.call(180, move || {
                            me_p.refresh_embeds(v_emb);
                            spawn_local(me_p.update_preview(false));
                        });
                        if st_chg.ctx.autosave && dirty {
                            let me_a = st_chg.clone();
                            st_chg.autosave_debounce.call(900, move || {
                                spawn_local(async move {
                                    let _ = me_a.save().await;
                                });
                            });
                        }
                    })),
                    on_save: Some(Rc::new(move || {
                        let me = st_save.clone();
                        spawn_local(async move {
                            if me.clone().save().await.is_err() {
                                (me.ctx.request_save)();
                            }
                        });
                    })),
                    on_toggle_mode: Some(Rc::new(move || {
                        let next = st_mode.mode.get_untracked().next();
                        st_mode.set_mode(next);
                    })),
                    on_open_link: Some(Rc::new(move |target: String| {
                        let from = st_link.path.borrow().clone();
                        let open_file = open_file.clone();
                        let set_status = st_link.ctx.set_status.clone();
                        spawn_local(async move {
                            match resolve_link(root, &from, &target).await {
                                Ok(Some(resolved)) => {
                                    let page = parse_page_fragment(resolved.fragment.as_deref());
                                    open_file(resolved.path, page);
                                }
                                Ok(None) => set_status(format!("Link not found: {target}")),
                                Err(e) => set_status(format!("Cannot resolve link: {e}")),
                            }
                        });
                    })),
                    on_query_links: Some(Rc::new(move |query: String| {
                        Box::pin(async move {
                            list_link_targets(root, &query).await.unwrap_or_default()
                        })
                    })),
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
                st.refresh_embeds(text);
                st.clone().update_preview(true).await;
                if st.destroyed.get() {
                    return;
                }
                let st_f = st.clone();
                set_timeout(0, move || {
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
                            e.reveal_line((hit.line as u32).max(1));
                        }
                        if st_ol.mode.get_untracked() == MdMode::Split {
                            st_ol.post(serde_json::json!({"type": "scroll-heading", "target": hit.slug, "index": hit.index}));
                        }
                    }
                });
                let st_sp = st.clone();
                let set_path: Rc<dyn Fn(String)> = Rc::new(move |p| {
                    *st_sp.path.borrow_mut() = p.clone();
                    st_sp.post(serde_json::json!({"type": "base", "href": dir_url(st_sp.ctx.root, &p)}));
                });
                let ed_gt = ed.clone();
                let goto_line: Rc<dyn Fn(u32)> = Rc::new(move |line| ed_gt.reveal_line(line));
                (ctx.register)(ViewerApi {
                    can_edit: true,
                    find: Some(find),
                    clear_find: Some(clear),
                    save: Some(save),
                    jump_to_heading: Some(jump),
                    set_path: Some(set_path),
                    goto_line: Some(goto_line),
                    disk: Some(editor_disk_api(&ctx, st.disk.clone(), st.path.clone(), st.original.clone(), ed)),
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
        .enumerate()
        .map(|(i, t)| {
            let st = st.clone();
            view! {
                <button class="icon-btn" title=t.title inner_html=icon(t.icon, "")
                    on:click=move |_| st.apply_md_tool(i)></button>
            }
        })
        .collect_view();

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
            class:mode-live=move || mode_sig.get() == MdMode::Live
            class:mode-raw=move || mode_sig.get() == MdMode::Raw
            class:mode-split=move || mode_sig.get() == MdMode::Split
            node_ref=wrap_ref
        >
            <div class="split-edit">
                <div class="edit-tools">
                    <div class="nd-mode-toggle" role="tablist" aria-label="Editor mode">
                        <button
                            class="nd-mode-btn"
                            class:active=move || mode_sig.get() == MdMode::Live
                            title="Live Preview (Ctrl+E)"
                            on:click=move |_| st_live.set_mode(MdMode::Live)
                        >"Live"</button>
                        <button
                            class="nd-mode-btn"
                            class:active=move || mode_sig.get() == MdMode::Split
                            title="Split Preview (Ctrl+E)"
                            on:click=move |_| st_split.set_mode(MdMode::Split)
                        >"Split"</button>
                        <button
                            class="nd-mode-btn"
                            class:active=move || mode_sig.get() == MdMode::Raw
                            title="Source (Ctrl+E)"
                            on:click=move |_| st_raw.set_mode(MdMode::Raw)
                        >"Source"</button>
                    </div>
                    <span class="nd-md-fmt-bar" hidden=move || mode_sig.get() != MdMode::Split>
                        <span class="sep"></span>
                        {tool_buttons}
                    </span>
                    <span class="grow"></span>
                    <button
                        class="icon-btn sync-btn"
                        class:active=move || sync_sig.get()
                        hidden=move || mode_sig.get() != MdMode::Split
                        title="Sync scroll"
                        inner_html=SYNC_ICON
                        on:click=on_sync
                    ></button>
                </div>
                <div class="editor nd-cm-host" node_ref=host_ref></div>
                {
                    let embeds = st.embeds;
                    let root = ctx.root;
                    let open_file_sv: StoredValue<Rc<dyn Fn(String, Option<u32>)>, LocalStorage> =
                        StoredValue::new_local(ctx.open_file.clone());
                    move || {
                        let list = embeds.get();
                        if list.is_empty() {
                            return None;
                        }
                        Some(view! {
                            <div class="nd-embeds-strip">
                                {list.into_iter().map(|ec| {
                                    let tgt = ec.target.clone();
                                    let hdr = match &ec.fragment {
                                        Some(f) if !f.is_empty() => format!("{}#{f}", ec.target),
                                        _ => ec.target.clone(),
                                    };
                                    let body = match ec.kind.as_str() {
                                        "sheet" => {
                                            let h = ec.html.unwrap_or_default();
                                            view! { <div class="nd-embed-table" inner_html=h></div> }.into_any()
                                        }
                                        "latex" => {
                                            let l = ec.latex.unwrap_or_default();
                                            view! { <pre class="nd-embed-latex">{l}</pre> }.into_any()
                                        }
                                        "pdf" => {
                                            let p = ec.page.map(|n| n.max(1) as u32);
                                            let pl = ec.page.map(|n| format!("Page {n}")).unwrap_or_else(|| "Open PDF".into());
                                            let q = ec.annot_quote.unwrap_or_default();
                                            let c = ec.annot_comment.unwrap_or_default();
                                            view! {
                                                <button class="nd-embed-pdf" on:click=move |_| {
                                                    let t = tgt.clone();
                                                    open_file_sv.with_value(|f| f(t, p));
                                                }>
                                                    <strong>{pl}</strong>
                                                    {(!q.is_empty()).then(|| view! { <span class="notes-annot-quote">{q}</span> })}
                                                    {(!c.is_empty()).then(|| view! { <span class="muted small">{c}</span> })}
                                                </button>
                                            }.into_any()
                                        }
                                        "html" => {
                                            let ip = ec.iframe_path.unwrap_or_else(|| ec.target.clone());
                                            let src = file_url(root, &ip, "");
                                            view! {
                                                <iframe class="nd-embed-frame" sandbox="allow-scripts" referrerpolicy="no-referrer" src=src></iframe>
                                            }.into_any()
                                        }
                                        _ => {
                                            let err = ec.error.unwrap_or_else(|| "Embed target not found".into());
                                            view! { <div class="muted small">{err}</div> }.into_any()
                                        }
                                    };
                                    view! {
                                        <div class="nd-embed-card">
                                            <div class="nd-embed-head">
                                                <span class="fdb-badge">{ec.kind}</span>
                                                <span class="nd-embed-title">{hdr}</span>
                                            </div>
                                            {body}
                                        </div>
                                    }
                                }).collect_view()}
                            </div>
                        })
                    }
                }
            </div>
            <div class="split-gutter" node_ref=gutter_ref
                on:pointerdown=move |e: web_sys::PointerEvent| {
                    if let (Some(w), Some(g)) = (wrap_ref.get_untracked(), gutter_ref.get_untracked()) {
                        drag_gutter(w.unchecked_ref(), g.unchecked_ref(), e);
                    }
                }></div>
            <div class="split-preview" node_ref=pv_ref></div>
        </div>
    }
}
