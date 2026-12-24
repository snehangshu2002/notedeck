//! The document a LaTeX pane shows: which main file the open file belongs to, its compiled PDF,
//! status and problems. Shared by the editor and the read-only view (latex.rs).
//!
//! A project has one PDF however many files it has. When a viewer closes, its PDF pane is parked
//! (`PARKED`) with the pages still drawn, and the next file of the same project puts it back, so
//! switching files neither blanks nor moves the preview. The backend tells whether the last build
//! is still up to date (`latex_project`); only then is anything compiled.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use leptos::leptos_dom::helpers::set_timeout;
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{CompileResult, Diagnostic, LatexOutline, LatexProject, SourceLoc};
use serde_json::json;

use super::latex_ui::{diag_error, Chip, ChipState, Problems};
use super::pdf::{ParkedPdf, PdfHandle};
use super::ViewerCtx;
use crate::tauri::{invoke, invoke_bytes, invoke_unit, NoArgs};
use crate::util::{base_name, storage_get, storage_set, toast};

const FIRST_RUN_TEXT: &str = "Downloading LaTeX packages (first time only, may take a few minutes)…";
/// Projects whose pane is kept for the way back, and for how long.
const MAX_PARKED: usize = 2;
const PARK_FOR: Duration = Duration::from_secs(300);
/// Without a key for this long, typing has paused. Longer than `QUICK_DELAY` in latex.rs, so that the
/// next build has started by then if there is newer text.
const TYPING_PAUSE_MS: f64 = 1000.0;
const VIEWS_KEY: &str = "ndTexViews";

thread_local! {
    /// Asked once per app session (`latex_first_run`); Some(false) once Tectonic has run.
    static FIRST_RUN: Cell<Option<bool>> = const { Cell::new(None) };
    static PARKED: RefCell<Vec<Parked>> = const { RefCell::new(Vec::new()) };
    static PARK_ID: Cell<u32> = const { Cell::new(0) };
}

async fn first_run_pending() -> bool {
    if let Some(v) = FIRST_RUN.with(|f| f.get()) {
        return v;
    }
    let v = invoke::<_, bool>("latex_first_run", &NoArgs {}).await.unwrap_or(false);
    FIRST_RUN.with(|f| f.set(Some(v)));
    v
}

/// The PDF on screen.
#[derive(Clone, Default)]
struct Shown {
    main: String,
    job: String,
    stamp: u64,
    /// Files of that document.
    files: Vec<String>,
}

struct Parked {
    id: u32,
    root: u32,
    shown: Shown,
    pdf: ParkedPdf,
    /// The bar as it was, so it doesn't flicker either.
    project: Option<LatexProject>,
    chip: ChipState,
    outline: LatexOutline,
}

pub fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// `path` without the folder of the main file, as the project's files are named in it.
pub fn in_project(main: &str, path: &str) -> String {
    let dir = dir_of(main);
    path.strip_prefix(dir).filter(|_| !dir.is_empty()).and_then(|p| p.strip_prefix('/')).unwrap_or(path).to_string()
}

/// The parked pane that most likely shows the document of `path`.
fn take_parked(root: u32, path: &str) -> Option<Parked> {
    PARKED.with(|p| {
        let mut p = p.borrow_mut();
        let at = p.iter().rposition(|x| x.root == root && x.shown.files.iter().any(|f| f == path)).or_else(|| {
            // A file the document doesn't include yet, in the project's folder.
            p.iter().rposition(|x| {
                let dir = dir_of(&x.shown.main);
                x.root == root && (dir.is_empty() || path.starts_with(&format!("{dir}/")))
            })
        })?;
        Some(p.remove(at))
    })
}

fn park(root: u32, shown: Shown, pdf: ParkedPdf, project: Option<LatexProject>, chip: ChipState, outline: LatexOutline) {
    let id = PARK_ID.with(|i| {
        i.set(i.get() + 1);
        i.get()
    });
    PARKED.with(|p| {
        let mut p = p.borrow_mut();
        p.retain(|x| x.root != root || x.shown.main != shown.main);
        p.push(Parked { id, root, shown, pdf, project, chip, outline });
        if p.len() > MAX_PARKED {
            p.remove(0);
        }
    });
    // Drawn pages take a lot of memory: let go of a project that isn't coming back.
    set_timeout(move || PARKED.with(|p| p.borrow_mut().retain(|x| x.id != id)), PARK_FOR);
}

/// Reader's place in each document, kept across restarts.
fn stored_views() -> serde_json::Map<String, serde_json::Value> {
    storage_get(VIEWS_KEY).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn store_view(root: u32, main: &str, view: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(view) else { return };
    let mut all = stored_views();
    let key = format!("{root}:{main}");
    if all.len() >= 40 && !all.contains_key(&key) {
        all.clear();
    }
    all.insert(key, v);
    storage_set(VIEWS_KEY, &serde_json::Value::Object(all).to_string());
}

/// The outline is shown unless it was turned off.
fn outline_wanted() -> bool {
    storage_get("ndTexOutline").as_deref() != Some("0")
}

pub struct Doc {
    pub ctx: ViewerCtx,
    pub pdf: PdfHandle,
    pub path: RefCell<String>,
    /// The document of the open file; None until the backend has answered.
    pub project: RwSignal<Option<LatexProject>>,
    pub chip: Chip,
    pub problems: Problems,
    pub has_pdf: RwSignal<bool>,
    pub outline: RwSignal<LatexOutline>,
    pub outline_open: RwSignal<bool>,
    /// The outline has no room beside the text and would lie over it.
    outline_over: Cell<bool>,
    outline_seq: Cell<u32>,
    shown: RefCell<Option<Shown>>,
    /// Text of the editor when it isn't saved; None when the file on disk is current.
    unsaved: RefCell<Rc<dyn Fn() -> Option<String>>>,
    /// Gets the problems of every build.
    on_problems: RefCell<Rc<dyn Fn(&[Diagnostic])>>,
    destroyed: Cell<bool>,
    /// The newest request wins.
    seq: Cell<u32>,
    /// When the text was last changed (ms).
    edited_at: Cell<f64>,
}

impl Doc {
    pub fn new(ctx: &ViewerCtx) -> Rc<Self> {
        let pdf = PdfHandle::new();
        pdf.set_on_find(ctx.on_find_count.clone());
        let me = Rc::new(Doc {
            ctx: ctx.clone(),
            pdf: pdf.clone(),
            path: RefCell::new(ctx.path.clone()),
            project: RwSignal::new(None),
            chip: Chip::new(),
            problems: Problems::new(),
            has_pdf: RwSignal::new(false),
            outline: RwSignal::new(LatexOutline::default()),
            outline_open: RwSignal::new(outline_wanted()),
            outline_over: Cell::new(false),
            outline_seq: Cell::new(0),
            shown: RefCell::new(None),
            unsaved: RefCell::new(Rc::new(|| None)),
            on_problems: RefCell::new(Rc::new(|_| {})),
            destroyed: Cell::new(false),
            seq: Cell::new(0),
            edited_at: Cell::new(0.0),
        });
        if let Some(p) = take_parked(ctx.root, &ctx.path) {
            pdf.adopt(p.pdf);
            *me.shown.borrow_mut() = Some(p.shown);
            // Until the backend answers; `% !TEX root` and the like belong to the other file.
            me.project.set(p.project.map(|p| LatexProject { included: true, standalone: false, include_line: None, ..p }));
            me.chip.restore(p.chip);
            me.outline.set(p.outline);
            me.has_pdf.set(true);
        }
        {
            let me = Rc::downgrade(&me);
            pdf.set_on_view(Rc::new(move |v| {
                let Some(me) = me.upgrade() else { return };
                let main = me.shown.borrow().as_ref().map(|s| s.main.clone());
                if let Some(m) = main {
                    store_view(me.ctx.root, &m, &v);
                }
            }));
        }
        {
            let me = Rc::downgrade(&me);
            pdf.set_park(move |p| {
                let Some(me) = me.upgrade() else { return };
                let shown = me.shown.borrow_mut().take();
                if let Some(s) = shown {
                    let project = me.project.try_get_untracked().flatten().filter(|p| p.main.as_ref() == Some(&s.main));
                    park(me.ctx.root, s, p, project, me.chip.state(), me.outline.try_get_untracked().unwrap_or_default());
                }
            });
        }
        me
    }

    pub fn set_hooks(&self, unsaved: Rc<dyn Fn() -> Option<String>>, on_problems: Rc<dyn Fn(&[Diagnostic])>) {
        *self.unsaved.borrow_mut() = unsaved;
        *self.on_problems.borrow_mut() = on_problems;
    }

    pub fn path(&self) -> String {
        self.path.borrow().clone()
    }

    fn unsaved(&self) -> Option<String> {
        let f = self.unsaved.borrow().clone();
        f()
    }

    /// The document of the open file includes it, as far as is known.
    pub fn included(&self) -> bool {
        self.project.try_with_untracked(|p| p.as_ref().is_none_or(|p| p.included)).unwrap_or(false)
    }

    pub fn main(&self) -> Option<String> {
        self.project.try_with_untracked(|p| p.as_ref().and_then(|p| p.main.clone())).flatten()
    }

    /// Build id of the document, once there is a PDF.
    pub fn job(&self) -> Option<String> {
        self.shown.borrow().as_ref().map(|s| s.job.clone())
    }

    fn next(&self) -> u32 {
        self.seq.set(self.seq.get() + 1);
        self.seq.get()
    }

    /// The text was changed just now.
    pub fn edited(&self) {
        self.edited_at.set(js_sys::Date::now());
    }

    /// Wait until typing pauses: loading and drawing a PDF holds up the keys typed meanwhile.
    async fn typing_paused(&self) {
        loop {
            let left = self.edited_at.get() + TYPING_PAUSE_MS - js_sys::Date::now();
            // More than the pause itself: the clock was set back.
            if self.destroyed.get() || left <= 0.0 || left > TYPING_PAUSE_MS {
                return;
            }
            crate::util::sleep(left.ceil() as u64).await;
        }
    }

    fn live(&self, seq: u32) -> bool {
        !self.destroyed.get() && self.seq.get() == seq
    }

    /// Load the PDF of `job` unless it is on screen already.
    async fn show_pdf(&self, main: &str, job: &str, stamp: u64, files: Option<Vec<String>>) -> Result<(), String> {
        let old = self.shown.borrow().clone();
        if let Some(s) = self.shown.borrow_mut().as_mut().filter(|s| s.main == main) {
            if let Some(f) = &files {
                s.files = f.clone();
            }
        }
        if old.as_ref().is_some_and(|s| s.job == job && s.stamp == stamp) {
            return Ok(());
        }
        let bytes = invoke_bytes("latex_pdf", &json!({ "job": job })).await?;
        if self.destroyed.get() {
            return Ok(());
        }
        if old.as_ref().is_none_or(|s| s.main != main) {
            // Another document: open it where it was left, not where this one is.
            let view = stored_views().get(&format!("{}:{main}", self.ctx.root)).map(|v| v.to_string());
            self.pdf.set_view(view.as_deref().unwrap_or(r#"{"scale":"page-width","top":0,"left":0,"width":0,"page":1,"y":0}"#));
        }
        if self.pdf.reload(&bytes).await?.is_some() && !self.destroyed.get() {
            let files = files.or_else(|| old.filter(|s| s.main == main).map(|s| s.files)).unwrap_or_default();
            *self.shown.borrow_mut() = Some(Shown { main: main.into(), job: job.into(), stamp, files });
            self.has_pdf.try_set(true);
        }
        Ok(())
    }

    /// No PDF of the right document to show.
    fn show_nothing(&self, text: &str) {
        self.shown.borrow_mut().take();
        self.has_pdf.try_set(false);
        self.pdf.clear();
        self.pdf.set_placeholder(text);
    }

    /// Find the document of the open file, show what is built of it, and compile if that is out of
    /// date. Called when the file opens, is saved, and when the main file changes.
    pub async fn open(self: Rc<Self>) {
        let my = self.next();
        if self.shown.borrow().is_none() {
            self.chip.busy("Loading…");
        }
        let content = self.unsaved();
        let r: Result<LatexProject, String> = invoke("latex_project", &json!({ "root": self.ctx.root, "path": self.path(), "content": content })).await;
        if self.destroyed.get() {
            return;
        }
        let p = match r {
            Ok(p) => p,
            Err(e) => {
                if self.live(my) {
                    self.fail(&e);
                }
                return;
            }
        };
        self.project.try_set(Some(p.clone()));
        self.refresh_outline();
        let Some(main) = p.main.clone() else {
            self.chip.clear();
            self.report(&[], "", "");
            self.show_nothing("No document to show");
            return;
        };
        self.typing_paused().await;
        if !self.live(my) {
            return;
        }
        if p.has_pdf {
            if let Err(e) = self.show_pdf(&main, &p.job, p.stamp, Some(p.files.clone())).await {
                self.show_nothing(&e);
            }
        } else if self.shown.borrow().as_ref().is_none_or(|s| s.main != main) {
            self.show_nothing("Compiling…");
        }
        if !self.live(my) {
            return;
        }
        match p.result.filter(|_| p.fresh) {
            Some(r) => {
                self.report(&r.diagnostics, &r.log, &main);
                self.done(&r);
            }
            None => self.compile(true).await,
        }
    }

    fn report(&self, d: &[Diagnostic], log: &str, main: &str) {
        self.problems.show(d.to_vec(), log, main);
        let f = self.on_problems.borrow().clone();
        f(d);
    }

    fn fail(&self, e: &str) {
        self.report(&[diag_error(e.to_string())], "", "");
        self.chip.fail("Can't compile", e);
        if self.shown.borrow().is_none() {
            self.pdf.set_placeholder("No PDF yet. The problem is listed under the text.");
        }
    }

    /// Status chip after a build.
    fn done(&self, r: &CompileResult) {
        let errors = r.diagnostics.iter().filter(|d| d.severity == "error").count();
        let warnings = r.diagnostics.len() - errors;
        let took = format!("{} compiled with {} in {:.1} s", base_name(&r.main), r.engine, r.ms as f64 / 1000.0);
        let n = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        if errors > 0 || !r.ok {
            let old = match (r.updated, self.shown.borrow().is_some()) {
                (true, _) => " The PDF was made in spite of them, so parts of it can be wrong.",
                (false, true) => " The PDF is from an earlier build.",
                (false, false) => "",
            };
            self.chip.fail(&n(errors.max(1), "error"), &format!("Go to the first error.{old}"));
        } else if warnings > 0 {
            self.chip.ok(&n(warnings, "warning"), &format!("{took}. Show the warnings."));
        } else {
            self.chip.ok("Up to date", &took);
        }
    }

    /// Compile the document, with the unsaved text of the open file.
    pub async fn compile(self: Rc<Self>, full: bool) {
        let my = self.next();
        // The outline follows the text without waiting for the build.
        self.refresh_outline();
        let first = first_run_pending().await;
        self.chip.busy(if first { FIRST_RUN_TEXT } else { "Compiling…" });
        let path = self.path();
        let res: Result<CompileResult, String> = async {
            let content = match self.unsaved() {
                Some(t) => t,
                None => super::text_util::read_text(self.ctx.root, &path).await?,
            };
            invoke("latex_compile", &json!({ "root": self.ctx.root, "path": path, "content": content, "full": full })).await
        }
        .await;
        let r = match res {
            Ok(r) => r,
            Err(e) => {
                if self.live(my) {
                    self.fail(&e);
                }
                return;
            }
        };
        if r.engine == "tectonic" {
            FIRST_RUN.with(|f| f.set(Some(false)));
        }
        self.typing_paused().await;
        if !self.live(my) {
            return;
        }
        if r.cancelled {
            // By another window or "Clean"; a newer request of this one would not be `live`.
            self.chip.clear();
            return;
        }
        if let Some(n) = &r.notice {
            (self.ctx.set_status)(n.clone());
        }
        self.report(&r.diagnostics, &r.log, &r.main);
        if r.has_pdf {
            if let Err(e) = self.show_pdf(&r.main, &r.job, r.stamp, None).await {
                if self.shown.borrow().is_none() {
                    self.pdf.set_placeholder(&e);
                }
            }
        } else if self.shown.borrow().as_ref().is_none_or(|s| s.main != r.main) {
            self.show_nothing("No PDF yet. Fix the problems listed under the text.");
        }
        if !self.live(my) {
            return;
        }
        self.done(&r);
        // The build tells more than the sources: includes written with macros, a new root comment.
        if full || self.main().as_deref() != Some(r.main.as_str()) {
            self.refresh_project().await;
        }
        self.refresh_outline();
    }

    /// Ask again which document this is, without touching the PDF.
    async fn refresh_project(&self) {
        let args = json!({ "root": self.ctx.root, "path": self.path(), "content": self.unsaved() });
        if let Ok(p) = invoke::<_, LatexProject>("latex_project", &args).await {
            if let Some(s) = self.shown.borrow_mut().as_mut().filter(|s| p.main.as_ref() == Some(&s.main)) {
                s.files = p.files.clone();
            }
            if self.project.try_with_untracked(|old| old.as_ref() != Some(&p)) == Some(true) {
                self.project.try_set(Some(p));
            }
        }
    }

    pub fn refresh_outline(self: &Rc<Self>) {
        if self.outline_open.try_get_untracked() != Some(true) {
            return;
        }
        let args = json!({ "root": self.ctx.root, "path": self.path(), "content": self.unsaved() });
        let out = self.outline;
        let my = self.outline_seq.get() + 1;
        self.outline_seq.set(my);
        let me = self.clone();
        spawn_local(async move {
            if let Ok(o) = invoke::<_, LatexOutline>("latex_outline", &args).await {
                // A newer request has the newer text.
                if me.outline_seq.get() == my && out.try_with_untracked(|old| *old != o) == Some(true) {
                    out.try_set(o);
                }
            }
        });
    }

    pub fn toggle_outline(self: &Rc<Self>) {
        let on = !self.outline_open.get_untracked();
        self.outline_open.set(on);
        // Over the text it is only open for a moment: that says nothing about wide panes.
        if !self.outline_over.get() {
            storage_set("ndTexOutline", if on { "1" } else { "0" });
        }
        self.refresh_outline();
    }

    /// The pane has become too narrow for the outline beside the text, or wide enough again.
    pub fn set_outline_over(self: &Rc<Self>, over: bool) {
        if self.outline_over.replace(over) != over {
            let on = !over && outline_wanted();
            if self.outline_open.try_get_untracked().is_some_and(|old| old != on) {
                self.outline_open.set(on);
                self.refresh_outline();
            }
        }
    }

    pub fn outline_over(&self) -> bool {
        self.outline_over.get()
    }

    /// Choose the main file (None: automatic; the file itself: "this file only").
    pub fn set_main(self: &Rc<Self>, main: Option<String>) {
        let me = self.clone();
        spawn_local(async move {
            match invoke_unit("latex_set_main", &json!({ "root": me.ctx.root, "path": me.path(), "main": main })).await {
                Ok(()) => me.open().await,
                Err(e) => toast(&format!("Can't change the main document: {e}"), "error"),
            }
        });
    }

    /// Add the open file to the main file.
    pub fn add_include(self: &Rc<Self>) {
        let me = self.clone();
        spawn_local(async move {
            let Some(main) = me.main() else { return };
            match invoke::<_, SourceLoc>("latex_add_include", &json!({ "root": me.ctx.root, "main": main, "path": me.path() })).await {
                Ok(loc) => {
                    toast(&format!("Added to {} (line {})", base_name(&loc.path), loc.line), "info");
                    me.open().await;
                }
                Err(e) => toast(&format!("Can't add the file: {e}"), "error"),
            }
        });
    }

    /// "Clean": remove the build cache and the .aux/.log/... files next to the source, and build again.
    pub fn purge(self: &Rc<Self>) {
        let me = self.clone();
        spawn_local(async move {
            let job = me.project.with_untracked(|p| p.as_ref().map(|p| p.job.clone())).filter(|j| !j.is_empty());
            let (root, path, main) = (me.ctx.root, me.path(), me.main());
            let files = match invoke::<_, Vec<String>>("latex_aux_files", &json!({ "root": root, "path": path, "main": main })).await {
                Ok(f) => f,
                Err(e) => return toast(&format!("Can't list the temporary files: {e}"), "error"),
            };
            if !files.is_empty() {
                let msg = format!("These files will be permanently deleted: {}", files.join(", "));
                if !crate::dialogs::confirm_box("Delete temporary files?", &msg, "Delete files", true).await {
                    return;
                }
            }
            match invoke::<_, u32>("latex_purge", &json!({ "root": root, "path": path, "main": main, "job": job, "files": files })).await {
                Ok(n) => {
                    toast(&format!("Removed {n} temporary file{}", if n == 1 { "" } else { "s" }), "info");
                    me.compile(true).await;
                }
                Err(e) => toast(&format!("Can't delete the temporary files: {e}"), "error"),
            }
        });
    }

    /// SyncTeX: show a source line in the PDF.
    pub fn show_line(self: &Rc<Self>, path: String, line: u32) {
        let Some(job) = self.job() else {
            toast("There is no PDF yet", "info");
            return;
        };
        let me = self.clone();
        spawn_local(async move {
            match invoke::<_, Option<notedeck_types::PdfLoc>>("latex_forward", &json!({ "root": me.ctx.root, "job": job, "path": path, "line": line })).await {
                Ok(Some(l)) => {
                    me.pdf.show_location(l.page, l.x, l.y, l.width, l.height);
                }
                Ok(None) => toast("This line has no position in the PDF", "info"),
                Err(e) => toast(&e, "error"),
            }
        });
    }

    /// Where the `\ref`, `\cite` or `\input` target (`latex_keys::target_at`) is.
    pub async fn find_target(&self, kind: &str, name: &str) -> Option<SourceLoc> {
        let args = json!({ "root": self.ctx.root, "path": self.path(), "content": self.unsaved(), "kind": kind, "name": name });
        match invoke::<_, Option<SourceLoc>>("latex_target", &args).await {
            Ok(Some(l)) => Some(l),
            Ok(None) => {
                toast(&format!("“{name}” was not found in this project"), "info");
                None
            }
            Err(e) => {
                toast(&e, "error");
                None
            }
        }
    }

    /// A build under way is left to finish: the next file of the project will show it, and a newer
    /// request for the same document cancels it anyway.
    pub fn destroy(&self) {
        self.destroyed.set(true);
        self.pdf.destroy();
    }
}
