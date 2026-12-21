//! Split editor (source left, live preview right) shared by Markdown and HTML editing
//! (viewers.js `splitEditor`, `dragGutter`). OWNER: text-viewers agent.
//!
//! Markdown: one persistent preview frame updated by `html` postMessages (zero flash).
//! HTML: double-buffered frames loaded from `set_preview` (swapped once the new one has loaded).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::HeadingItem;
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, HtmlIFrameElement, HtmlTextAreaElement};

use super::text_util::{
    apply_tool, build_md_doc, clear_timeout, drop_preview, inject_into_html, insert_tab, line_height, listen_frame,
    markdown_css, on_load_once, post, render_md, set_preview, set_timeout, Debounce,
    FindWaiter, Local, MsgGuard, MD_TOOLS,
};
use super::common::{dir_url, frame, next_token, note_bridge_url, preview_url, TextareaFinder};
use super::disk::{Disk, DiskApi};
use super::markdown::theme_msg;
use super::text_util::NOT_UTF8;
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::util::{icon, storage_get, storage_set};

const SYNC_ICON: &str = r#"<svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m7 15 5 5 5-5"/><path d="m7 9 5-5 5 5"/></svg>"#;

struct Split {
    ctx: ViewerCtx,
    is_md: bool,
    token: String,
    path: RefCell<String>,
    ta: HtmlTextAreaElement,
    pv: HtmlElement,
    scroll_sync: Cell<bool>,
    destroyed: Cell<bool>,
    pf: RefCell<Option<HtmlIFrameElement>>,
    frame_ready: Cell<bool>,
    pending_html: RefCell<Option<String>>,
    suppress_ta: Cell<bool>,
    suppress_timer: Cell<Option<i32>>,
    render_seq: Cell<u64>,
    original: RefCell<String>,
    disk: Rc<Disk>,
    outline: RefCell<Vec<HeadingItem>>,
    refresh: Debounce,
    guard: RefCell<Option<MsgGuard>>,
    waiter: Rc<FindWaiter>,
}

impl Split {
    fn post(&self, msg: serde_json::Value) {
        if let Some(f) = self.pf.borrow().as_ref() {
            post(f, &self.token, msg);
        }
    }

    fn ratio_of_ta(&self) -> f64 {
        let max = (self.ta.scroll_height() - self.ta.client_height()).max(0) as f64;
        if max > 0.0 {
            self.ta.scroll_top() as f64 / max
        } else {
            0.0
        }
    }

    fn suppress_ta_scroll(self: &Rc<Self>) {
        self.suppress_ta.set(true);
        if let Some(h) = self.suppress_timer.take() {
            clear_timeout(h);
        }
        let me = self.clone();
        self.suppress_timer.set(Some(set_timeout(100, move || me.suppress_ta.set(false))));
    }

    fn on_input(self: &Rc<Self>) {
        (self.ctx.on_dirty)(self.ta.value() != *self.original.borrow());
        let me = self.clone();
        self.refresh.call(if self.is_md { 150 } else { 280 }, move || {
            spawn_local(update_preview(me, false));
        });
    }

    fn sync_post(&self) {
        if self.scroll_sync.get() {
            self.post(serde_json::json!({"type": "scroll-ratio", "ratio": self.ratio_of_ta()}));
        }
    }

    fn destroy(&self) {
        self.destroyed.set(true);
        self.refresh.cancel();
        if let Some(h) = self.suppress_timer.take() {
            clear_timeout(h);
        }
        if let Some(g) = self.guard.borrow_mut().take() {
            g.remove();
        }
        if !self.is_md {
            drop_preview(&self.token);
        }
    }
}

fn set_hidden_style(f: &HtmlIFrameElement, hidden: bool) {
    let st = f.unchecked_ref::<HtmlElement>().style();
    if hidden {
        let _ = st.set_property("position", "absolute");
        let _ = st.set_property("inset", "0");
        let _ = st.set_property("opacity", "0");
        let _ = st.set_property("pointer-events", "none");
    } else {
        for p in ["opacity", "pointer-events", "position", "inset"] {
            let _ = st.remove_property(p);
        }
    }
}

/// viewers.js `updatePreview`.
async fn update_preview(s: Rc<Split>, force_init: bool) {
    if s.destroyed.get() {
        return;
    }
    let seq = s.render_seq.get() + 1;
    s.render_seq.set(seq);
    let src = s.ta.value();
    let base = dir_url(s.ctx.root, &s.path.borrow());

    if s.is_md {
        let r = match render_md(&src).await {
            Ok(r) => r,
            Err(e) => {
                (s.ctx.set_status)(format!("Preview failed: {e}"));
                return;
            }
        };
        if s.destroyed.get() || seq != s.render_seq.get() {
            return;
        }
        (s.ctx.on_stats)(r.stats);
        (s.ctx.on_outline)(r.outline.clone());
        *s.outline.borrow_mut() = r.outline;
        let body = r.html;
        let missing = s.pf.borrow().is_none();
        if missing || force_init {
            let css = markdown_css().await.unwrap_or_default();
            if s.destroyed.get() || seq != s.render_seq.get() {
                return;
            }
            s.frame_ready.set(false);
            let theme = s.ctx.theme.get_untracked();
            let doc = build_md_doc(&body, &css, &theme, &base, &s.token);
            let pf = frame(None, Some(&doc));
            {
                let me = s.clone();
                on_load_once(&pf, move || {
                    me.frame_ready.set(true);
                    let t = me.ctx.theme.get_untracked();
                    let v = me.ctx.preview_vars.get_untracked();
                    me.post(theme_msg(&t, v));
                    let pending = me.pending_html.borrow_mut().take();
                    if let Some(html) = pending {
                        let ratio = me.scroll_sync.get().then(|| me.ratio_of_ta());
                        me.post(serde_json::json!({"type": "html", "html": html, "scrollRatio": ratio}));
                    } else {
                        me.sync_post();
                    }
                });
            }
            s.pv.replace_children_with_node_1(&pf);
            *s.pf.borrow_mut() = Some(pf);
        } else if !s.frame_ready.get() {
            *s.pending_html.borrow_mut() = Some(body);
        } else {
            let ratio = s.scroll_sync.get().then(|| s.ratio_of_ta());
            s.post(serde_json::json!({"type": "html", "html": body, "scrollRatio": ratio}));
        }
        return;
    }

    // HTML: double-buffered preview.
    let staged = inject_into_html(&src, &base, &s.token, &note_bridge_url());
    if let Err(e) = set_preview(&s.token, &staged).await {
        (s.ctx.set_status)(format!("Preview failed: {e}"));
        return;
    }
    if s.destroyed.get() || seq != s.render_seq.get() {
        return;
    }
    let nf = frame(Some(&preview_url(&s.token, seq)), None);
    if s.pf.borrow().is_none() {
        s.pv.replace_children_with_node_1(&nf);
        *s.pf.borrow_mut() = Some(nf);
        return;
    }
    set_hidden_style(&nf, true);
    let _ = s.pv.append_child(&nf);
    let me = s.clone();
    let nf2 = nf.clone();
    on_load_once(&nf, move || {
        if me.destroyed.get() || seq != me.render_seq.get() {
            nf2.remove();
            return;
        }
        let old = me.pf.borrow_mut().replace(nf2.clone());
        set_hidden_style(&nf2, false);
        me.sync_post();
        if let Some(old) = old {
            old.remove();
        }
    });
}

/// viewers.js `dragGutter`: drag the divider between source and preview (20–80 %).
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
pub fn SplitEditor(ctx: ViewerCtx, is_md: bool) -> impl IntoView {
    let wrap = NodeRef::<html::Div>::new();
    let ta_ref = NodeRef::<html::Textarea>::new();
    let pv_ref = NodeRef::<html::Div>::new();
    let gutter_ref = NodeRef::<html::Div>::new();
    let slot: Rc<RefCell<Option<Rc<Split>>>> = Rc::new(RefCell::new(None));
    let sync_sig = RwSignal::new(storage_get("ndScrollSync").as_deref() != Some("0"));
    let tools: &'static [super::text_util::Tool] = if is_md { MD_TOOLS } else { &[] };

    // Theme / preview colours (markdown only).
    {
        let slot = slot.clone();
        Effect::new(move |_| {
            let theme = ctx.theme.get();
            let vars = ctx.preview_vars.get();
            if !is_md {
                return;
            }
            if let Some(s) = slot.borrow().as_ref() {
                s.post(theme_msg(&theme, vars));
            }
        });
    }

    // Build the Split once the textarea exists, then load the file.
    {
        let slot = slot.clone();
        let ctx = ctx.clone();
        ta_ref.on_load(move |ta| {
            let ta: HtmlTextAreaElement = ta.unchecked_into();
            let Some(pv) = pv_ref.get_untracked() else { return };
            let pv: HtmlElement = pv.unchecked_into();
            let _ = pv.style().set_property("position", "relative");
            let split = Rc::new(Split {
                ctx: ctx.clone(),
                is_md,
                token: next_token(),
                path: RefCell::new(ctx.path.clone()),
                ta: ta.clone(),
                pv,
                scroll_sync: Cell::new(sync_sig.get_untracked()),
                destroyed: Cell::new(false),
                pf: RefCell::new(None),
                frame_ready: Cell::new(false),
                pending_html: RefCell::new(None),
                suppress_ta: Cell::new(false),
                suppress_timer: Cell::new(None),
                render_seq: Cell::new(0),
                original: RefCell::new(String::new()),
                // This editor is a plain text box without co-editing, so nobody's save is "shared".
                disk: Disk::new(ctx.root, String::new(), false),
                outline: RefCell::new(Vec::new()),
                refresh: Debounce::default(),
                guard: RefCell::new(None),
                waiter: Rc::new(FindWaiter::default()),
            });
            *slot.borrow_mut() = Some(split.clone());
            let _ = ta.set_attribute("readonly", "");

            // Messages from the preview frame (scroll sync, find counts).
            let g = {
                let s2 = split.clone();
                let s3 = split.clone();
                listen_frame(
                    move || s2.pf.borrow().clone(),
                    split.token.clone(),
                    move |m| match m.kind.as_str() {
                        "scroll" if s3.scroll_sync.get() => {
                            s3.suppress_ta_scroll();
                            let max = (s3.ta.scroll_height() - s3.ta.client_height()).max(0) as f64;
                            s3.ta.set_scroll_top((m.ratio * max) as i32);
                        }
                        "find-count" => {
                            let c = FindCount { current: m.current, total: m.total };
                            (s3.ctx.on_find_count)(c);
                        }
                        _ => {}
                    },
                )
            };
            *split.guard.borrow_mut() = Some(g);

            spawn_local(async move {
                let path = split.path.borrow().clone();
                let text = match split.disk.read_text(&path).await {
                    Ok(t) => t,
                    Err(e) => {
                        (ctx.set_status)(format!("Cannot open: {e}"));
                        return;
                    }
                };
                if is_md {
                    let _ = markdown_css().await;
                }
                if split.destroyed.get() {
                    return;
                }
                split.ta.set_value(&text);
                *split.original.borrow_mut() = text;
                if split.disk.editable() {
                    let _ = split.ta.remove_attribute("readonly");
                } else {
                    let _ = split.ta.set_attribute("readonly", "");
                    (ctx.set_status)(NOT_UTF8.into());
                }
                update_preview(split.clone(), true).await;
                if split.destroyed.get() {
                    return;
                }
                let sp = split.clone();
                set_timeout(0, move || {
                    if !sp.destroyed.get() {
                        let _ = sp.ta.focus();
                    }
                });
                (ctx.register)(make_api(split));
            });
        });
    }

    {
        let cleanup = Local::new(slot.clone());
        on_cleanup(move || {
            if let Some(s) = cleanup.take().borrow().as_ref() {
                s.destroy();
            }
        });
    }

    let with = {
        let slot = slot.clone();
        move |f: &dyn Fn(&Rc<Split>)| {
            let s = slot.borrow().clone();
            if let Some(s) = s {
                f(&s);
            }
        }
    };
    let w_input = with.clone();
    let w_key = with.clone();
    let w_scroll = with.clone();

    let tool_buttons = tools
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let w = with.clone();
            view! {
                <button class="icon-btn" title=t.title inner_html=icon(t.icon, "")
                    on:click=move |_| w(&|s| apply_tool(&s.ta, &MD_TOOLS[i]))></button>
            }
        })
        .collect_view();

    let w_sync = with.clone();
    let on_sync = move |_| {
        let on = !sync_sig.get_untracked();
        sync_sig.set(on);
        storage_set("ndScrollSync", if on { "1" } else { "0" });
        w_sync(&|s| {
            s.scroll_sync.set(on);
            if on {
                s.sync_post();
            }
        });
    };

    view! {
        <div class="split" node_ref=wrap>
            <div class="split-edit">
                <div class="edit-tools">
                    {tool_buttons}
                    <span class="grow"></span>
                    <button class="icon-btn sync-btn" class:active=move || sync_sig.get() title="Sync scroll"
                        inner_html=SYNC_ICON on:click=on_sync></button>
                </div>
                <textarea class="editor" spellcheck="false" node_ref=ta_ref
                    on:input=move |_| w_input(&|s| s.on_input())
                    on:keydown=move |e: web_sys::KeyboardEvent| {
                        let tools = tools;
                        w_key(&|s| {
                            if e.key() == "Tab" {
                                e.prevent_default();
                                insert_tab(&s.ta);
                            } else if (e.ctrl_key() || e.meta_key()) && !e.shift_key() {
                                let k = e.key().to_lowercase();
                                if let Some(t) = tools.iter().find(|t| t.key == Some(k.as_str())) {
                                    e.prevent_default();
                                    e.stop_propagation();
                                    apply_tool(&s.ta, t);
                                }
                            }
                        });
                    }
                    on:scroll=move |_| w_scroll(&|s| {
                        if s.scroll_sync.get() && !s.suppress_ta.get() {
                            s.post(serde_json::json!({"type": "scroll-ratio", "ratio": s.ratio_of_ta()}));
                        }
                    })></textarea>
            </div>
            <div class="split-gutter" node_ref=gutter_ref
                on:pointerdown=move |e: web_sys::PointerEvent| {
                    if let (Some(w), Some(g)) = (wrap.get_untracked(), gutter_ref.get_untracked()) {
                        drag_gutter(w.unchecked_ref(), g.unchecked_ref(), e);
                    }
                }></div>
            <div class="split-preview" node_ref=pv_ref></div>
        </div>
    }
}

fn make_api(s: Rc<Split>) -> ViewerApi {
    let finder = TextareaFinder::new(s.ta.clone());

    let (s1, f1) = (s.clone(), finder.clone());
    let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> = Rc::new(move |q, fwd, again| {
        let c = f1.find(&q, fwd, again);
        (s1.ctx.on_find_count)(c);
        Box::pin(async move { c })
    });
    let (s2, f2) = (s.clone(), finder);
    let clear: Rc<dyn Fn()> = Rc::new(move || {
        let c = f2.clear();
        (s2.ctx.on_find_count)(c);
    });

    let s3 = s.clone();
    let save: Rc<dyn Fn() -> LocalFuture<Result<bool, String>>> = Rc::new(move || {
        let s = s3.clone();
        Box::pin(async move {
            if !s.disk.editable() {
                return Ok(false);
            }
            let _turn = s.disk.turn().await;
            let content = s.ta.value();
            let path = s.path.borrow().clone();
            s.disk.write_text(&path, &content).await?;
            *s.original.borrow_mut() = content;
            (s.ctx.on_dirty)(s.ta.value() != *s.original.borrow());
            Ok(true)
        })
    });

    let jump: Option<Rc<dyn Fn(usize)>> = if s.is_md {
        let s4 = s.clone();
        Some(Rc::new(move |idx| {
            let hit = s4.outline.borrow().get(idx).cloned();
            if let Some(hit) = hit {
                let lh = line_height(&s4.ta, 22.0);
                s4.suppress_ta_scroll();
                s4.ta.set_scroll_top((hit.line as f64 * lh - 24.0).max(0.0) as i32);
                s4.post(serde_json::json!({"type": "scroll-heading", "target": hit.slug, "index": hit.index}));
            }
        }))
    } else {
        None
    };

    let s5 = s.clone();
    let set_path: Rc<dyn Fn(String)> = Rc::new(move |p| {
        *s5.path.borrow_mut() = p.clone();
        s5.post(serde_json::json!({"type": "base", "href": dir_url(s5.ctx.root, &p)}));
    });

    let _ = &s.waiter;
    let (s6, s7, s8) = (s.clone(), s.clone(), s.clone());
    let disk = DiskApi::text(
        s.ctx.root,
        s.disk.clone(),
        Rc::new(move || s6.path.borrow().clone()),
        Rc::new(move || s7.ta.value()),
        Rc::new(move |text| {
            s8.ta.set_value(&text);
            *s8.original.borrow_mut() = text;
            s8.on_input();
            (s8.ctx.on_dirty)(false);
        }),
    );
    ViewerApi {
        can_edit: true,
        find: Some(find),
        clear_find: Some(clear),
        save: Some(save),
        jump_to_heading: jump,
        set_path: Some(set_path),
        goto_line: None,
        disk: Some(disk),
    }
}
