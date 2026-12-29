//! LaTeX files: a source editor with the compiled PDF beside it, and a read-only view of the PDF.
//! OWNER: pdf-latex agent.
//!
//! Compilation runs in Rust (`latex_compile`) on a private copy of the buffer, so the PDF updates
//! without saving. A file that is part of a bigger document shows that document.
//!
//! Files: `latex_doc.rs` (which document, its PDF, compiling), `latex_bar.rs` (project bar,
//! contents panel), `latex_ui.rs` (toast, confirm, status chip, problems panel), `latex_keys.rs`
//! (snippets, `\ref`/`\input` under the pointer), `latex_find.rs` (the word clicked in the PDF),
//! `pdf.rs` (PDF pane).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use leptos::html;
use leptos::leptos_dom::helpers::{set_timeout_with_handle, TimeoutHandle};
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{SourceLoc, TextFile};
use serde_json::json;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use super::disk::{Disk, DiskApi};
use super::editor_bridge::{ensure_editor_loaded, EditorCallbacks, EditorConfig, EditorDiag, EditorHandle};
use super::latex_bar::{EditActions, Layout, OutlinePanel, OutsideNotice, TexBar};
use super::latex_doc::Doc;
use super::latex_find::{locate, Place};
use super::latex_keys::{target_at, LATEX_TOOLS};
use super::latex_ui::{Diag, ProblemsPanel};
use super::pdf::{pdf_api, PdfSurface};
use super::text_util::NOT_UTF8;
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::tauri::{invoke, refresh_latex_tables};
use crate::util::{sleep, storage_get, storage_set, toast};

/// ms after the last keystroke before a quick compile.
const QUICK_DELAY: u64 = 900;
/// Below this width the source and the PDF don't fit side by side.
const MIN_SPLIT_WIDTH: f64 = 560.0;
const SPLIT_KEY: &str = "ndTexSplit";
const LAYOUT_KEY: &str = "ndTexLayout";
const DEFAULT_SPLIT: f64 = 50.0;
/// ms a plain click in the PDF waits: a second press (double-click to select a word) cancels it.
const CLICK_WAIT: f64 = 250.0;
/// Pixels the pointer may move during a click.
const CLICK_SLOP: i32 = 4;

thread_local! {
    /// Where to put the cursor in a file that is being opened: `open_file` only takes a line.
    static PENDING: RefCell<Option<(String, Place)>> = const { RefCell::new(None) };
}

#[wasm_bindgen(module = "/src/viewers/latex_glue.js")]
extern "C" {
    #[wasm_bindgen(js_name = observeWidth)]
    fn observe_width(el: &web_sys::Element, cb: &Closure<dyn FnMut(f64)>) -> js_sys::Function;
    #[wasm_bindgen(js_name = lineAtPoint)]
    fn line_at_point(x: f64, y: f64) -> JsValue;
    #[wasm_bindgen(js_name = lineAtCaret)]
    fn line_at_caret() -> JsValue;
}

/// What the `[line text, column]` pair of latex_glue.js points to.
fn target_of(v: JsValue) -> Option<(&'static str, String)> {
    if v.is_null() || v.is_undefined() {
        return None;
    }
    let a = js_sys::Array::from(&v);
    target_at(&a.get(0).as_string()?, a.get(1).as_f64()? as usize)
}

fn request_frame(f: impl FnOnce() + 'static) {
    let cb = Closure::once_into_js(f);
    if let Some(w) = web_sys::window() {
        let _ = w.request_animation_frame(cb.unchecked_ref());
    }
}

/// SyncTeX: from the text clicked in the PDF to its place in the source (listeners on `host`, in
/// the capture phase). Ctrl+click always works; a plain click on text does when `beside()`, that is
/// with the source next to the PDF. Text selected there (by dragging or a double-click) also shows its
/// place, but `on_place` is told with `false` to leave the focus and the selection alone, so that
/// Ctrl+C copies it. `text_of` gives the text of a file that is being edited.
/// Returns the function that removes the listeners.
fn wire_inverse_search(
    host: &web_sys::Element,
    doc: Rc<Doc>,
    beside: Rc<dyn Fn() -> bool>,
    text_of: Rc<dyn Fn(&str) -> Option<String>>,
    on_place: Rc<dyn Fn(String, Place, bool)>,
) -> Box<dyn FnOnce()> {
    const EVENTS: [&str; 2] = ["pointerdown", "click"];
    // Raised by every press, which drops a jump that is still waiting.
    let turn = Rc::new(Cell::new(0u32));
    let turn_off = turn.clone();
    let down = Cell::new((0, 0));
    let host_in = host.clone();
    let cb = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        if e.type_() == "pointerdown" {
            down.set((e.client_x(), e.client_y()));
            turn.set(turn.get() + 1);
            return;
        }
        let ctrl = e.ctrl_key() || e.meta_key();
        let Some(target) = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        let (mut cx, mut cy) = (e.client_x() as f64, e.client_y() as f64);
        let (mut target, mut selecting) = (target, false);
        if !ctrl {
            let moved = (e.client_x() - down.get().0).abs().max((e.client_y() - down.get().1).abs()) > CLICK_SLOP;
            let control = target.closest("a, button, input, select, textarea, .annotationLayer").ok().flatten().is_some();
            if !beside() || control || e.button() != 0 || e.shift_key() || e.alt_key() {
                return;
            }
            if let Some(start) = selection_start(&host_in) {
                (target, cx, cy) = start;
                selecting = true;
            } else if moved || e.detail() > 1 {
                return;
            }
        }
        let Some(job) = doc.job() else { return };
        let words = doc.pdf.text_at(cx, cy, &target);
        if words.is_none() && !ctrl {
            return;
        }
        let Some((page, x, y)) = doc.pdf.inverse_at(cx, cy, &target) else { return };
        if ctrl {
            e.prevent_default();
            e.stop_propagation();
        }
        let until = js_sys::Date::now() + if ctrl || selecting { 0.0 } else { CLICK_WAIT };
        turn.set(turn.get() + 1);
        let (turn, my) = (turn.clone(), turn.get());
        let (on_place, text_of, root) = (on_place.clone(), text_of.clone(), doc.ctx.root);
        spawn_local(async move {
            let loc = match invoke::<_, Option<SourceLoc>>("latex_inverse", &json!({ "root": root, "job": job, "page": page, "x": x, "y": y })).await {
                Ok(Some(loc)) => loc,
                Ok(None) => {
                    if ctrl {
                        toast("No source line found there", "info");
                    }
                    return;
                }
                Err(err) => return toast(&err, "error"),
            };
            let mut place = Place::line(loc.line);
            if let Some((before, after)) = words {
                let text = match text_of(&loc.path) {
                    Some(t) => Some(t),
                    None => invoke::<_, TextFile>("read_text", &json!({ "root": root, "path": loc.path })).await.ok().map(|f| f.text),
                };
                if let Some(p) = text.and_then(|t| locate(&t, loc.line, &before, &after)) {
                    place = p;
                }
            }
            let rest = until - js_sys::Date::now();
            if rest > 0.0 {
                sleep(rest as u64).await;
            }
            if turn.get() == my {
                on_place(loc.path, place, !selecting);
            }
        });
    });
    for ev in EVENTS {
        let _ = host.add_event_listener_with_callback_and_bool(ev, cb.as_ref().unchecked_ref(), true);
    }
    let host = host.clone();
    Box::new(move || {
        turn_off.set(turn_off.get() + 1);
        for ev in EVENTS {
            let _ = host.remove_event_listener_with_callback_and_bool(ev, cb.as_ref().unchecked_ref(), true);
        }
    })
}

/// Where the text selected in `host` begins: its element and a point on its first character.
fn selection_start(host: &web_sys::Element) -> Option<(web_sys::Element, f64, f64)> {
    let sel = web_sys::window()?.get_selection().ok()??;
    if sel.is_collapsed() || sel.range_count() == 0 || String::from(sel.to_string()).trim().is_empty() {
        return None;
    }
    let range = sel.get_range_at(0).ok()?;
    let node = range.start_container().ok()?;
    let el = node.dyn_ref::<web_sys::Element>().cloned().or_else(|| node.parent_element())?;
    if !host.contains(Some(&el)) {
        return None;
    }
    let rects = range.get_client_rects()?;
    let r = (0..rects.length()).filter_map(|i| rects.item(i)).find(|r| r.width() > 0.0 && r.height() > 0.0)?;
    Some((el, r.left() + 1.0, r.top() + r.height() / 2.0))
}

/// Open a file of the project in the editor with the cursor on `place`.
fn open_at(ctx: &ViewerCtx, path: String, place: Place) {
    PENDING.with(|p| *p.borrow_mut() = Some((path.clone(), place)));
    (ctx.open_file)(path, Some(place.line));
}

// ------------------------------------------------------------------ view mode

/// Read-only compiled view of a `.tex` file.
#[component]
pub fn LatexView(ctx: ViewerCtx) -> impl IntoView {
    let doc = Doc::new(&ctx);
    let mut api = pdf_api(&doc.pdf);
    api.can_edit = true;
    {
        let doc = doc.clone();
        api.set_path = Some(Rc::new(move |p| *doc.path.borrow_mut() = p));
    }
    (ctx.register)(api);

    let off: Rc<RefCell<Option<Box<dyn FnOnce()>>>> = Rc::default();
    let preview_ref = NodeRef::<html::Div>::new();
    {
        let (doc, off) = (doc.clone(), off.clone());
        preview_ref.on_load(move |el| {
            let ctx = doc.ctx.clone();
            let open = Rc::new(move |path, place, _| open_at(&ctx, path, place));
            *off.borrow_mut() = Some(wire_inverse_search(&el, doc.clone(), Rc::new(|| false), Rc::new(|_| None), open));
        });
    }
    spawn_local(doc.clone().open());
    let held = StoredValue::new_local((doc.clone(), off));
    on_cleanup(move || {
        held.with_value(|(d, off)| {
            if let Some(f) = off.borrow_mut().take() {
                f();
            }
            d.destroy();
        })
    });

    let on_pick: Rc<dyn Fn(Diag)> = {
        let doc = doc.clone();
        Rc::new(move |d: Diag| {
            if d.line.is_some() {
                (doc.ctx.open_file)(d.path.clone().unwrap_or_else(|| doc.path()), d.line);
            }
        })
    };
    let go: Rc<dyn Fn(String, u32)> = {
        let doc = doc.clone();
        Rc::new(move |path, line| doc.show_line(path, line))
    };
    view! {
        <div class="tex-wrap">
            <TexBar doc=doc.clone() edit=None on_pick=on_pick.clone()/>
            <div class="tex-body">
                <OutlinePanel doc=doc.clone() cursor=RwSignal::new(0) go=go/>
                <div class="tex-view">
                    <OutsideNotice doc=doc.clone()/>
                    <div class="tex-view-pdf" node_ref=preview_ref>
                        <PdfSurface handle=doc.pdf.clone() compact=true/>
                    </div>
                    <ProblemsPanel state=doc.problems on_pick=on_pick/>
                </div>
            </div>
        </div>
    }
}

// ------------------------------------------------------------------ edit mode

struct Ed {
    ctx: ViewerCtx,
    doc: Rc<Doc>,
    /// The file as it was last read or saved.
    original: RefCell<String>,
    disk: Rc<Disk>,
    host_ref: NodeRef<html::Div>,
    preview_ref: NodeRef<html::Div>,
    body_ref: NodeRef<html::Div>,
    editor: RefCell<Option<EditorHandle>>,
    timer: RefCell<Option<TimeoutHandle>>,
    destroyed: Cell<bool>,
    cleanup: RefCell<Vec<Box<dyn FnOnce()>>>,
    wrap_on: RwSignal<bool>,
    layout: RwSignal<Layout>,
    narrow: RwSignal<bool>,
    /// Width of the source pane in percent.
    split: RwSignal<f64>,
    cursor: RwSignal<u32>,
    error: RwSignal<Option<String>>,
}

impl Ed {
    fn editor(&self) -> Option<EditorHandle> {
        self.editor.borrow().clone()
    }

    fn set_wrap(&self, on: bool) {
        self.wrap_on.set(on);
        storage_set("ndTexWrap", if on { "1" } else { "0" });
        if let Some(ed) = self.editor() {
            ed.set_wrap(on);
        }
    }

    fn set_layout(&self, l: Layout) {
        self.layout.set(l);
        storage_set(LAYOUT_KEY, l.name());
        if l != Layout::Pdf {
            if let Some(ed) = self.editor() {
                ed.focus();
            }
        }
    }

    /// The layout on screen: a narrow pane shows the source instead of both.
    fn shown_layout(&self) -> Layout {
        match self.layout.get() {
            Layout::Split if self.narrow.get() => Layout::Source,
            l => l,
        }
    }

    fn goto_line(&self, line: u32) {
        let line = line.max(1);
        let pending = PENDING.with(|p| p.borrow_mut().take());
        let place = pending.filter(|(p, at)| *p == self.doc.path() && at.line == line).map(|(_, at)| at);
        self.goto_place(place.unwrap_or(Place::line(line)));
    }

    /// Show a place in the middle of the editor, with the cursor on it.
    fn goto_place(&self, at: Place) {
        self.show_place(at, true);
    }

    /// `goto_place`; without `focus` the keyboard and the selected text stay where they are.
    fn show_place(&self, at: Place, focus: bool) {
        let hidden = self.layout.get_untracked() == Layout::Pdf;
        if hidden {
            self.set_layout(Layout::Split);
        }
        if let Some(ed) = self.editor() {
            self.cursor.set(at.line);
            let show = move || {
                ed.reveal_place(at.line, at.col, at.len);
                if focus {
                    ed.focus();
                }
            };
            // An editor that is not on screen can't scroll.
            if hidden {
                request_frame(show);
            } else {
                show();
            }
        }
    }

    /// Open a place of the project in the editor.
    fn goto(&self, path: &str, line: Option<u32>) {
        if path != self.doc.path() {
            if self.layout.get_untracked() == Layout::Pdf {
                self.set_layout(Layout::Split);
            }
            (self.ctx.open_file)(path.to_string(), line);
        } else if let Some(l) = line {
            self.goto_line(l);
        }
    }

    // --- editing

    fn apply_tool(&self, idx: usize) {
        let Some(ed) = self.editor() else { return };
        let Some(t) = LATEX_TOOLS.get(idx) else { return };
        let sel = ed.get_selection_text();
        let body = if sel.is_empty() { t.ph } else { sel.as_str() };
        let lead = if t.block { "\n" } else { "" };
        ed.replace_selection(&format!("{lead}{}{body}{}", t.before, t.after));
        ed.focus();
    }

    fn on_change(self: &Rc<Self>, value: &str) {
        (self.ctx.on_dirty)(value != *self.original.borrow());
        self.clear_timer();
        // The PDF doesn't show a file outside the document: nothing to update.
        if !self.doc.included() || self.doc.main().is_none() && self.doc.project.with_untracked(|p| p.is_some()) {
            return;
        }
        self.doc.edited();
        let doc = self.doc.clone();
        let t = set_timeout_with_handle(move || spawn_local(doc.compile(false)), Duration::from_millis(QUICK_DELAY)).ok();
        *self.timer.borrow_mut() = t;
    }

    fn clear_timer(&self) {
        if let Some(t) = self.timer.borrow_mut().take() {
            t.clear();
        }
    }

    fn compile_now(&self) {
        self.clear_timer();
        spawn_local(self.doc.clone().compile(true));
    }

    fn refresh_tables(self: &Rc<Self>) {
        let me = self.clone();
        spawn_local(async move {
            // The tables are refreshed in the file, which then replaces the editor's text.
            if me.clone().save().await.is_err() {
                (me.ctx.request_save)();
                return;
            }
            let _turn = me.disk.turn().await;
            let path = me.doc.path();
            match refresh_latex_tables(me.ctx.root, &path).await {
                Ok(res) if res.updated_count > 0 => {
                    me.disk.accept(res.version);
                    if let Some(ed) = me.editor() {
                        ed.set_value(&res.content, true);
                    }
                    *me.original.borrow_mut() = res.content;
                    (me.ctx.on_dirty)(false);
                    toast(&format!("Updated {} linked table{}", res.updated_count, if res.updated_count == 1 { "" } else { "s" }), "info");
                    me.compile_now();
                }
                Ok(_) => toast("This file has no linked tables (% notedeck:table)", "info"),
                Err(e) => toast(&format!("Can't update the tables: {e}"), "error"),
            }
        });
    }

    fn sync_to_pdf(&self) {
        if self.shown_layout_untracked() == Layout::Source {
            self.set_layout(if self.narrow.get_untracked() { Layout::Pdf } else { Layout::Split });
        }
        let line = self.editor().map_or(1, |e| e.get_cursor_line());
        self.doc.show_line(self.doc.path(), line);
    }

    fn shown_layout_untracked(&self) -> Layout {
        untrack(|| self.shown_layout())
    }

    /// Open what a `\ref`, `\cite`, `\input`… points to.
    fn follow(self: &Rc<Self>, target: (&'static str, String)) {
        let me = self.clone();
        spawn_local(async move {
            if let Some(l) = me.doc.find_target(target.0, &target.1).await {
                me.goto(&l.path, Some(l.line));
            }
        });
    }

    fn follow_cursor(self: &Rc<Self>) {
        match target_of(line_at_caret()) {
            Some(t) => self.follow(t),
            None => toast("Put the cursor in an \\input, \\ref or \\cite first", "info"),
        }
    }

    fn show_diagnostics(&self, all: &[Diag]) {
        let Some(ed) = self.editor() else { return };
        let cur = self.doc.path();
        let own: Vec<EditorDiag> = all
            .iter()
            .filter(|d| d.path.as_ref().is_some_and(|p| *p == cur))
            .filter_map(|d| Some(EditorDiag { line: Some(d.line?), severity: d.severity.clone(), message: d.message.clone() }))
            .collect();
        ed.set_diagnostics(&own);
    }

    async fn save(self: Rc<Self>) -> Result<bool, String> {
        if !self.disk.editable() {
            return Ok(false);
        }
        let turn = self.disk.turn().await;
        let ed = self.editor().ok_or("editor is closed")?;
        let content = ed.get_value();
        self.disk.write_text(&self.doc.path(), &content).await?;
        drop(turn);
        *self.original.borrow_mut() = content.clone();
        (self.ctx.on_dirty)(ed.get_value() != content);
        self.clear_timer();
        // Compiles only if the preview hasn't already settled this text.
        spawn_local(self.doc.clone().open());
        Ok(true)
    }

    // --- lifecycle

    /// Load the text and mount the editor. The PDF doesn't wait for it.
    async fn load(self: Rc<Self>) {
        let text = match ensure_editor_loaded(false).await {
            Ok(()) => self.disk.read_text(&self.doc.path()).await,
            Err(e) => Err(format!("The editor failed to load: {e}")),
        };
        if self.destroyed.get() {
            return;
        }
        let mounted = text.and_then(|t| {
            let host = self.host_ref.get_untracked().ok_or("The editor failed to load")?;
            self.mount(host.unchecked_ref(), t)
        });
        if let Err(e) = mounted {
            self.error.set(Some(e));
            (self.ctx.register)(ViewerApi::default());
        }
    }

    fn mount(self: &Rc<Self>, host: &web_sys::Element, text: String) -> Result<(), String> {
        *self.original.borrow_mut() = text.clone();
        let cfg = EditorConfig {
            value: text,
            mode: "latex".into(),
            lang: Some("tex".into()),
            line_numbers: true,
            wrap: self.wrap_on.get_untracked(),
            read_only: !self.disk.editable(),
            theme: self.ctx.theme.get_untracked(),
            page: false,
            collab: (self.ctx.remote && self.disk.editable()).then(|| (self.ctx.root, self.doc.path())),
            ..Default::default()
        };
        let (me_chg, me_save, me_line) = (self.clone(), self.clone(), self.clone());
        let cbs = EditorCallbacks {
            on_change: Some(Rc::new(move |val: String| me_chg.on_change(&val))),
            on_save: Some(Rc::new(move || {
                let me = me_save.clone();
                spawn_local(async move {
                    if me.clone().save().await.is_err() {
                        (me.ctx.request_save)(); // shows the error, or asks about a conflict
                    }
                });
            })),
            on_line_click: Some(Rc::new(move |line: u32| me_line.doc.show_line(me_line.doc.path(), line))),
            ..Default::default()
        };
        let ed = EditorHandle::mount(host, cfg, cbs).map_err(|e| format!("The editor failed to load: {e}"))?;
        *self.editor.borrow_mut() = Some(ed.clone());
        self.ctx.track_editor(&ed);
        // Problems of a build that was ready before the text.
        self.show_diagnostics(&self.doc.problems.all());
        if self.layout.get_untracked() != Layout::Pdf {
            ed.focus();
        }
        self.register(&ed);
        Ok(())
    }

    fn wire(self: &Rc<Self>) {
        if let Some(preview) = self.preview_ref.get_untracked() {
            let (me, me_layout, me_text) = (self.clone(), self.clone(), self.clone());
            let off = wire_inverse_search(
                &preview,
                self.doc.clone(),
                Rc::new(move || me_layout.shown_layout_untracked() == Layout::Split),
                Rc::new(move |p| me_text.editor().filter(|_| p == me_text.doc.path()).map(|e| e.get_value())),
                Rc::new(move |path, place, focus| {
                    if path == me.doc.path() {
                        me.show_place(place, focus);
                    } else if !focus {
                        // Opening another file would drop the selection.
                        (me.ctx.set_status)(format!("This text is in {path}: Ctrl+click it to go there"));
                    } else {
                        open_at(&me.ctx, path, place);
                    }
                }),
            );
            self.cleanup.borrow_mut().push(off);
        }
        if let Some(body) = self.body_ref.get_untracked() {
            let narrow = self.narrow;
            let cb = Closure::<dyn FnMut(f64)>::new(move |w: f64| {
                let n = w < MIN_SPLIT_WIDTH;
                if narrow.try_get_untracked().is_some_and(|old| old != n) {
                    narrow.set(n);
                }
            });
            let stop = observe_width(&body, &cb);
            self.cleanup.borrow_mut().push(Box::new(move || {
                let _ = stop.call0(&JsValue::NULL);
                drop(cb);
            }));
        }
    }

    fn register(self: &Rc<Self>, ed: &EditorHandle) {
        let ed_find = ed.clone();
        let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> = Rc::new(move |_q, _fwd, _again| {
            ed_find.open_search();
            Box::pin(async move { FindCount::default() })
        });
        let clear: Rc<dyn Fn()> = Rc::new(|| {});
        let me = self.clone();
        let save: Rc<dyn Fn() -> LocalFuture<Result<bool, String>>> = Rc::new(move || {
            let me = me.clone();
            Box::pin(async move { me.save().await })
        });
        let me = self.clone();
        let goto: Rc<dyn Fn(u32)> = Rc::new(move |l| me.goto_line(l));
        let me = self.clone();
        let set_path: Rc<dyn Fn(String)> = Rc::new(move |p| *me.doc.path.borrow_mut() = p);
        let me = self.clone();
        crate::daily::editor_mounted(self.ctx.root, Rc::new(move || me.doc.path()), self.disk.clone(), ed.clone());
        let (me1, me2, ed_get, ed_set) = (self.clone(), self.clone(), ed.clone(), ed.clone());
        let disk = DiskApi::text(
            self.ctx.root,
            self.disk.clone(),
            Rc::new(move || me1.doc.path()),
            Rc::new(move || ed_get.get_value()),
            Rc::new(move |text| {
                let text = text.replace("\r\n", "\n"); // the editor counts in \n
                *me2.original.borrow_mut() = text.clone();
                ed_set.set_value(&text, true);
                (me2.ctx.on_dirty)(false);
                spawn_local(me2.doc.clone().open());
            }),
        );
        if !self.disk.editable() {
            (self.ctx.set_status)(NOT_UTF8.into());
        }
        (self.ctx.register)(ViewerApi {
            can_edit: true,
            find: Some(find),
            clear_find: Some(clear),
            focus_find: None,
            save: Some(save),
            set_path: Some(set_path),
            goto_line: Some(goto),
            jump_to_heading: None,
            disk: Some(disk),
        });
    }

    fn on_key(self: &Rc<Self>, e: &web_sys::KeyboardEvent) {
        let modk = e.ctrl_key() || e.meta_key();
        let k = e.key().to_lowercase();
        let in_source = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|t| t.closest(".cm-content").ok().flatten().is_some());
        let tool = LATEX_TOOLS.iter().position(|t| t.key.is_some_and(|c| k.len() == 1 && k.starts_with(c)));
        if modk && k == "enter" {
            self.compile_now();
        } else if modk && e.alt_key() {
            match e.code().as_str() {
                "Digit1" => self.set_layout(Layout::Source),
                "Digit2" => self.set_layout(Layout::Split),
                "Digit3" => self.set_layout(Layout::Pdf),
                "KeyO" => self.doc.toggle_outline(),
                _ => return,
            }
        } else if modk && !e.shift_key() && k == "j" {
            self.sync_to_pdf();
        } else if k == "f12" && in_source {
            self.follow_cursor();
        } else if let (true, false, true, Some(i)) = (modk, e.shift_key(), in_source, tool) {
            self.apply_tool(i);
        } else {
            return;
        }
        e.prevent_default();
        e.stop_propagation();
    }

    fn destroy(&self) {
        self.destroyed.set(true);
        self.clear_timer();
        for f in self.cleanup.borrow_mut().drain(..) {
            f();
        }
        if let Some(ed) = self.editor.borrow_mut().take() {
            ed.destroy();
        }
        self.doc.destroy();
    }
}

/// Source editor with live PDF preview.
#[component]
pub fn LatexEditor(ctx: ViewerCtx) -> impl IntoView {
    let doc = Doc::new(&ctx);
    let stored_split = storage_get(SPLIT_KEY).and_then(|s| s.parse::<f64>().ok()).filter(|p| (20.0..=80.0).contains(p));
    let ed = Rc::new(Ed {
        doc: doc.clone(),
        ctx: ctx.clone(),
        original: RefCell::new(String::new()),
        disk: Disk::new(ctx.root, String::new(), ctx.remote),
        host_ref: NodeRef::new(),
        preview_ref: NodeRef::new(),
        body_ref: NodeRef::new(),
        editor: RefCell::new(None),
        timer: RefCell::new(None),
        destroyed: Cell::new(false),
        cleanup: RefCell::new(Vec::new()),
        // Paragraphs are often one long line, so wrap unless told otherwise.
        wrap_on: RwSignal::new(storage_get("ndTexWrap").as_deref() != Some("0")),
        layout: RwSignal::new(Layout::from_name(&storage_get(LAYOUT_KEY).unwrap_or_default())),
        narrow: RwSignal::new(false),
        split: RwSignal::new(stored_split.unwrap_or(DEFAULT_SPLIT)),
        cursor: RwSignal::new(1),
        error: RwSignal::new(None),
    });
    {
        let (me, me2) = (Rc::downgrade(&ed), Rc::downgrade(&ed));
        doc.set_hooks(
            Rc::new(move || {
                let me = me.upgrade()?;
                let text = me.editor()?.get_value();
                let changed = text != *me.original.borrow();
                changed.then_some(text)
            }),
            Rc::new(move |d| {
                if let Some(me) = me2.upgrade() {
                    me.show_diagnostics(d);
                }
            }),
        );
    }

    // React to theme changes.
    {
        let me = Rc::downgrade(&ed);
        let theme = ctx.theme;
        Effect::new(move |_| {
            let t = theme.get();
            if let Some(ed) = me.upgrade().and_then(|me| me.editor()) {
                ed.set_theme(&t);
            }
        });
    }
    {
        let me = ed.clone();
        ed.body_ref.on_load(move |_| {
            let me = me.clone();
            request_frame(move || {
                if !me.destroyed.get() {
                    me.wire();
                }
            });
        });
    }
    spawn_local(doc.clone().open());
    spawn_local(ed.clone().load());
    let ed_c: StoredValue<Rc<Ed>, LocalStorage> = StoredValue::new_local(ed.clone());
    on_cleanup(move || ed_c.with_value(|e| e.destroy()));

    let on_pick: Rc<dyn Fn(Diag)> = {
        let ed = ed.clone();
        Rc::new(move |d: Diag| ed.goto(&d.path.clone().unwrap_or_else(|| ed.doc.path()), d.line))
    };
    let go: Rc<dyn Fn(String, u32)> = {
        let ed = ed.clone();
        Rc::new(move |path, line| {
            // With only the PDF on screen, the contents navigate the PDF.
            if ed.shown_layout_untracked() == Layout::Pdf {
                ed.doc.show_line(path, line);
            } else {
                ed.goto(&path, Some(line));
            }
        })
    };

    let layout = Signal::derive(move || ed_c.try_with_value(|e| e.shown_layout()).unwrap_or(Layout::Split));
    let act = |f: fn(&Rc<Ed>)| {
        let ed = ed.clone();
        Rc::new(move || f(&ed)) as Rc<dyn Fn()>
    };
    let actions = EditActions {
        tool: {
            let ed = ed.clone();
            Rc::new(move |i| ed.apply_tool(i))
        },
        sync: act(|e| e.sync_to_pdf()),
        definition: act(|e| e.follow_cursor()),
        tables: act(|e| e.refresh_tables()),
        toggle_wrap: act(|e| e.set_wrap(!e.wrap_on.get_untracked())),
        wrap: ed.wrap_on,
        layout,
        narrow: ed.narrow,
        set_layout: {
            let ed = ed.clone();
            Rc::new(move |l| ed.set_layout(l))
        },
    };

    // The divider: drag, arrow keys, double-click to reset.
    let (split, body_ref) = (ed.split, ed.body_ref);
    let dragging = RwSignal::new(false);
    let split_ref = NodeRef::<html::Div>::new();
    let set_split = move |p: f64| split.set(p.clamp(20.0, 80.0));
    let store_split = move || storage_set(SPLIT_KEY, &format!("{:.1}", split.get_untracked()));
    let on_move = move |e: web_sys::PointerEvent| {
        if !dragging.get_untracked() {
            return;
        }
        if let Some(w) = split_ref.get_untracked() {
            let r = w.get_bounding_client_rect();
            set_split((e.client_x() as f64 - r.left()) / r.width() * 100.0);
        }
    };
    let on_up = move |_| {
        if dragging.get_untracked() {
            dragging.set(false);
            store_split();
        }
    };

    let (e_key, e_down, e_cur) = (ed.clone(), ed.clone(), ed.clone());
    let follow_at = |e: &web_sys::MouseEvent| {
        (e.button() == 0 && (e.ctrl_key() || e.meta_key())).then(|| target_of(line_at_point(e.client_x() as f64, e.client_y() as f64))).flatten()
    };
    let track = move || {
        if let Some(l) = e_cur.editor().map(|e| e.get_cursor_line()) {
            if e_cur.cursor.get_untracked() != l {
                e_cur.cursor.set(l);
            }
        }
    };
    let track2 = track.clone();
    let error = ed.error;

    view! {
        <div class="tex-wrap" on:keydown:capture=move |e: web_sys::KeyboardEvent| e_key.on_key(&e)>
            <TexBar doc=doc.clone() edit=Some(actions) on_pick=on_pick.clone()/>
            <div class="tex-body" node_ref=body_ref>
                <OutlinePanel doc=doc.clone() cursor=ed.cursor go=go/>
                <div
                    class=move || format!("tex-split layout-{}", layout.get().name())
                    class:dragging=move || dragging.get()
                    style=move || format!("--tex-split:{:.2}%", split.get())
                    node_ref=split_ref
                >
                    <div class="split-edit">
                        <OutsideNotice doc=doc.clone()/>
                        <div
                            class="tex-edit-area editor nd-cm-host"
                            node_ref=ed.host_ref
                            // Ctrl+click on \ref, \cite, \input… opens what it points to; elsewhere it
                            // shows the line in the PDF (the editor's own handler).
                            on:mousedown:capture=move |e: web_sys::MouseEvent| {
                                if follow_at(&e).is_some() {
                                    e.prevent_default();
                                    e.stop_propagation();
                                }
                            }
                            on:click:capture=move |e: web_sys::MouseEvent| {
                                if let Some(t) = follow_at(&e) {
                                    e.prevent_default();
                                    e.stop_propagation();
                                    e_down.follow(t);
                                }
                            }
                            on:keyup=move |_| track()
                            on:mouseup=move |_| track2()
                        ></div>
                        {move || error.get().map(|e| view! { <div class="empty-state tex-load-error"><p class="muted">{e}</p></div> })}
                        <ProblemsPanel state=doc.problems on_pick=on_pick/>
                    </div>
                    <div
                        class="split-gutter"
                        role="separator"
                        aria-orientation="vertical"
                        aria-label="Resize the source and the PDF"
                        aria-valuenow=move || format!("{:.0}", split.get())
                        title="Drag to resize, double-click to reset"
                        tabindex="0"
                        on:pointerdown=move |e: web_sys::PointerEvent| {
                            if let Some(g) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                                let _ = g.set_pointer_capture(e.pointer_id());
                            }
                            e.prevent_default();
                            dragging.set(true);
                        }
                        on:pointermove=on_move
                        on:pointerup=on_up
                        on:pointercancel=on_up
                        on:dblclick=move |_| {
                            set_split(DEFAULT_SPLIT);
                            store_split();
                        }
                        on:keydown=move |e: web_sys::KeyboardEvent| {
                            let step = match e.key().as_str() {
                                "ArrowLeft" => -2.0,
                                "ArrowRight" => 2.0,
                                _ => return,
                            };
                            e.prevent_default();
                            set_split(split.get_untracked() + step);
                            store_split();
                        }
                    ></div>
                    <div class="split-preview" node_ref=ed.preview_ref>
                        <PdfSurface handle=doc.pdf.clone() compact=true/>
                    </div>
                </div>
            </div>
        </div>
    }
}
