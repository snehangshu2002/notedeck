//! Viewers, one per file kind (port of `ui/viewers.js` and `ui/latex.js`).
//!
//! CONTRACT (fixed for all stage-4 agents; change only with the coordinator):
//! - A viewer is a `#[component]` taking `ctx: ViewerCtx`. It renders into the `#viewer`
//!   element the shell provides (the shell sets `class="viewer kind-<kind>"`).
//! - When ready it calls `(ctx.register)(ViewerApi { .. })` once. The shell calls the viewer
//!   only through that API (find bar, save, outline, rename, SyncTeX jumps).
//! - It reports through the ctx callbacks (`on_dirty`, `on_stats`, `on_outline`,
//!   `on_find_count`, `set_status`, `open_file`), never by touching shell state directly.
//! - Cleanup (dropping preview tokens, removing window listeners, aborting work) goes in
//!   `on_cleanup`; the shell unmounts the component when the file or mode changes.
//! - The theme is a signal (`ctx.theme`): react to it instead of a `setTheme` method.
//! - Shared helpers live in `common.rs` (owned by the coordinator). Put anything else
//!   in your own files.

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use leptos::prelude::*;
use notedeck_types::{HeadingItem, WordStats};

pub mod basic;
pub mod common;
pub mod disk;
pub mod docx;
pub mod editor_bridge;
pub mod html;
pub mod latex;
mod latex_bar;
mod latex_doc;
mod latex_find;
mod latex_keys;
mod latex_ui;
pub mod markdown;
pub mod note_links;
pub mod notebook;
pub mod office;
pub mod pdf;
pub mod pptx;
pub mod recent;
pub mod sheet;
pub mod split;
pub mod text;
pub mod text_util;

pub type LocalFuture<T> = Pin<Box<dyn Future<Output = T>>>;

/// Kinds that have an editor (`EDITABLE` in viewers.js).
pub const EDITABLE: &[&str] = &["markdown", "html", "text", "sheet", "latex", "notebook"];

/// Find result shown in the find bar.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FindCount {
    pub current: usize,
    pub total: usize,
}

/// What the shell may ask of the open viewer. Every capability is optional.
#[derive(Clone, Default)]
pub struct ViewerApi {
    /// The toolbar shows Edit/View (viewers.js `canEdit`).
    pub can_edit: bool,
    /// (query, forward, again) -> count. `again` = step to next/previous match of the same query.
    pub find: Option<Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>>>,
    pub clear_find: Option<Rc<dyn Fn()>>,
    /// Ctrl+S / autosave. Resolve Ok(false) when nothing was saved on purpose.
    pub save: Option<SaveFn>,
    /// Outline click: index into the last outline sent through `on_outline`.
    pub jump_to_heading: Option<Rc<dyn Fn(usize)>>,
    /// The open file was renamed or moved (new library-relative path).
    pub set_path: Option<Rc<dyn Fn(String)>>,
    /// Put the caret on a 1-based line (LaTeX problems, SyncTeX inverse search).
    pub goto_line: Option<Rc<dyn Fn(u32)>>,
    /// Editors: how the shell notices and settles changes made to the file outside.
    pub disk: Option<disk::DiskApi>,
}

pub type SaveFn = Rc<dyn Fn() -> LocalFuture<Result<bool, String>>>;
pub type Cb<T> = Rc<dyn Fn(T)>;

/// Everything a viewer gets from the shell (viewers.js `ctx`).
#[derive(Clone)]
pub struct ViewerCtx {
    pub root: u32,
    pub path: String,
    pub kind: String,
    pub edit: bool,
    /// "light" | "dark" (resolved, custom themes give their base).
    pub theme: Signal<String>,
    /// CSS variables a custom theme passes into preview frames (util.js `previewVars`), or None.
    pub preview_vars: Signal<Option<serde_json::Value>>,
    pub has_libreoffice: bool,
    /// Autosave enabled in settings (viewers may debounce their own work with it).
    pub autosave: bool,
    /// The file is in an SSH library: text editors join live co-editing.
    pub remote: bool,
    pub register: Cb<ViewerApi>,
    pub on_dirty: Cb<bool>,
    /// Save through the shell, which shows errors and conflicts.
    pub request_save: Rc<dyn Fn()>,
    pub on_stats: Cb<WordStats>,
    pub on_outline: Cb<Vec<HeadingItem>>,
    pub on_find_count: Cb<FindCount>,
    pub set_status: Cb<String>,
    /// Open another file of the same library in the editor at an optional 1-based line.
    pub open_file: Rc<dyn Fn(String, Option<u32>)>,
    /// What this file's viewer last returned through `keep_view` in the same mode (scroll
    /// position, cursor ...): apply it when ready. None the first time.
    pub saved_view: Option<serde_json::Value>,
    /// Optional: give the shell a function that returns the viewer's state as JSON. It is called
    /// just before the viewer is unmounted. Without one the shell restores plain scroll
    /// positions by itself (see `viewstate.rs`).
    pub keep_view: Cb<Rc<dyn Fn() -> Option<serde_json::Value>>>,
}

impl ViewerCtx {
    /// Restore and remember the cursor and scroll position of a CodeMirror editor. Call once,
    /// after mounting it.
    pub fn track_editor(&self, ed: &editor_bridge::EditorHandle) {
        if let Some(v) = &self.saved_view {
            ed.restore_view(v);
        }
        let ed = ed.clone();
        (self.keep_view)(Rc::new(move || ed.view_state()));
    }
}

/// Pick the viewer for a file kind (viewers.js `openViewer`).
#[component]
pub fn Viewer(ctx: ViewerCtx) -> impl IntoView {
    match (ctx.kind.as_str(), ctx.edit) {
        ("html", false) => html::HtmlView(html::HtmlViewProps { ctx }).into_any(),
        ("html", true) => html::HtmlEditor(html::HtmlEditorProps { ctx }).into_any(),
        ("markdown", false) => markdown::MarkdownView(markdown::MarkdownViewProps { ctx }).into_any(),
        ("markdown", true) => markdown::MarkdownEditor(markdown::MarkdownEditorProps { ctx }).into_any(),
        ("text", _) => text::TextView(text::TextViewProps { ctx }).into_any(),
        ("image", _) => basic::ImageView(basic::ImageViewProps { ctx }).into_any(),
        ("pdf", _) => pdf::PdfFileView(pdf::PdfFileViewProps { ctx }).into_any(),
        ("latex", false) => latex::LatexView(latex::LatexViewProps { ctx }).into_any(),
        ("latex", true) => latex::LatexEditor(latex::LatexEditorProps { ctx }).into_any(),
        ("docx", _) => docx::DocxView(docx::DocxViewProps { ctx }).into_any(),
        ("sheet", _) => sheet::SheetView(sheet::SheetViewProps { ctx }).into_any(),
        ("notebook", _) => notebook::NotebookViewer(notebook::NotebookViewerProps { ctx }).into_any(),
        ("pptx", _) => pptx::PptxView(pptx::PptxViewProps { ctx }).into_any(),
        ("office", _) => office::OfficeView(office::OfficeViewProps { ctx }).into_any(),
        _ => basic::OtherView(basic::OtherViewProps { ctx, message: String::new() }).into_any(),
    }
}

/// Placeholder used by stubs until a viewer is ported.
pub fn not_ported(ctx: &ViewerCtx, what: &str) -> AnyView {
    (ctx.register)(ViewerApi::default());
    let name = crate::util::base_name(&ctx.path).to_string();
    let what = what.to_string();
    view! {
        <div class="empty-state">
            <h2>{name}</h2>
            <p class="muted">{format!("The {what} viewer is not ported to the Rust UI yet.")}</p>
        </div>
    }
    .into_any()
}
