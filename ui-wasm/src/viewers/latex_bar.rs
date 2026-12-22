//! What surrounds the LaTeX source and PDF: the project bar (main document, formatting, build
//! status, layout, more), the contents panel and the notice for files outside the document.

use std::rc::Rc;

use leptos::leptos_dom::helpers::window_event_listener;
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{ExportResult, LatexProject};
use serde_json::json;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use super::latex_doc::{in_project, Doc};
use super::latex_keys::LATEX_TOOLS;
use super::latex_ui::{confirm_box, toast, Diag};
use crate::dialogs::{context_menu, CtxItem};
use crate::tauri::invoke;
use crate::util::{base_name, icon};

#[wasm_bindgen(module = "/src/viewers/latex_glue.js")]
extern "C" {
    #[wasm_bindgen(js_name = copyText, catch)]
    async fn copy_text(text: &str) -> Result<JsValue, JsValue>;
}

/// Which panes are on screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Layout {
    Source,
    Split,
    Pdf,
}

impl Layout {
    pub fn name(self) -> &'static str {
        match self {
            Layout::Source => "source",
            Layout::Split => "split",
            Layout::Pdf => "pdf",
        }
    }

    pub fn from_name(s: &str) -> Self {
        match s {
            "source" => Layout::Source,
            "pdf" => Layout::Pdf,
            _ => Layout::Split,
        }
    }
}

/// What the bar needs of the editor; absent in the read-only view.
#[derive(Clone)]
pub struct EditActions {
    pub tool: Rc<dyn Fn(usize)>,
    pub sync: Rc<dyn Fn()>,
    pub definition: Rc<dyn Fn()>,
    pub tables: Rc<dyn Fn()>,
    pub toggle_wrap: Rc<dyn Fn()>,
    pub wrap: RwSignal<bool>,
    /// The layout on screen (a narrow pane has no split) and how to change it.
    pub layout: Signal<Layout>,
    pub narrow: RwSignal<bool>,
    pub set_layout: Rc<dyn Fn(Layout)>,
}

/// Below the button that was clicked.
fn below(ev: &web_sys::MouseEvent) -> (f64, f64) {
    ev.current_target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .map(|el| {
            let r = el.get_bounding_client_rect();
            (r.left(), r.bottom() + 4.0)
        })
        .unwrap_or_default()
}

pub fn export_pdf(doc: &Rc<Doc>) {
    let (Some(job), Some(main)) = (doc.job(), doc.main()) else {
        toast("There is no PDF yet", "info");
        return;
    };
    let root = doc.ctx.root;
    spawn_local(async move {
        let run = async {
            let mut r: ExportResult = invoke("latex_export", &json!({ "root": root, "main": main, "job": job, "overwrite": false })).await?;
            if !r.written {
                if !confirm_box("Replace PDF?", &format!("“{}” already exists. Replace it with the compiled PDF?", r.path), "Replace").await {
                    return Ok(None);
                }
                r = invoke("latex_export", &json!({ "root": root, "main": main, "job": job, "overwrite": true })).await?;
            }
            Ok::<_, String>(Some(r.path))
        };
        match run.await {
            Ok(Some(p)) => toast(&format!("Saved {p}"), "info"),
            Ok(None) => {}
            Err(e) => toast(&format!("Can't save the PDF: {e}"), "error"),
        }
    });
}

/// Menu of the main document control.
fn main_menu(doc: &Rc<Doc>, p: &LatexProject) -> Vec<CtxItem> {
    let path = doc.path();
    let mut v = Vec::new();
    if let Some(m) = p.main.clone().filter(|m| *m != path) {
        let d = doc.clone();
        v.push(CtxItem::new(&format!("Open {}", base_name(&m)), "tex", move || (d.ctx.open_file)(m.clone(), None)));
        v.push(CtxItem::sep());
    }
    if p.how == "magic" {
        let d = doc.clone();
        v.push(CtxItem::new("Set by “% !TEX root” in this file", "edit", move || (d.ctx.open_file)(d.path(), Some(1))));
        return v;
    }
    let pick = |label: String, on: bool, main: Option<String>| {
        let d = doc.clone();
        CtxItem::new(&label, if on { "tick" } else { "" }, move || d.set_main(main.clone()))
    };
    let auto = p.auto_main.as_deref().map(|m| format!("Automatic ({})", base_name(m))).unwrap_or_else(|| "Automatic".into());
    v.push(pick(auto, p.how == "auto", None));
    let chosen = |m: &str| p.how != "auto" && p.main.as_deref() == Some(m);
    if p.standalone && p.auto_main.as_deref() != Some(path.as_str()) {
        v.push(pick("This file only".into(), chosen(&path), Some(path.clone())));
    }
    // Same names in different folders need the folder.
    let near = p.main.as_deref().or(p.auto_main.as_deref()).unwrap_or(&path).to_string();
    for c in &p.candidates {
        v.push(pick(in_project(&near, c), chosen(c), Some(c.clone())));
    }
    v
}

fn insert_items(tool: &Rc<dyn Fn(usize)>) -> Vec<CtxItem> {
    LATEX_TOOLS
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if t.sep {
                return CtxItem::sep();
            }
            let tool = tool.clone();
            CtxItem::new(t.title.split(" (").next().unwrap_or(t.title), t.icon.unwrap_or(""), move || tool(i))
        })
        .collect()
}

#[component]
pub fn TexBar(doc: Rc<Doc>, #[prop(optional_no_strip)] edit: Option<EditActions>, on_pick: Rc<dyn Fn(Diag)>) -> impl IntoView {
    let outline_open = doc.outline_open;
    let project = doc.project;
    let fmt_ref = NodeRef::<leptos::html::Div>::new();

    let doc_sv = StoredValue::new_local(doc.clone());
    let main_control = move || {
        let p = project.get()?;
        let (label, title) = match &p.main {
            Some(m) if p.how == "auto" => (base_name(m).to_string(), format!("Main document: {m} (found automatically). Click to change it.")),
            Some(m) => (base_name(m).to_string(), format!("Main document: {m}. Click to change it.")),
            None if p.candidates.is_empty() => return None,
            None => ("Choose main file".to_string(), "Choose the document this file belongs to".to_string()),
        };
        Some(view! {
            <button class="tex-main" title=title aria-haspopup="menu" on:click=move |ev| {
                let (x, y) = below(&ev);
                context_menu(x, y, main_menu(&doc_sv.get_value(), &p));
            }>
                <span class="tex-main-icon" inner_html=icon("tex", "")></span>
                <span class="tex-main-name">{label}</span>
                <span class="tex-main-caret" inner_html=icon("chevronDown", "")></span>
            </button>
        })
    };

    let tools = edit.clone().map(|e| {
        let buttons = LATEX_TOOLS
            .iter()
            .enumerate()
            .map(|(i, t)| {
                if t.sep {
                    return view! { <span class="sep"></span> }.into_any();
                }
                let tool = e.tool.clone();
                let on_click = move |_| tool(i);
                match t.icon {
                    Some(name) => view! { <button class="icon-btn" title=t.title aria-label=t.title inner_html=icon(name, "") on:click=on_click></button> }.into_any(),
                    None => view! { <button class="icon-btn tex-btn" title=t.title aria-label=t.title on:click=on_click>{t.text}</button> }.into_any(),
                }
            })
            .collect_view();
        let layout = e.layout;
        view! {
            <div class="tex-fmt" node_ref=fmt_ref hidden=move || layout.get() == Layout::Pdf>
                <span class="sep"></span>
                {buttons}
            </div>
        }
    });

    let (d, pick) = (doc.clone(), on_pick);
    let chip = doc.chip.view(move || match d.problems.first_error() {
        Some(e) => {
            d.problems.open();
            pick(e);
        }
        None => d.problems.toggle(),
    });

    let layouts = edit.clone().map(|e| {
        let narrow = e.narrow;
        let one = move |l: Layout, ic: &'static str, label: &'static str| {
            let (set, cur) = (e.set_layout.clone(), e.layout);
            view! {
                <button
                    class="seg-btn"
                    class:active=move || cur.get() == l
                    aria-pressed=move || if cur.get() == l { "true" } else { "false" }
                    title=label
                    aria-label=label
                    hidden=move || l == Layout::Split && narrow.get()
                    inner_html=icon(ic, "")
                    on:click=move |_| set(l)
                ></button>
            }
        };
        view! {
            <div class="seg tex-layout">
                {one(Layout::Source, "code", "Source only (Ctrl+Alt+1)")}
                {one(Layout::Split, "split", "Source and PDF (Ctrl+Alt+2)")}
                {one(Layout::Pdf, "pdf", "PDF only (Ctrl+Alt+3)")}
            </div>
        }
    });

    let d = doc.clone();
    let has_edit = edit.is_some();
    let more = move |ev: web_sys::MouseEvent| {
        let (x, y) = below(&ev);
        let mut v = Vec::new();
        if let Some(e) = &edit {
            // The formatting buttons are hidden in a narrow pane.
            if fmt_ref.get_untracked().is_some_and(|f| f.client_width() == 0) {
                v.push(CtxItem::submenu("Insert", "plus", insert_items(&e.tool)));
            }
            let f = e.sync.clone();
            v.push(CtxItem::new("Show this line in the PDF", "arrowRight", move || f()).hint("Ctrl+J"));
            let f = e.definition.clone();
            v.push(CtxItem::new("Go to file, label or citation", "link", move || f()).hint("F12"));
            let f = e.toggle_wrap.clone();
            v.push(CtxItem::new("Wrap long lines", if e.wrap.get_untracked() { "tick" } else { "" }, move || f()));
            v.push(CtxItem::sep());
            let f = e.tables.clone();
            v.push(CtxItem::new("Update linked tables", "sheet", move || f()));
        }
        let d1 = d.clone();
        v.push(CtxItem::new("Save the PDF next to the source", "import", move || export_pdf(&d1)));
        let d1 = d.clone();
        v.push(CtxItem::new("Show the compiler log", "text", move || d1.problems.show_log()));
        let d1 = d.clone();
        v.push(CtxItem::new("Delete temporary files and recompile", "trash", move || d1.purge()));
        context_menu(x, y, v);
    };
    let (d_out, d_comp) = (doc.clone(), doc.clone());

    view! {
        <div class="tex-bar">
            <button
                class="icon-btn"
                class:active=move || outline_open.get()
                title="Contents and files of the document (Ctrl+Alt+O)"
                aria-label="Contents and files of the document"
                aria-pressed=move || if outline_open.get() { "true" } else { "false" }
                inner_html=icon("outline", "")
                on:click=move |_| d_out.toggle_outline()
            ></button>
            {main_control}
            {tools}
            <span class="grow"></span>
            {chip}
            <button
                class="btn small"
                title=if has_edit { "Compile now (Ctrl+Enter)" } else { "Compile now" }
                on:click=move |_| {
                    spawn_local(d_comp.clone().compile(true));
                }
            ><span class="tex-compile-icon" inner_html=icon("refresh", "")></span><span class="tex-compile-text">"Compile"</span></button>
            {layouts}
            <button class="icon-btn" title="More" aria-label="More" aria-haspopup="menu" inner_html=icon("more", "") on:click=more></button>
        </div>
    }
}

/// Said plainly above the text: the PDF doesn't show this file.
#[component]
pub fn OutsideNotice(doc: Rc<Doc>) -> impl IntoView {
    let project = doc.project;
    let doc_sv = StoredValue::new_local(doc);
    move || {
        let p = project.get()?;
        let Some(main) = p.main.clone() else {
            return Some(
                view! {
                    <div class="tex-notice" role="status">
                        <span class="tex-notice-text">"This file isn't part of a document: it has no \\documentclass, and there is no main file in its folder or the folders above."</span>
                    </div>
                }
                .into_any(),
            );
        };
        if p.included {
            return None;
        }
        let line = p.include_line.clone().unwrap_or_default();
        let name = base_name(&main).to_string();
        let copied = line.clone();
        Some(
            view! {
                <div class="tex-notice" role="status">
                    <span class="tex-notice-text">{format!("{name} doesn't include this file yet, so the PDF doesn't show it.")}</span>
                    <button class="btn small" title=format!("Adds {line} to {name}") on:click=move |_| doc_sv.get_value().add_include()>{format!("Add to {name}")}</button>
                    <button class="tex-link" title=line on:click=move |_| {
                        let l = copied.clone();
                        spawn_local(async move {
                            match copy_text(&l).await {
                                Ok(_) => toast(&format!("Copied {l}"), "info"),
                                Err(_) => toast("Can't use the clipboard", "error"),
                            }
                        });
                    }>"Copy the line"</button>
                </div>
            }
            .into_any(),
        )
    }
}

/// Contents of the whole document, and the files of the project. `go` opens a place; `cursor` is
/// the line being edited in the open file, to mark where one is.
#[component]
pub fn OutlinePanel(doc: Rc<Doc>, cursor: RwSignal<u32>, go: Rc<dyn Fn(String, u32)>) -> impl IntoView {
    let (outline, open) = (doc.outline, doc.outline_open);
    let show_files = RwSignal::new(crate::util::storage_get("ndTexPanel").as_deref() == Some("files"));
    let tab = move |files: bool| {
        show_files.set(files);
        crate::util::storage_set("ndTexPanel", if files { "files" } else { "contents" });
    };
    // On Escape a panel lying over the text closes.
    let d_close = doc.clone();
    let esc = window_event_listener(leptos::ev::keydown, move |e| {
        let over = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.query_selector(".tex-outline").ok().flatten())
            .is_some_and(|el| el.contains(e.target().and_then(|t| t.dyn_into::<web_sys::Node>().ok()).as_ref()));
        if e.key() == "Escape" && open.get_untracked() && over {
            d_close.toggle_outline();
        }
    });
    on_cleanup(move || esc.remove());
    let d_open = doc.clone();
    spawn_local(async move { d_open.refresh_outline() });

    let doc_sv = StoredValue::new_local(doc.clone());
    let here = Memo::new(move |_| {
        let line = cursor.get();
        let p = doc_sv.with_value(|d| d.path());
        outline.with(|o| o.items.iter().rposition(|h| h.path == p && h.line <= line))
    });
    let go_sv = StoredValue::new_local(go);
    let panel = NodeRef::<leptos::html::Aside>::new();
    // Lying over the text (narrow pane), the panel makes room once something is picked.
    let picked = move || {
        let over = panel.get_untracked().and_then(|el| web_sys::window()?.get_computed_style(&el).ok()?).is_some_and(|s| s.get_property_value("position").is_ok_and(|p| p == "absolute"));
        if over {
            doc_sv.get_value().toggle_outline();
        }
    };
    let contents = move || {
        let items = outline.with(|o| o.items.clone());
        if items.is_empty() {
            return view! { <p class="tex-outline-empty">"No sections yet"</p> }.into_any();
        }
        let base = items.iter().map(|h| h.level).min().unwrap_or(0);
        items
            .into_iter()
            .enumerate()
            .map(|(i, h)| {
                let (path, line) = (h.path.clone(), h.line);
                let depth = h.level - base;
                view! {
                    <button
                        class="tex-outline-item"
                        class:top=depth == 0
                        class:here=move || here.get() == Some(i)
                        style=format!("--depth:{depth}")
                        title=format!("{} ({}:{})", h.text, base_name(&h.path), h.line)
                        on:click=move |_| {
                            picked();
                            (go_sv.get_value())(path.clone(), line);
                        }
                    >{h.text.clone()}</button>
                }
            })
            .collect_view()
            .into_any()
    };
    let files = move || {
        let files = outline.with(|o| o.files.clone());
        let main = files.first().map(|f| f.path.clone()).unwrap_or_default();
        let cur = doc_sv.with_value(|d| d.path());
        let (used, unused): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.kind != "unused");
        let row = |f: notedeck_types::LatexFile, depth: u8| {
            let path = f.path.clone();
            let name = in_project(&main, &f.path);
            let title = if f.missing { format!("{} doesn't exist", f.path) } else { f.path.clone() };
            view! {
                <button
                    class="tex-outline-item file"
                    class:here=f.path == cur
                    class:missing=f.missing
                    disabled=f.missing
                    style=format!("--depth:{depth}")
                    title=title
                    on:click=move |_| {
                        picked();
                        (doc_sv.with_value(|d| d.ctx.open_file.clone()))(path.clone(), None);
                    }
                >
                    <span class="tex-file-name">{name}</span>
                    {f.missing.then(|| view! { <span class="tex-file-note">"missing"</span> })}
                </button>
            }
        };
        let used: Vec<_> = used.into_iter().map(|f| { let d = f.depth.min(1); row(f, d) }).collect();
        let unused: Vec<_> = unused.into_iter().map(|f| row(f, 0)).collect();
        view! {
            {used}
            {(!unused.is_empty()).then(|| view! { <h3 class="tex-outline-group">"Not in the document"</h3> })}
            {unused}
        }
    };
    let d_x = doc.clone();
    view! {
        <aside class="tex-outline" node_ref=panel aria-label="Contents and files of the document" hidden=move || !open.get()>
            <div class="tex-outline-head">
                <button class="tex-tab" class:active=move || !show_files.get() on:click=move |_| tab(false)>"Contents"</button>
                <button class="tex-tab" class:active=move || show_files.get() on:click=move |_| tab(true)>"Files"</button>
                <span class="grow"></span>
                <button class="icon-btn small" title="Close" aria-label="Close" inner_html=icon("x", "") on:click=move |_| d_x.toggle_outline()></button>
            </div>
            <div class="tex-outline-list" hidden=move || show_files.get()>{contents}</div>
            <div class="tex-outline-list" hidden=move || !show_files.get()>{files}</div>
        </aside>
    }
}
