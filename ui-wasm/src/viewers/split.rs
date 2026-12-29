//! HTML editor: the source next to the page it makes. OWNER: text-viewers agent.
//!
//! The page is staged in Rust (`set_preview`) and shown in a sandboxed frame, like `HtmlView`.
//! A new version loads behind the old one and replaces it when ready, so typing doesn't flicker.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement, HtmlIFrameElement};

use super::common::{dir_url, frame, next_token, note_bridge_url, preview_url, show_load_error};
use super::disk::Disk;
use super::editor_bridge::{ensure_editor_loaded, EditorCallbacks, EditorConfig, EditorHandle};
use super::markdown::{drag_gutter, SYNC_ICON};
use super::text_util::{
    drop_preview, inject_into_html, listen_frame, on_load_once, post, set_preview, typing_delay, word_stats,
    Local, MsgGuard, NOT_UTF8,
};
use super::text::editor_disk_api;
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::util::{storage_get, storage_set};

struct Split {
    ctx: ViewerCtx,
    token: String,
    path: Rc<RefCell<String>>,
    original: Rc<RefCell<String>>,
    disk: Rc<Disk>,
    editor: RefCell<Option<EditorHandle>>,
    pv: RefCell<Option<HtmlElement>>,
    pf: RefCell<Option<HtmlIFrameElement>>,
    guard: RefCell<Option<MsgGuard>>,
    render_seq: Cell<u64>,
    destroyed: Cell<bool>,
    scroll_sync: Cell<bool>,
    refresh: crate::util::Timer,
    /// The number of lines of the text and when it was counted, for scrolling along.
    lines: Cell<Option<(usize, f64)>>,
}

impl Split {
    fn text(&self) -> String {
        self.editor.borrow().as_ref().map(|e| e.get_value()).unwrap_or_default()
    }

    /// Counting copies the whole text, too much to do at every scroll event: a count is used
    /// until the next key press, and for a second at most (the file may be reloaded).
    fn line_count(&self) -> usize {
        let now = js_sys::Date::now();
        if let Some((n, at)) = self.lines.get() {
            if now - at < 1000.0 {
                return n;
            }
        }
        let n = self.text().lines().count();
        self.lines.set(Some((n, now)));
        n
    }

    /// Scroll the page as far as the source is scrolled.
    fn sync_post(&self) {
        let (Some(ed), Some(f)) = (self.editor.borrow().clone(), self.pf.borrow().clone()) else { return };
        if self.scroll_sync.get() {
            let lines = self.line_count().max(2) as f64;
            let ratio = ((ed.get_top_line() - 1.0) / (lines - 1.0)).clamp(0.0, 1.0);
            post(&f, &self.token, serde_json::json!({"type": "scroll-ratio", "ratio": ratio}));
        }
    }

    async fn save(self: Rc<Self>) -> Result<bool, String> {
        if !self.disk.editable() {
            return Ok(false);
        }
        let _turn = self.disk.turn().await;
        // Closed while waiting: there is no text to save.
        let Some(ed) = self.editor.borrow().clone() else { return Ok(false) };
        let content = ed.get_value();
        let path = self.path.borrow().clone();
        self.disk.write_text(&path, &content).await?;
        *self.original.borrow_mut() = content;
        (self.ctx.on_dirty)(self.text() != *self.original.borrow());
        Ok(true)
    }

    fn on_change(self: &Rc<Self>, value: String) {
        (self.ctx.on_dirty)(value != *self.original.borrow()); // the shell autosaves
        self.lines.set(None);
        let me = self.clone();
        self.refresh.set(typing_delay(value.len(), 250), move || spawn_local(me.update_preview()));
    }

    async fn update_preview(self: Rc<Self>) {
        if self.destroyed.get() {
            return;
        }
        let seq = self.render_seq.get() + 1;
        self.render_seq.set(seq);
        let src = self.text();
        if let Ok(s) = word_stats(&src, false).await {
            if !self.destroyed.get() {
                (self.ctx.on_stats)(s);
            }
        }
        let base = dir_url(self.ctx.root, &self.path.borrow());
        let staged = inject_into_html(&src, &base, &self.token, &note_bridge_url());
        if let Err(e) = set_preview(&self.token, &staged).await {
            (self.ctx.set_status)(format!("Preview failed: {e}"));
            return;
        }
        if self.destroyed.get() || seq != self.render_seq.get() {
            return;
        }
        let Some(pv) = self.pv.borrow().clone() else { return };
        let nf = frame(Some(&preview_url(&self.token, seq)), None);
        if self.pf.borrow().is_none() {
            pv.replace_children_with_node_1(&nf);
            *self.pf.borrow_mut() = Some(nf);
            return;
        }
        let _ = nf.class_list().add_1("loading-behind");
        let _ = pv.append_child(&nf);
        let (me, nf2) = (self.clone(), nf.clone());
        on_load_once(&nf, move || {
            if me.destroyed.get() || seq != me.render_seq.get() {
                nf2.remove();
                return;
            }
            let old = me.pf.borrow_mut().replace(nf2.clone());
            let _ = nf2.class_list().remove_1("loading-behind");
            me.sync_post();
            if let Some(old) = old {
                old.remove();
            }
        });
    }

    fn destroy(&self) {
        self.destroyed.set(true);
        self.refresh.clear();
        if let Some(g) = self.guard.borrow_mut().take() {
            g.remove();
        }
        if let Some(ed) = self.editor.borrow_mut().take() {
            ed.destroy();
        }
        drop_preview(&self.token);
    }
}

#[component]
pub fn SplitEditor(ctx: ViewerCtx) -> impl IntoView {
    let wrap = NodeRef::<html::Div>::new();
    let host = NodeRef::<html::Div>::new();
    let pv_ref = NodeRef::<html::Div>::new();
    let gutter_ref = NodeRef::<html::Div>::new();
    let sync_sig = RwSignal::new(storage_get("ndScrollSync").as_deref() != Some("0"));
    let st = Rc::new(Split {
        ctx: ctx.clone(),
        token: next_token(),
        path: Rc::new(RefCell::new(ctx.path.clone())),
        original: Rc::default(),
        disk: Disk::new(ctx.root, String::new(), ctx.remote),
        editor: RefCell::default(),
        lines: Cell::new(None),
        pv: RefCell::default(),
        pf: RefCell::default(),
        guard: RefCell::default(),
        render_seq: Cell::new(0),
        destroyed: Cell::new(false),
        scroll_sync: Cell::new(sync_sig.get_untracked()),
        refresh: crate::util::Timer::default(),
    });

    {
        let st = st.clone();
        Effect::new(move |_| {
            let theme = ctx.theme.get();
            if let Some(ed) = st.editor.borrow().as_ref() {
                ed.set_theme(&theme);
            }
        });
    }
    {
        let st = st.clone();
        host.on_load(move |el| {
            let el: Element = el.unchecked_into();
            *st.pv.borrow_mut() = pv_ref.get_untracked().map(|p| p.unchecked_into());
            spawn_local(mount(st, el));
        });
    }
    {
        let cleanup = Local::new(st.clone());
        on_cleanup(move || cleanup.take().destroy());
    }

    let on_sync = move |_| {
        let on = !sync_sig.get_untracked();
        sync_sig.set(on);
        storage_set("ndScrollSync", if on { "1" } else { "0" });
        st.scroll_sync.set(on);
        st.sync_post();
    };

    view! {
        <div class="split html-split" node_ref=wrap>
            <div class="split-edit">
                <div class="edit-tools">
                    <span class="muted small">"HTML source"</span>
                    <span class="grow"></span>
                    <button class="icon-btn sync-btn" class:active=move || sync_sig.get()
                        title=move || if sync_sig.get() { "Scrolling moves both sides" } else { "Scroll both sides together" }
                        inner_html=SYNC_ICON on:click=on_sync></button>
                </div>
                <div class="editor nd-cm-host" node_ref=host></div>
            </div>
            <div class="split-gutter" title="Drag to resize" node_ref=gutter_ref
                on:pointerdown=move |e: web_sys::PointerEvent| {
                    if let (Some(w), Some(g)) = (wrap.get_untracked(), gutter_ref.get_untracked()) {
                        drag_gutter(w.unchecked_ref(), g.unchecked_ref(), e);
                    }
                }></div>
            <div class="split-preview" node_ref=pv_ref></div>
        </div>
    }
}

async fn mount(st: Rc<Split>, el: Element) {
    // Fetched while the file is read; awaited below.
    spawn_local(async {
        let _ = ensure_editor_loaded(false).await;
    });
    let ctx = st.ctx.clone();
    let path = st.path.borrow().clone();
    let loaded = async {
        let text = st.disk.read_text(&path).await?;
        ensure_editor_loaded(false).await?;
        Ok::<_, String>(text)
    }
    .await;
    if st.destroyed.get() {
        return;
    }
    let text = match loaded {
        Ok(t) => t,
        Err(e) => {
            show_load_error(&el, &e);
            return;
        }
    };
    *st.original.borrow_mut() = text.clone();
    let cfg = EditorConfig {
        value: text,
        mode: "code".into(),
        lang: Some("html".into()),
        line_numbers: true,
        wrap: true,
        read_only: !st.disk.editable(),
        theme: ctx.theme.get_untracked(),
        page: false,
        collab: (ctx.remote && st.disk.editable()).then(|| (ctx.root, path.clone())),
        ..Default::default()
    };
    if !st.disk.editable() {
        (ctx.set_status)(NOT_UTF8.into());
    }
    let (s1, s3) = (st.clone(), st.clone());
    let cbs = EditorCallbacks {
        on_change: Some(Rc::new(move |v| s1.on_change(v))),
        on_scroll: Some(Rc::new(move |_| s3.sync_post())),
        ..Default::default()
    };
    let ed = match EditorHandle::mount(&el, cfg, cbs) {
        Ok(ed) => ed,
        Err(e) => {
            show_load_error(&el, &format!("Editor failed to load: {e}"));
            return;
        }
    };
    *st.editor.borrow_mut() = Some(ed.clone());
    ctx.track_editor(&ed);

    let (s1, s2) = (st.clone(), st.clone());
    *st.guard.borrow_mut() = Some(listen_frame(
        move || s1.pf.borrow().clone(),
        st.token.clone(),
        move |m| {
            if m.kind == "scroll" && s2.scroll_sync.get() {
                if let Some(ed) = s2.editor.borrow().as_ref() {
                    let lines = s2.line_count().max(1) as f64;
                    ed.scroll_to_line(1.0 + m.ratio * (lines - 1.0));
                }
            }
        },
    ));
    spawn_local(st.clone().update_preview());
    {
        let ed = ed.clone();
        crate::util::timeout(0, move || ed.focus());
    }

    let (e1, e2, s3, s4) = (ed.clone(), ed, st.clone(), st.clone());
    let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> = Rc::new(move |_, _, _| {
        e1.open_search();
        Box::pin(async { FindCount::default() })
    });
    let save: Rc<dyn Fn() -> LocalFuture<Result<bool, String>>> = Rc::new(move || Box::pin(s3.clone().save()));
    let set_path: Rc<dyn Fn(String)> = Rc::new(move |p| {
        *s4.path.borrow_mut() = p;
        spawn_local(s4.clone().update_preview());
    });
    let disk = editor_disk_api(&ctx, st.disk.clone(), st.path.clone(), st.original.clone(), e2.clone());
    (ctx.register)(ViewerApi {
        can_edit: true,
        find: Some(find),
        clear_find: Some(Rc::new(|| {})),
        focus_find: None,
        save: Some(save),
        jump_to_heading: None,
        set_path: Some(set_path),
        goto_line: Some(Rc::new(move |line| e2.reveal_line(line))),
        disk: Some(disk),
    });
}
