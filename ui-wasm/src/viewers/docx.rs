//! Word viewer (port of `viewers.js` `docxView`). OWNER: documents agent.
//!
//! `render_docx` returns sanitized, escaped HTML (no scripts, whitelisted inline styles), so it is
//! inserted as is. Images are served by the notefile protocol under `token` until `drop_preview`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use leptos::html;
use leptos::prelude::*;
use notedeck_types::{DocxPreview, HeadingItem};
use serde::Serialize;
use wasm_bindgen::JsCast;
use web_sys::Element;

use super::common::DomFinder;
use super::{Cb, FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::tauri::{invoke, invoke_unit};
use crate::util::esc;

#[derive(Serialize)]
struct PathArgs<'a> {
    root: u32,
    path: &'a str,
}

#[derive(Serialize)]
struct TokenArgs<'a> {
    token: &'a str,
}

/// `drop_preview(token)`, errors ignored (as in the JS UI).
pub(super) fn drop_preview(token: String) {
    wasm_bindgen_futures::spawn_local(async move {
        let _ = invoke_unit("drop_preview", &TokenArgs { token: &token }).await;
    });
}

/// `[id="<id>"]` selector with the id escaped for a quoted attribute value.
fn id_selector(id: &str) -> String {
    let mut s = String::from("[id=\"");
    for c in id.chars() {
        match c {
            '\\' => s.push_str("\\\\"),
            '"' => s.push_str("\\\""),
            '\n' => s.push_str("\\a "),
            '\r' => s.push_str("\\d "),
            '\u{0c}' => s.push_str("\\c "),
            _ => s.push(c),
        }
    }
    s.push_str("\"]");
    s
}

fn scroll_start(el: &Element) {
    let opts = web_sys::ScrollIntoViewOptions::new();
    opts.set_behavior(web_sys::ScrollBehavior::Smooth);
    opts.set_block(web_sys::ScrollLogicalPosition::Start);
    el.scroll_into_view_with_scroll_into_view_options(&opts);
}

/// Scroll the element with this id inside `scope` into view.
fn scroll_to_id(scope: &Element, id: &str) {
    if let Ok(Some(el)) = scope.query_selector(&id_selector(id)) {
        scroll_start(&el);
    }
}

/// Links in a rendered document must never navigate the app window: external ones open in the
/// browser, `#anchors` scroll inside `scope` (when `anchors`), everything else does nothing.
pub(crate) fn intercept_link(ev: web_sys::MouseEvent, scope: Option<Element>, anchors: bool, report: Cb<String>) {
    let Some(el) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else { return };
    let Ok(Some(a)) = el.closest("a[href]") else { return };
    ev.prevent_default();
    let href = a.get_attribute("href").unwrap_or_default();
    if href.starts_with('#') {
        if anchors {
            if let Some(scope) = scope {
                scroll_to_id(&scope, &href[1..]);
            }
        }
        return;
    }
    let low = href.to_ascii_lowercase();
    if low.starts_with("http:") || low.starts_with("https:") || low.starts_with("mailto:") {
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = invoke_unit("plugin:opener|open_url", &serde_json::json!({ "url": href })).await {
                report(e);
            }
        });
    }
}

/// find / clear_find closures over a DOM finder (also report counts through `on_find_count`).
pub(super) fn finder_api(
    finder: &DomFinder,
    on_find_count: Cb<FindCount>,
) -> (Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>>, Rc<dyn Fn()>) {
    let (f1, c1) = (finder.clone(), on_find_count.clone());
    let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> = Rc::new(move |q, fwd, again| {
        let (f, cb) = (f1.clone(), c1.clone());
        Box::pin(async move {
            let c = f.find(&q, fwd, again);
            cb(c);
            c
        })
    });
    let f2 = finder.clone();
    let clear: Rc<dyn Fn()> = Rc::new(move || on_find_count(f2.clear()));
    (find, clear)
}

#[component]
pub fn DocxView(ctx: ViewerCtx) -> impl IntoView {
    let store = crate::state::use_store();
    let host_ref = NodeRef::<html::Div>::new();
    let token: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let destroyed = Arc::new(AtomicBool::new(false));
    let outline: Rc<RefCell<Vec<HeadingItem>>> = Rc::new(RefCell::new(Vec::new()));
    let cur_path = Rc::new(RefCell::new(ctx.path.clone()));

    {
        let (token, destroyed) = (token.clone(), destroyed.clone());
        on_cleanup(move || {
            destroyed.store(true, Ordering::SeqCst);
            if let Some(t) = token.lock().ok().and_then(|mut g| g.take()) {
                drop_preview(t);
            }
        });
    }

    let host_el = move || host_ref.try_get_untracked().flatten().map(|d| d.unchecked_into::<Element>());
    let finder = DomFinder::new(host_el);

    {
        let (ctx, token, destroyed, outline, cur_path, finder) =
            (ctx.clone(), token.clone(), destroyed.clone(), outline.clone(), cur_path.clone(), finder.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let path = cur_path.borrow().clone();
            let res: Result<DocxPreview, String> = invoke("render_docx", &PathArgs { root: ctx.root, path: &path }).await;
            let gone = destroyed.load(Ordering::SeqCst);
            // The node ref is disposed together with the component, so only read it while mounted.
            let host = if gone { None } else { host_ref.try_get_untracked().flatten() };
            if gone || host.is_none() {
                // Unmounted while rendering: free the token right away.
                if let Ok(d) = res {
                    drop_preview(d.token);
                }
                return;
            }
            let host = host.unwrap();
            let mut api = ViewerApi { can_edit: false, ..Default::default() };
            match res {
                Ok(doc) => {
                    host.set_inner_html(&doc.html);
                    *token.lock().unwrap() = Some(doc.token.clone());
                    *outline.borrow_mut() = doc.outline.clone();
                    (ctx.on_stats)(doc.stats);
                    (ctx.on_outline)(doc.outline);
                    let (find, clear) = finder_api(&finder, ctx.on_find_count.clone());
                    api.find = Some(find);
                    api.clear_find = Some(clear);
                    let (outline, host2) = (outline.clone(), host.clone());
                    api.jump_to_heading = Some(Rc::new(move |idx| {
                        let slug = outline.borrow().get(idx).map(|h| h.slug.clone());
                        if let Some(slug) = slug {
                            scroll_to_id(host2.unchecked_ref::<Element>(), &slug);
                        }
                    }));
                }
                Err(e) => {
                    host.set_inner_html(&format!(
                        r#"<div class="empty-state"><p>This document could not be previewed: {}</p></div>"#,
                        esc(&e)
                    ));
                }
            }
            let cp = cur_path.clone();
            api.set_path = Some(Rc::new(move |p| *cp.borrow_mut() = p));
            (ctx.register)(api);
        });
    }

    let (set_status, host_for_click) = (ctx.set_status.clone(), host_ref);
    view! {
        <div class="doc-wrap">
            <div class="sub-toolbar">
                <span class="note-badge">"Preview"</span>
                <span class="muted">"Word documents are read-only here — use “Open externally” to edit."</span>
                <span class="grow"></span>
                {super::pdf::night_paper_button(store)}
            </div>
            <div class="docx-scroll">
                <div class="docx-host" class:paper-dim=move || super::pdf::paper_dim_active(store) node_ref=host_ref on:click=move |ev: web_sys::MouseEvent| {
                    intercept_link(ev, host_for_click.get_untracked().map(|d| d.unchecked_into::<Element>()), true, set_status.clone());
                }>
                    <div class="empty-state"><div class="spinner"></div><p>"Loading document…"</p></div>
                </div>
            </div>
        </div>
    }
}
