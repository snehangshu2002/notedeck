//! LaTeX notes (port of `ui/latex.js`): a source editor with syntax highlighting on the left and
//! the compiled PDF on the right, plus a read-only compiled view. OWNER: pdf-latex agent.
//!
//! Compilation runs in Rust (`latex_compile`) on a private copy of the buffer, so the PDF updates
//! without saving. The highlighter overlay and its WebKit line-pitch rules are described in the
//! comments of `Ed::init` (and in CLAUDE.md): no soft wrap while colouring, probe-measured line
//! pitch, `fit_height` removes sub-pixel drift, "Wrap" shows the plain textarea.
//!
//! Files: `latex_hl.rs` (tokenizer + incremental overlay), `latex_keys.rs` (toolbar snippets and
//! key handling), `latex_ui.rs` (toast, confirm, status chip, problems panel), `pdf.rs` (PDF pane).
//! They are declared in `viewers/mod.rs`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use leptos::html;
use leptos::leptos_dom::helpers::{set_timeout_with_handle, TimeoutHandle};
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{CompileResult, ExportResult, PdfLoc, SourceLoc};
use serde_json::json;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::HtmlElement;

use super::editor_bridge::{EditorCallbacks, EditorConfig, EditorDiag, ensure_editor_loaded, EditorHandle};
use super::latex_keys::LATEX_TOOLS;
use super::latex_ui::{confirm_box, diag_error, toast, Chip, Diag, Problems, ProblemsPanel};
use super::pdf::{pdf_api, PdfHandle, PdfSurface};
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::tauri::{invoke, invoke_bytes, invoke_unit, refresh_latex_tables, NoArgs};
use crate::util::{base_name, icon, storage_get, storage_set};
use super::disk::{Disk, DiskApi};
use super::text_util::{read_text, NOT_UTF8};

/// ms after the last keystroke before a quick compile.
const QUICK_DELAY: u64 = 900;

const FIRST_RUN_TEXT: &str = "Downloading LaTeX packages (first time only, may take a few minutes)…";

thread_local! {
    /// Asked once per app session (`latex_first_run`); Some(false) once Tectonic has run.
    static FIRST_RUN: Cell<Option<bool>> = const { Cell::new(None) };
}

async fn first_run_pending() -> bool {
    if let Some(v) = FIRST_RUN.with(|f| f.get()) {
        return v;
    }
    let v = invoke::<_, bool>("latex_first_run", &NoArgs {}).await.unwrap_or(false);
    FIRST_RUN.with(|f| f.set(Some(v)));
    v
}

fn first_run_done() {
    FIRST_RUN.with(|f| f.set(Some(false)));
}

async fn load_pdf(pdf: &PdfHandle, job: &str) -> Result<(), String> {
    let bytes = invoke_bytes("latex_pdf", &json!({ "job": job })).await?;
    pdf.reload(&bytes).await.map(|_| ())
}

/// Current job id and main file of the last compile.
#[derive(Clone, Default)]
struct JobState {
    job: Option<String>,
    main: String,
    redirected: bool,
}

fn request_frame(f: impl FnOnce() + 'static) {
    let cb = Closure::once_into_js(f);
    if let Some(w) = web_sys::window() {
        let _ = w.request_animation_frame(cb.unchecked_ref());
    }
}

fn cancel_job(job: Option<String>) {
    if let Some(job) = job {
        spawn_local(async move {
            let _ = invoke_unit("latex_cancel", &json!({ "job": job })).await;
        });
    }
}

/// "Export PDF" button of the preview toolbar.
fn export_button(root: u32, state: Rc<RefCell<JobState>>, disabled: RwSignal<bool>) -> impl IntoView {
    let on_click = move |_| {
        let (job, main) = {
            let s = state.borrow();
            (s.job.clone(), s.main.clone())
        };
        let Some(job) = job else { return };
        spawn_local(async move {
            let run = async {
                let mut r: ExportResult = invoke("latex_export", &json!({ "root": root, "main": main, "job": job, "overwrite": false })).await?;
                if !r.written {
                    let ok = confirm_box("Replace PDF?", &format!("“{}” already exists. Replace it with the compiled PDF?", r.path), "Replace").await;
                    if !ok {
                        return Ok(None);
                    }
                    r = invoke("latex_export", &json!({ "root": root, "main": main, "job": job, "overwrite": true })).await?;
                }
                Ok::<_, String>(Some(r.path))
            };
            match run.await {
                Ok(Some(p)) => toast(&format!("Exported {p}"), "info"),
                Ok(None) => {}
                Err(e) => toast(&format!("Export failed: {e}"), "error"),
            }
        });
    };
    view! {
        <button class="btn small" title="Save the PDF next to the .tex file" disabled=move || disabled.get() on:click=on_click>
            <span inner_html=icon("import", "")></span>
            <span>"Export PDF"</span>
        </button>
    }
}

/// SyncTeX: Ctrl+click in the PDF -> source location (capture phase on the preview element).
/// Returns the function that removes the listener.
fn wire_inverse_search(
    host: &web_sys::Element,
    root: u32,
    pdf: PdfHandle,
    get_job: Rc<dyn Fn() -> Option<String>>,
    on_location: Rc<dyn Fn(SourceLoc)>,
) -> Box<dyn FnOnce()> {
    let cb = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        if !(e.ctrl_key() || e.meta_key()) {
            return;
        }
        let Some(job) = get_job() else { return };
        let Some(target) = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        let Some((page, x, y)) = pdf.inverse_at(e.client_x() as f64, e.client_y() as f64, &target) else { return };
        e.prevent_default();
        e.stop_propagation();
        let on_location = on_location.clone();
        spawn_local(async move {
            match invoke::<_, Option<SourceLoc>>("latex_inverse", &json!({ "root": root, "job": job, "page": page, "x": x, "y": y })).await {
                Ok(Some(loc)) => on_location(loc),
                Ok(None) => toast("No source line found there", "info"),
                Err(err) => toast(&err, "error"),
            }
        });
    });
    let _ = host.add_event_listener_with_callback_and_bool("click", cb.as_ref().unchecked_ref(), true);
    let host = host.clone();
    Box::new(move || {
        let _ = host.remove_event_listener_with_callback_and_bool("click", cb.as_ref().unchecked_ref(), true);
    })
}

/// SyncTeX: show a source line in the PDF and flash a marker there.
async fn forward_search(root: u32, pdf: &PdfHandle, job: &str, path: &str, line: u32) {
    let loc = match invoke::<_, Option<PdfLoc>>("latex_forward", &json!({ "root": root, "job": job, "path": path, "line": line })).await {
        Ok(l) => l,
        Err(e) => {
            toast(&e, "error");
            return;
        }
    };
    match loc {
        None => toast("This line has no position in the PDF", "info"),
        Some(l) => {
            pdf.show_location(l.page, l.x, l.y, l.width, l.height);
        }
    }
}

// ------------------------------------------------------------------ view mode

struct ViewState {
    ctx: ViewerCtx,
    path: RefCell<String>,
    job: Rc<RefCell<JobState>>,
    destroyed: Cell<bool>,
    pdf: PdfHandle,
    chip: Chip,
    problems: Problems,
    export_disabled: RwSignal<bool>,
    cleanup: RefCell<Vec<Box<dyn FnOnce()>>>,
}

impl ViewState {
    async fn run(self: Rc<Self>) {
        let first = first_run_pending().await;
        self.chip.set("busy", if first { FIRST_RUN_TEXT } else { "Compiling…" });
        let path = self.path.borrow().clone();
        let r: Result<CompileResult, String> = async {
            let content = read_text(self.ctx.root, &path).await?;
            invoke("latex_compile", &json!({ "root": self.ctx.root, "path": path, "content": content, "full": true })).await
        }
        .await;
        let r = match r {
            Ok(r) => r,
            Err(e) => {
                if self.destroyed.get() {
                    return;
                }
                self.chip.set("fail", "Failed");
                self.problems.show(vec![diag_error(e.clone())], "");
                self.pdf.set_placeholder(&e);
                return;
            }
        };
        if r.engine == "tectonic" {
            first_run_done();
        }
        if self.destroyed.get() || r.cancelled {
            return;
        }
        *self.job.borrow_mut() = JobState { job: Some(r.job.clone()), main: r.main.clone(), redirected: r.redirected };
        self.problems.show(r.diagnostics.clone(), &r.log);
        if r.has_pdf {
            if let Err(e) = load_pdf(&self.pdf, &r.job).await {
                self.pdf.set_placeholder(&e);
            }
            self.export_disabled.try_set(false);
        } else {
            self.pdf.set_placeholder("No PDF — see the problems below.");
        }
        self.chip.set(if r.ok { "ok" } else { "fail" }, &format!("{} · {:.1}s", r.engine, r.ms as f64 / 1000.0));
    }

    fn destroy(&self) {
        self.destroyed.set(true);
        for f in self.cleanup.borrow_mut().drain(..) {
            f();
        }
        cancel_job(self.job.borrow().job.clone());
        self.pdf.destroy();
    }
}

/// Read-only compiled view of a `.tex` file (latex.js `latexView`).
#[component]
pub fn LatexView(ctx: ViewerCtx) -> impl IntoView {
    let pdf = PdfHandle::new();
    pdf.set_on_find(ctx.on_find_count.clone());
    pdf.set_placeholder("Compiling…");
    let st = Rc::new(ViewState {
        path: RefCell::new(ctx.path.clone()),
        ctx: ctx.clone(),
        job: Rc::new(RefCell::new(JobState { main: ctx.path.clone(), ..Default::default() })),
        destroyed: Cell::new(false),
        pdf: pdf.clone(),
        chip: Chip::new(),
        problems: Problems::new(),
        export_disabled: RwSignal::new(true),
        cleanup: RefCell::new(Vec::new()),
    });

    let mut api = pdf_api(&pdf);
    api.can_edit = true;
    {
        let st = st.clone();
        api.set_path = Some(Rc::new(move |p| *st.path.borrow_mut() = p));
    }
    (ctx.register)(api);

    let preview_ref = NodeRef::<html::Div>::new();
    let extra: Rc<dyn Fn() -> AnyView> = {
        let st = st.clone();
        Rc::new(move || {
            let recompile = {
                let st = st.clone();
                move |_| {
                    spawn_local(st.clone().run());
                }
            };
            view! {
                {st.chip.view()}
                <button class="icon-btn" title="Recompile" inner_html=icon("refresh", "") on:click=recompile></button>
                {export_button(st.ctx.root, st.job.clone(), st.export_disabled)}
            }
            .into_any()
        })
    };

    let on_pick: Rc<dyn Fn(Diag)> = {
        let st = st.clone();
        Rc::new(move |d: Diag| {
            if let Some(line) = d.line {
                let path = d.path.clone().unwrap_or_else(|| st.path.borrow().clone());
                (st.ctx.open_file)(path, Some(line));
            }
        })
    };

    {
        let st = st.clone();
        preview_ref.on_load(move |el| {
            let s2 = st.clone();
            let off = wire_inverse_search(
                &el,
                st.ctx.root,
                st.pdf.clone(),
                Rc::new(move || s2.job.borrow().job.clone()),
                Rc::new({
                    let st = st.clone();
                    move |loc: SourceLoc| (st.ctx.open_file)(loc.path, Some(loc.line))
                }),
            );
            st.cleanup.borrow_mut().push(off);
        });
    }
    spawn_local(st.clone().run());

    let st_c: StoredValue<Rc<ViewState>, LocalStorage> = StoredValue::new_local(st.clone());
    on_cleanup(move || st_c.with_value(|s| s.destroy()));

    view! {
        <div class="tex-view">
            <div class="tex-view-pdf" node_ref=preview_ref>
                <PdfSurface handle=pdf.clone() compact=true extra=extra/>
            </div>
            <ProblemsPanel state=st.problems on_pick=on_pick/>
        </div>
    }
}

// ------------------------------------------------------------------ edit mode

struct Last {
    content: String,
    full: bool,
    settled: bool,
}

struct EdState {
    path: String,
    original: String,
    last: Option<Last>,
    seq: u32,
    has_pdf: bool,
}

struct Ed {
    ctx: ViewerCtx,
    pdf: PdfHandle,
    job: Rc<RefCell<JobState>>,
    st: RefCell<EdState>,
    disk: Rc<Disk>,
    wrap_ref: NodeRef<html::Div>,
    editor_host_ref: NodeRef<html::Div>,
    preview_ref: NodeRef<html::Div>,
    editor: RefCell<Option<EditorHandle>>,
    timer: RefCell<Option<TimeoutHandle>>,
    destroyed: Cell<bool>,
    inited: Cell<bool>,
    cleanup: RefCell<Vec<Box<dyn FnOnce()>>>,
    chip: Chip,
    problems: Problems,
    export_disabled: RwSignal<bool>,
    wrap_on: RwSignal<bool>,
}

impl Ed {
    fn is_wrapping(&self) -> bool {
        self.wrap_on.get_untracked()
    }

    fn set_wrap(&self, on: bool) {
        self.wrap_on.set(on);
        storage_set("ndTexWrap", if on { "1" } else { "0" });
        if let Some(ed) = self.editor.borrow().as_ref() {
            ed.set_wrap(on);
        }
    }

    fn goto_line(&self, line: u32) {
        if let Some(ed) = self.editor.borrow().as_ref() {
            ed.reveal_line(line.max(1));
        }
    }

    // --- editing

    fn apply_tool_idx(&self, idx: usize) {
        let Some(ed) = self.editor.borrow().clone() else { return };
        let Some(t) = LATEX_TOOLS.get(idx) else { return };
        let sel = ed.get_selection_text();
        let body = if sel.is_empty() { t.ph } else { sel.as_str() };
        let lead = if t.block { "\n" } else { "" };
        ed.replace_selection(&format!("{lead}{}{body}{}", t.before, t.after));
        ed.focus();
    }

    fn on_change(self: &Rc<Self>, value: &str) {
        (self.ctx.on_dirty)(value != self.st.borrow().original);
        self.clear_timer();
        // Chapters too: their compile builds the whole document with this unsaved text.
        let me = self.clone();
        let t = set_timeout_with_handle(
            move || {
                spawn_local(async move { me.compile(false).await });
            },
            Duration::from_millis(QUICK_DELAY),
        )
        .ok();
        *self.timer.borrow_mut() = t;
    }

    fn clear_timer(&self) {
        if let Some(t) = self.timer.borrow_mut().take() {
            t.clear();
        }
    }

    /// "Clean": remove the build cache and the .aux/.log/... files next to the source.
    fn purge(self: &Rc<Self>) {
        let me = self.clone();
        spawn_local(async move {
            let path = me.st.borrow().path.clone();
            let (job, main) = {
                let j = me.job.borrow();
                (j.job.clone(), j.main.clone())
            };
            let main = (!main.is_empty()).then_some(main);
            let files = match invoke::<_, Vec<String>>("latex_aux_files", &json!({ "root": me.ctx.root, "path": path, "main": main })).await {
                Ok(f) => f,
                Err(e) => return toast(&format!("Clean failed: {e}"), "error"),
            };
            if !files.is_empty() {
                let msg = format!("These files will be permanently deleted: {}", files.join(", "));
                if !crate::dialogs::confirm_box("Delete temporary files?", &msg, "Delete", true).await {
                    return;
                }
            }
            let args = json!({ "root": me.ctx.root, "path": path, "main": main, "job": job, "files": files });
            match invoke::<_, u32>("latex_purge", &args).await {
                Ok(0) => toast("Nothing to clean", "info"),
                Ok(n) => toast(&format!("Removed {n} temporary file{}", if n == 1 { "" } else { "s" }), "info"),
                Err(e) => toast(&format!("Clean failed: {e}"), "error"),
            }
        });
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
            let path = me.st.borrow().path.clone();
            match refresh_latex_tables(me.ctx.root, &path).await {
                Ok(res) => {
                    if res.updated_count > 0 {
                        me.disk.accept(res.version);
                        if let Some(ed) = me.editor.borrow().as_ref() {
                            ed.set_value(&res.content, true);
                        }
                        me.st.borrow_mut().original = res.content;
                        (me.ctx.on_dirty)(false);
                        let s = if res.updated_count == 1 { "" } else { "s" };
                        toast(&format!("Refreshed {} linked table{s}", res.updated_count), "info");
                        me.compile(true).await;
                    } else {
                        toast("No linked % notedeck:table blocks found", "info");
                    }
                }
                Err(e) => toast(&format!("Refresh tables failed: {e}"), "error"),
            }
        });
    }

    fn sync_line_to_pdf(&self, line: u32) {
        let Some(job) = self.job.borrow().job.clone() else { return };
        let path = self.st.borrow().path.clone();
        let (root, pdf) = (self.ctx.root, self.pdf.clone());
        spawn_local(async move { forward_search(root, &pdf, &job, &path, line).await });
    }

    fn sync_to_pdf(&self) {
        let line = self.editor.borrow().as_ref().map(|e| e.get_cursor_line()).unwrap_or(1);
        self.sync_line_to_pdf(line);
    }

    // --- compile

    async fn compile(self: Rc<Self>, full: bool) {
        self.clear_timer();
        let my = {
            let mut st = self.st.borrow_mut();
            st.seq += 1;
            st.seq
        };
        let Some(ed) = self.editor.borrow().clone() else { return };
        let content = ed.get_value();
        let first = first_run_pending().await;
        self.chip.set("busy", if first { FIRST_RUN_TEXT } else if full { "Compiling…" } else { "Updating…" });
        let path = self.st.borrow().path.clone();
        let res: Result<CompileResult, String> =
            invoke("latex_compile", &json!({ "root": self.ctx.root, "path": path, "content": content, "full": full })).await;
        let r = match res {
            Ok(r) => r,
            Err(e) => {
                if self.destroyed.get() || my != self.st.borrow().seq {
                    return;
                }
                self.chip.set("fail", "Can't compile");
                self.problems.show(vec![diag_error(e.clone())], "");
                if !self.st.borrow().has_pdf {
                    self.pdf.set_placeholder(&e);
                }
                return;
            }
        };
        if r.engine == "tectonic" {
            first_run_done();
        }
        if self.destroyed.get() || my != self.st.borrow().seq || r.cancelled {
            return;
        }
        *self.job.borrow_mut() = JobState { job: Some(r.job.clone()), main: r.main.clone(), redirected: r.redirected };
        let settled = r.ok && !r.diagnostics.iter().any(|d| d.message.contains("undefined") || d.message.contains("Rerun"));
        self.st.borrow_mut().last = Some(Last { content, full, settled });
        if let Some(n) = &r.notice {
            (self.ctx.set_status)(n.clone());
        }
        self.problems.show(r.diagnostics.clone(), &r.log);
        let cur = self.st.borrow().path.clone();
        let cm_diags: Vec<EditorDiag> = r
            .diagnostics
            .iter()
            .filter(|d| d.path.as_ref().is_none_or(|p| *p == cur))
            .filter_map(|d| {
                Some(EditorDiag {
                    line: Some(d.line?),
                    severity: d.severity.clone(),
                    message: d.message.clone(),
                })
            })
            .collect();
        if let Some(ed) = self.editor.borrow().as_ref() {
            ed.set_diagnostics(&cm_diags);
        }
        let has_pdf = self.st.borrow().has_pdf;
        if r.has_pdf && (r.ok || !has_pdf) {
            match load_pdf(&self.pdf, &r.job).await {
                Ok(()) => {
                    self.st.borrow_mut().has_pdf = true;
                    self.export_disabled.try_set(false);
                }
                Err(e) => {
                    if !self.st.borrow().has_pdf {
                        self.pdf.set_placeholder(&e);
                    }
                }
            }
        } else if !r.has_pdf && !has_pdf {
            self.pdf.set_placeholder("No PDF yet — fix the problems on the left.");
        }
        if self.destroyed.get() || my != self.st.borrow().seq {
            return;
        }
        let secs = format!("{:.1}s", r.ms as f64 / 1000.0);
        let where_ = if r.redirected { format!(" · {}", base_name(&r.main)) } else { String::new() };
        self.chip.set(if r.ok { "ok" } else { "fail" }, &format!("{}{where_} · {secs}", r.engine));
        self.chip.title.try_set(if r.redirected {
            format!("This file is part of {}: the whole document is compiled, with your unsaved changes here included.", r.main)
        } else {
            String::new()
        });
    }

    async fn save(self: Rc<Self>) -> Result<bool, String> {
        if !self.disk.editable() {
            return Ok(false);
        }
        let turn = self.disk.turn().await;
        let ed = self.editor.borrow().clone().ok_or("editor is closed")?;
        let content = ed.get_value();
        let path = self.st.borrow().path.clone();
        self.disk.write_text(&path, &content).await?;
        drop(turn);
        self.st.borrow_mut().original = content.clone();
        (self.ctx.on_dirty)(ed.get_value() != content);
        // Skip the full compile when the quick one already settled this exact text.
        let skip = {
            let st = self.st.borrow();
            st.last.as_ref().is_some_and(|l| l.content == content && (l.full || l.settled))
        };
        if !skip || self.job.borrow().redirected {
            let me = self.clone();
            spawn_local(async move { me.compile(true).await });
        }
        Ok(true)
    }

    // --- lifecycle

    fn init(self: &Rc<Self>, tries: u32) {
        if self.destroyed.get() || self.inited.get() {
            return;
        }
        let (Some(host), Some(preview)) = (self.editor_host_ref.get_untracked(), self.preview_ref.get_untracked()) else {
            if tries < 30 {
                let me = self.clone();
                request_frame(move || me.init(tries + 1));
            }
            return;
        };
        self.inited.set(true);

        let initial_wrap = storage_get("ndTexWrap").as_deref() == Some("1");
        self.wrap_on.set(initial_wrap);
        let initial_text = self.st.borrow().original.clone();

        let cfg = EditorConfig {
            value: initial_text,
            mode: "latex".into(),
            lang: Some("tex".into()),
            line_numbers: true,
            wrap: initial_wrap,
            read_only: !self.disk.editable(),
            theme: self.ctx.theme.get_untracked(),
            collab: (self.ctx.remote && self.disk.editable()).then(|| (self.ctx.root, self.st.borrow().path.clone())),
        };

        let me_chg = self.clone();
        let me_save = self.clone();
        let me_line = self.clone();
        let cbs = EditorCallbacks {
            on_change: Some(Rc::new(move |val: String| me_chg.on_change(&val))),
            on_save: Some(Rc::new(move || {
                let me = me_save.clone();
                spawn_local(async move {
                    if me.clone().save().await.is_err() {
                        (me.ctx.request_save)();
                    }
                });
            })),
            on_line_click: Some(Rc::new(move |line: u32| me_line.sync_line_to_pdf(line))),
            ..Default::default()
        };

        let ed = match EditorHandle::mount(host.unchecked_ref(), cfg, cbs) {
            Ok(ed) => ed,
            Err(e) => {
                (self.ctx.set_status)(format!("Editor failed to load: {e}"));
                return;
            }
        };
        *self.editor.borrow_mut() = Some(ed.clone());

        // SyncTeX inverse search (Ctrl+click in the PDF)
        {
            let (me, me2) = (self.clone(), self.clone());
            let off = wire_inverse_search(
                &preview,
                self.ctx.root,
                self.pdf.clone(),
                Rc::new(move || me.job.borrow().job.clone()),
                Rc::new(move |loc: SourceLoc| {
                    if loc.path == me2.st.borrow().path {
                        me2.goto_line(loc.line);
                    } else {
                        (me2.ctx.open_file)(loc.path, Some(loc.line));
                    }
                }),
            );
            self.cleanup.borrow_mut().push(off);
        }

        {
            let me = self.clone();
            spawn_local(async move { me.compile(true).await });
        }
        ed.focus();
        self.register(&ed);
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
        let set_path: Rc<dyn Fn(String)> = Rc::new(move |p| me.st.borrow_mut().path = p);
        let (me1, me2, ed_get, ed_set) = (self.clone(), self.clone(), ed.clone(), ed.clone());
        let disk = DiskApi::text(
            self.ctx.root,
            self.disk.clone(),
            Rc::new(move || me1.st.borrow().path.clone()),
            Rc::new(move || ed_get.get_value()),
            Rc::new(move |text| {
                let text = text.replace("\r\n", "\n"); // the editor counts in \n
                me2.st.borrow_mut().original = text.clone();
                ed_set.set_value(&text, true);
                (me2.ctx.on_dirty)(false);
            }),
        );
        if !self.disk.editable() {
            (self.ctx.set_status)(NOT_UTF8.into());
        }
        (self.ctx.register)(ViewerApi {
            can_edit: true,
            find: Some(find),
            clear_find: Some(clear),
            save: Some(save),
            set_path: Some(set_path),
            goto_line: Some(goto),
            jump_to_heading: None,
            disk: Some(disk),
        });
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
        cancel_job(self.job.borrow().job.clone());
        self.pdf.destroy();
    }
}

/// Drag the gutter between source and preview (viewers.js `dragGutter`).
fn drag_gutter(ev: web_sys::PointerEvent, wrap: HtmlElement) {
    let Some(g) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
    let _ = g.set_pointer_capture(ev.pointer_id());
    let r = wrap.get_bounding_client_rect();
    let _ = wrap.class_list().add_1("dragging");
    let mv_slot: Rc<RefCell<Option<Closure<dyn FnMut(web_sys::PointerEvent)>>>> = Rc::new(RefCell::new(None));
    let w2 = wrap.clone();
    let mv = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |e: web_sys::PointerEvent| {
        let pct = (((e.client_x() as f64 - r.left()) / r.width()) * 100.0).clamp(20.0, 80.0);
        let _ = w2.style().set_property("grid-template-columns", &format!("{pct}% 6px 1fr"));
    });
    let _ = g.add_event_listener_with_callback("pointermove", mv.as_ref().unchecked_ref());
    *mv_slot.borrow_mut() = Some(mv);
    let g2 = g.clone();
    let slot = mv_slot.clone();
    let up_slot: Rc<RefCell<Option<Closure<dyn FnMut()>>>> = Rc::new(RefCell::new(None));
    let up_slot2 = up_slot.clone();
    let up = Closure::<dyn FnMut()>::new(move || {
        let _ = wrap.class_list().remove_1("dragging");
        if let Some(mv) = slot.borrow_mut().take() {
            let _ = g2.remove_event_listener_with_callback("pointermove", mv.as_ref().unchecked_ref());
        }
        // This closure is still running, so free it on a later tick.
        let up = up_slot2.borrow_mut().take();
        spawn_local(async move { drop(up) });
    });
    let opts = web_sys::AddEventListenerOptions::new();
    opts.set_once(true);
    let _ = g.add_event_listener_with_callback_and_add_event_listener_options("pointerup", up.as_ref().unchecked_ref(), &opts);
    *up_slot.borrow_mut() = Some(up);
}

/// Source editor with live PDF preview (latex.js `latexEditor`).
#[component]
pub fn LatexEditor(ctx: ViewerCtx) -> impl IntoView {
    let loaded: RwSignal<Option<Result<String, String>>> = RwSignal::new(None);
    let disk = Disk::new(ctx.root, String::new(), ctx.remote);
    let disk_sv: StoredValue<Rc<Disk>, LocalStorage> = StoredValue::new_local(disk.clone());
    {
        let ctx = ctx.clone();
        spawn_local(async move {
            let r = match ensure_editor_loaded(false).await {
                Ok(()) => disk.read_text(&ctx.path).await,
                Err(e) => Err(format!("Editor failed to load: {e}")),
            };
            loaded.try_set(Some(r));
        });
    }
    let ctx_sv: StoredValue<ViewerCtx, LocalStorage> = StoredValue::new_local(ctx);
    move || match loaded.get() {
        None => view! { <div class="empty-state"><p class="muted">"Loading…"</p></div> }.into_any(),
        Some(Err(e)) => {
            let ctx = ctx_sv.get_value();
            (ctx.register)(ViewerApi::default());
            view! { <div class="empty-state"><h2>{base_name(&ctx.path).to_string()}</h2><p class="muted">{e}</p></div> }.into_any()
        }
        Some(Ok(text)) => view! { <LatexEditorBody ctx=ctx_sv.get_value() text=text disk=disk_sv.get_value()/> }.into_any(),
    }
}

#[component]
fn LatexEditorBody(ctx: ViewerCtx, text: String, disk: Rc<Disk>) -> impl IntoView {
    let pdf = PdfHandle::new();
    pdf.set_on_find(ctx.on_find_count.clone());
    pdf.set_placeholder("Compiling…");
    let ed = Rc::new(Ed {
        pdf: pdf.clone(),
        job: Rc::new(RefCell::new(JobState { main: ctx.path.clone(), ..Default::default() })),
        st: RefCell::new(EdState { path: ctx.path.clone(), original: text, last: None, seq: 0, has_pdf: false }),
        disk,
        ctx: ctx.clone(),
        wrap_ref: NodeRef::new(),
        editor_host_ref: NodeRef::new(),
        preview_ref: NodeRef::new(),
        editor: RefCell::new(None),
        timer: RefCell::new(None),
        destroyed: Cell::new(false),
        inited: Cell::new(false),
        cleanup: RefCell::new(Vec::new()),
        chip: Chip::new(),
        problems: Problems::new(),
        export_disabled: RwSignal::new(true),
        wrap_on: RwSignal::new(false),
    });

    // React to theme changes.
    {
        let me = Rc::downgrade(&ed);
        let theme = ctx.theme;
        Effect::new(move |_| {
            let t = theme.get();
            if let Some(me) = me.upgrade() {
                if let Some(ed) = me.editor.borrow().as_ref() {
                    ed.set_theme(&t);
                }
            }
        });
    }
    {
        let me = ed.clone();
        request_frame(move || me.init(0));
    }
    let ed_c: StoredValue<Rc<Ed>, LocalStorage> = StoredValue::new_local(ed.clone());
    on_cleanup(move || ed_c.with_value(|e| e.destroy()));

    let on_pick: Rc<dyn Fn(Diag)> = {
        let ed = ed.clone();
        Rc::new(move |d: Diag| {
            let Some(line) = d.line else { return };
            let cur = ed.st.borrow().path.clone();
            match &d.path {
                Some(p) if *p != cur => (ed.ctx.open_file)(p.clone(), Some(line)),
                _ => ed.goto_line(line),
            }
        })
    };
    let extra: Rc<dyn Fn() -> AnyView> = {
        let ed = ed.clone();
        Rc::new(move || export_button(ed.ctx.root, ed.job.clone(), ed.export_disabled).into_any())
    };

    let tools = LATEX_TOOLS
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if t.sep {
                return view! { <span class="sep"></span> }.into_any();
            }
            let ed = ed.clone();
            let on_click = move |_| ed.apply_tool_idx(i);
            match (t.text, t.icon) {
                (Some(text), _) => view! { <button class="icon-btn tex-btn" title=t.title on:click=on_click>{text}</button> }.into_any(),
                (None, icon_name) => {
                    let svg = icon(icon_name.unwrap_or("file"), "");
                    view! { <button class="icon-btn" title=t.title inner_html=svg on:click=on_click></button> }.into_any()
                }
            }
        })
        .collect_view();

    let (e_comp, e_sync, e_wrap, e_drag, e_key, e_tbl) =
        (ed.clone(), ed.clone(), ed.clone(), ed.clone(), ed.clone(), ed.clone());
    let e_purge = ed.clone();
    let wrap_on = ed.wrap_on;
    let chip_view = ed.chip.view();

    view! {
        <div
            class="split tex-split"
            node_ref=ed.wrap_ref
            on:keydown:capture=move |e: web_sys::KeyboardEvent| {
                let modk = e.ctrl_key() || e.meta_key();
                if modk && e.key() == "Enter" {
                    e.prevent_default();
                    e.stop_propagation();
                    let me = e_key.clone();
                    spawn_local(async move { me.compile(true).await });
                } else if modk && !e.shift_key() && e.key().to_lowercase() == "j" {
                    e.prevent_default();
                    e.stop_propagation();
                    e_key.sync_to_pdf();
                }
            }
        >
            <div class="split-edit">
                <div class="edit-tools">
                    {tools}
                    <span class="grow"></span>
                    <button
                        class="icon-btn tex-btn"
                        class:active=move || wrap_on.get()
                        title=move || {
                            if wrap_on.get() {
                                "Disable line wrapping"
                            } else {
                                "Wrap long lines"
                            }
                        }
                        on:click=move |_| {
                            let on = !e_wrap.is_wrapping();
                            e_wrap.set_wrap(on)
                        }
                    >"Wrap"</button>
                    {chip_view}
                    <button
                        class="icon-btn tex-btn"
                        title="Refresh linked % notedeck:table blocks from Excel/CSV"
                        on:click=move |_| e_tbl.refresh_tables()
                    >"Tables"</button>
                    <button
                        class="icon-btn tex-btn"
                        title="Delete temporary files: NoteDeck's build cache and, after asking, .aux, .log, .synctex.gz… next to this file (sources, PDFs and .bbl are kept)"
                        on:click=move |_| e_purge.purge()
                    >"Clean"</button>
                    <button class="icon-btn" title="Show this line in the PDF (Ctrl+J)" inner_html=icon("arrowRight", "") on:click=move |_| e_sync.sync_to_pdf()></button>
                    <button
                        class="btn small primary"
                        title="Compile now (Ctrl+Enter)"
                        on:click=move |_| {
                            let me = e_comp.clone();
                            spawn_local(async move { me.compile(true).await });
                        }
                    >"Compile"</button>
                </div>
                <div class="tex-edit-area editor nd-cm-host" node_ref=ed.editor_host_ref></div>
                <ProblemsPanel state=ed.problems on_pick=on_pick/>
            </div>
            <div
                class="split-gutter"
                on:pointerdown=move |e| {
                    if let Some(w) = e_drag.wrap_ref.get_untracked() {
                        drag_gutter(e, w.unchecked_into());
                    }
                }
            ></div>
            <div class="split-preview" node_ref=ed.preview_ref>
                <PdfSurface handle=pdf compact=true extra=extra/>
            </div>
        </div>
    }
}
