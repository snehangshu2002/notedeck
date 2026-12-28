//! What surrounds the LaTeX source and PDF: the project bar (main document, formatting, build
//! status, layout, more), the outline panel and the notice for files outside the document.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use leptos::leptos_dom::helpers::window_event_listener;
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{ExportResult, LatexHeading, LatexProject};
use serde_json::json;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use super::latex_doc::{in_project, Doc};
use super::latex_keys::LATEX_TOOLS;
use super::latex_ui::{Diag};
use crate::dialogs::{context_menu, CtxItem};
use crate::tauri::invoke;
use crate::util::{base_name, icon, toast};

#[wasm_bindgen(module = "/src/viewers/latex_glue.js")]
extern "C" {
    #[wasm_bindgen(js_name = copyText, catch)]
    async fn copy_text(text: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = observeWidth)]
    fn observe_width(el: &web_sys::Element, cb: &Closure<dyn FnMut(f64)>) -> js_sys::Function;
}

/// Up to this width the outline lies over the text (the container query in app.css).
const OVER_WIDTH: f64 = 620.0;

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
                if !crate::dialogs::confirm_box("Replace PDF?", &format!("“{}” already exists. Replace it with the compiled PDF?", r.path), "Replace", false).await {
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
    // A single file: no main file to choose, and nothing is written beside it.
    let loose = doc.ctx.root >= notedeck_types::LOOSE_ROOT;
    let main_control = move || {
        let p = project.get()?;
        if loose {
            return None;
        }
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
        if !loose {
            let d1 = d.clone();
            v.push(CtxItem::new("Save the PDF next to the source", "import", move || export_pdf(&d1)));
        }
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
                title="File outline (Ctrl+Alt+O)"
                aria-label="File outline"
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
        if p.included || doc_sv.get_value().ctx.root >= notedeck_types::LOOSE_ROOT {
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

/// An entry of the outline tree.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Node {
    /// Stays the same while the text around it changes (`with_ids`).
    id: u32,
    /// Index of the entry it is under.
    parent: Option<usize>,
    depth: usize,
    /// Has entries under it.
    branch: bool,
    text: String,
    path: String,
}

thread_local! {
    /// Folded entries, kept when another file of the project is opened.
    static FOLDED: RefCell<HashSet<u32>> = RefCell::new(HashSet::new());
    /// The last outline of each document (root, main file) with the ids of its entries.
    static IDS: RefCell<HashMap<(u32, String), Vec<(LatexHeading, u32)>>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<u32> = const { Cell::new(1) };
}

/// Give the headings ids, reusing those of the last outline: headings that are still there keep
/// theirs, and so does one whose title is being typed.
fn with_ids(old: &[(LatexHeading, u32)], new: &[LatexHeading], mut next: impl FnMut() -> u32) -> Vec<(LatexHeading, u32)> {
    let same = |a: &LatexHeading, b: &LatexHeading| a.level == b.level && a.text == b.text && a.path == b.path;
    let head = old.iter().zip(new).take_while(|((o, _), n)| same(o, n)).count();
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|((o, _), n)| same(o, n)).count();
    let mut rest: Vec<_> = old[head..old.len() - tail].iter().collect();
    // As many as before in between: renamed in place, or moved.
    let paired = rest.len() == new.len() - head - tail;
    let mut ids: Vec<Option<u32>> = vec![None; new.len()];
    for i in 0..new.len() {
        if i < head {
            ids[i] = Some(old[i].1);
        } else if i >= new.len() - tail {
            ids[i] = Some(old[old.len() - (new.len() - i)].1);
        } else if let Some(at) = rest.iter().position(|(o, _)| same(o, &new[i])) {
            ids[i] = Some(rest.remove(at).1);
        }
    }
    for i in head..new.len() - tail {
        if ids[i].is_none() && paired {
            let was = old[i].1;
            if let Some(at) = rest.iter().position(|(_, id)| *id == was) {
                ids[i] = Some(rest.remove(at).1);
            }
        }
    }
    new.iter().cloned().zip(ids).map(|(h, id)| (h, id.unwrap_or_else(&mut next))).collect()
}

/// The tree of the headings: each is under the nearest one before it of a higher level, so a
/// skipped level leaves no gap.
fn tree_of(items: &[(LatexHeading, u32)]) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::with_capacity(items.len());
    let mut open: Vec<usize> = Vec::new();
    for (i, (h, id)) in items.iter().enumerate() {
        while open.last().is_some_and(|p| items[*p].0.level >= h.level) {
            open.pop();
        }
        let parent = open.last().copied();
        if let Some(p) = parent {
            out[p].branch = true;
        }
        out.push(Node { id: *id, parent, depth: open.len(), branch: false, text: h.text.clone(), path: h.path.clone() });
        open.push(i);
    }
    out
}

/// The outermost folded entry above `i`, or `i` itself when it can be seen.
fn visible(tree: &[Node], folded: &HashSet<u32>, i: usize) -> usize {
    let (mut shown, mut at) = (i, i);
    while let Some(p) = tree.get(at).and_then(|n| n.parent) {
        if folded.contains(&tree[p].id) {
            shown = p;
        }
        at = p;
    }
    shown
}

/// Scroll the list, and nothing else, until the row of entry `id` can be seen.
fn reveal_row(list: &web_sys::Element, id: u32) {
    let Ok(Some(row)) = list.query_selector(&format!("[data-id='{id}']")) else { return };
    let (l, r) = (list.get_bounding_client_rect(), row.get_bounding_client_rect());
    if l.height() <= 0.0 || r.height() <= 0.0 {
        return;
    }
    let by = if r.top() < l.top() {
        r.top() - l.top() - 24.0
    } else if r.bottom() > l.bottom() {
        r.bottom() - l.bottom() + 24.0
    } else {
        return;
    };
    list.set_scroll_top(list.scroll_top() + by as i32);
}

/// Outline of the whole document, and the files of the project. `go` opens a place; `cursor` is
/// the line being edited in the open file, to mark where one is.
#[component]
pub fn OutlinePanel(doc: Rc<Doc>, cursor: RwSignal<u32>, go: Rc<dyn Fn(String, u32)>) -> impl IntoView {
    let (outline, open) = (doc.outline, doc.outline_open);
    let show_files = RwSignal::new(crate::util::storage_get("ndTexPanel").as_deref() == Some("files"));
    let tab = move |files: bool| {
        show_files.set(files);
        crate::util::storage_set("ndTexPanel", if files { "files" } else { "contents" });
    };
    let panel = NodeRef::<leptos::html::Aside>::new();
    // On Escape the panel closes.
    let d_close = doc.clone();
    let esc = window_event_listener(leptos::ev::keydown, move |e| {
        let inside = panel.get_untracked().is_some_and(|el| el.contains(e.target().and_then(|t| t.dyn_into::<web_sys::Node>().ok()).as_ref()));
        if e.key() == "Escape" && open.get_untracked() && inside {
            d_close.toggle_outline();
        }
    });
    on_cleanup(move || esc.remove());
    let d_open = doc.clone();
    spawn_local(async move { d_open.refresh_outline() });

    // In a narrow pane it would lie over the text, so there it opens only when asked for.
    let watch: StoredValue<Option<(js_sys::Function, Closure<dyn FnMut(f64)>)>, LocalStorage> = StoredValue::new_local(None);
    let d_width = doc.clone();
    panel.on_load(move |el| {
        crate::util::request_frame(move || {
            let Some(body) = el.parent_element() else { return };
            let cb = Closure::<dyn FnMut(f64)>::new(move |w: f64| d_width.set_outline_over(w <= OVER_WIDTH));
            let stop = observe_width(&body, &cb);
            if let Some((stop, _)) = watch.try_set_value(Some((stop, cb))).flatten() {
                let _ = stop.call0(&JsValue::NULL); // closed meanwhile
            }
        });
    });
    on_cleanup(move || {
        if let Some((stop, _cb)) = watch.try_update_value(|w| w.take()).flatten() {
            let _ = stop.call0(&JsValue::NULL);
        }
    });

    let doc_sv = StoredValue::new_local(doc.clone());
    let root = doc.ctx.root;
    // (entries, line of each). The lines change with every line typed, the entries rarely.
    let tree = Memo::new(move |_| {
        outline.with(|o| {
            let main = o.files.first().map(|f| f.path.clone()).unwrap_or_default();
            IDS.with_borrow_mut(|all| {
                let known = all.entry((root, main)).or_default();
                *known = with_ids(known, &o.items, || NEXT_ID.replace(NEXT_ID.get() + 1));
                tree_of(known)
            })
        })
    });
    let folded = RwSignal::new(FOLDED.with_borrow(|f| f.clone()));
    let fold = move |id: u32| {
        folded.update(|f| {
            if !f.remove(&id) {
                f.insert(id);
            }
        });
        FOLDED.set(folded.get_untracked());
    };
    let rows = Memo::new(move |_| tree.with(|t| folded.with(|f| (0..t.len()).filter(|i| visible(t, f, *i) == *i).map(|i| t[i].clone()).collect::<Vec<_>>())));
    let closed = RwSignal::new(crate::util::storage_get("ndTexOutlineFolded").as_deref() == Some("1"));

    // The section being edited, and the row that stands for it.
    let at = Memo::new(move |_| {
        let line = cursor.get();
        let p = doc_sv.with_value(|d| d.path());
        outline.with(|o| {
            let own = o.items.iter().rposition(|h| h.path == p && h.line <= line);
            // The top of an included file belongs to the section before it.
            own.or_else(|| o.items.iter().position(|h| h.path == p).filter(|_| line > 0 && o.files.first().is_some_and(|m| m.path != p))?.checked_sub(1))
        })
    });
    let here = Memo::new(move |_| {
        let i = at.get()?;
        tree.with(|t| folded.with(|f| t.get(visible(t, f, i)).map(|n| n.id)))
    });
    let list = NodeRef::<leptos::html::Div>::new();
    let at_id = Memo::new(move |_| at.get().and_then(|i| tree.with(|t| t.get(i).map(|n| n.id))));
    // Not on folding: the row that was clicked must stay under the pointer.
    Effect::new(move |_| {
        let shown = at_id.get().is_some() && open.get() && !show_files.get() && !closed.get();
        if shown {
            crate::util::request_frame(move || {
                if let (Some(Some(id)), Some(Some(el))) = (here.try_get_untracked(), list.try_get_untracked()) {
                    reveal_row(&el, id);
                }
            });
        }
    });

    let go_sv = StoredValue::new_local(go);
    // Lying over the text (narrow pane), the panel makes room once something is picked.
    let picked = move || {
        let d = doc_sv.get_value();
        if d.outline_over() {
            d.toggle_outline();
        }
    };
    let open_entry = move |id: u32| {
        let i = tree.with_untracked(|t| t.iter().position(|n| n.id == id));
        let place = i.and_then(|i| outline.with_untracked(|o| o.items.get(i).map(|h| (h.path.clone(), h.line))));
        if let Some((path, line)) = place {
            picked();
            (go_sv.get_value())(path, line);
        }
    };
    let row = move |n: Node| {
        let (id, depth) = (n.id, n.depth);
        let is_open = move || !folded.with(|f| f.contains(&id));
        let label = n.text.clone();
        view! {
            <div class="tex-outline-row" role="listitem" attr:aria-level=(depth + 1).to_string() class:here=move || here.get() == Some(id) style=format!("--depth:{depth}") data-id=id>
                {if n.branch {
                    view! {
                        <button
                            class="tex-outline-twisty"
                            class:open=is_open
                            aria-expanded=move || if is_open() { "true" } else { "false" }
                            aria-label=format!("Entries under {label}")
                            inner_html=icon("chevron", "")
                            on:click=move |_| fold(id)
                        ></button>
                    }.into_any()
                } else {
                    view! { <span class="tex-outline-twisty"></span> }.into_any()
                }}
                <button
                    class="tex-outline-title"
                    title=format!("{} ({})", n.text, base_name(&n.path))
                    aria-current=move || (here.get() == Some(id)).then_some("location")
                    on:click=move |_| open_entry(id)
                >{n.text.clone()}</button>
            </div>
        }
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
        <aside class="tex-outline" node_ref=panel aria-label="Outline and files of the document" hidden=move || !open.get()>
            <div class="tex-outline-head">
                <button class="tex-tab" class:active=move || !show_files.get() on:click=move |_| tab(false)>"Outline"</button>
                <button class="tex-tab" class:active=move || show_files.get() on:click=move |_| tab(true)>"Files"</button>
                <span class="grow"></span>
                <button class="icon-btn small" title="Close" aria-label="Close" inner_html=icon("x", "") on:click=move |_| d_x.toggle_outline()></button>
            </div>
            <button
                class="tex-outline-fold"
                hidden=move || show_files.get()
                aria-expanded=move || if closed.get() { "false" } else { "true" }
                on:click=move |_| {
                    closed.update(|c| *c = !*c);
                    crate::util::storage_set("ndTexOutlineFolded", if closed.get_untracked() { "1" } else { "0" });
                }
            ><span class="tex-outline-twisty" class:open=move || !closed.get() inner_html=icon("chevron", "")></span>"File outline"</button>
            <div class="tex-outline-list" node_ref=list role="list" aria-label="File outline" hidden=move || show_files.get() || closed.get()>
                <For each=move || rows.get() key=|n| n.clone() children=row/>
                {move || (outline.with(|o| !o.files.is_empty() && o.items.is_empty())).then(|| view! { <p class="tex-outline-empty">"No sections yet"</p> })}
            </div>
            <div class="tex-outline-list" hidden=move || !show_files.get()>{files}</div>
        </aside>
    }
}
