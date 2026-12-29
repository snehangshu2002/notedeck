//! HTML viewer (viewers.js `htmlView`) and editor entry point. OWNER: text-viewers agent.
//!
//! The note is staged in Rust (`set_preview`) and loaded from `notefile://…/__preview/<token>`
//! so it gets the note CSP; never `srcdoc` (see CLAUDE.md).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use web_sys::HtmlIFrameElement;

use super::text_util::{
    drop_preview, inject_into_html, listen_frame, post, read_text, set_preview, FindWaiter, Local, MsgGuard,
};
use super::common::{dir_url, frame, next_token, note_bridge_url, preview_url, show_load_error};
use super::split::SplitEditor;
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};

#[component]
pub fn HtmlView(ctx: ViewerCtx) -> impl IntoView {
    let host = NodeRef::<html::Div>::new();
    let token = next_token();
    let destroyed = Rc::new(Cell::new(false));
    let pf: Rc<RefCell<Option<HtmlIFrameElement>>> = Rc::new(RefCell::new(None));
    let path = Rc::new(RefCell::new(ctx.path.clone()));
    let waiter = Rc::new(FindWaiter::default());
    let guard: Rc<RefCell<Option<MsgGuard>>> = Rc::new(RefCell::new(None));

    {
        let (destroyed, pf, path, waiter, guard, token, ctx) =
            (destroyed.clone(), pf.clone(), path.clone(), waiter.clone(), guard.clone(), token.clone(), ctx.clone());
        host.on_load(move |el| {
            spawn_local(async move {
                let staged = async {
                    let raw = read_text(ctx.root, &path.borrow().clone()).await?;
                    let base = dir_url(ctx.root, &path.borrow());
                    set_preview(&token, &inject_into_html(&raw, &base, &token, &note_bridge_url())).await
                }
                .await;
                if destroyed.get() {
                    return;
                }
                if let Err(e) = staged {
                    show_load_error(&el, &e);
                    return;
                }
                let f = frame(Some(&preview_url(&token, 0)), None);
                let _ = el.append_child(&f);
                *pf.borrow_mut() = Some(f);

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
                let (pf3, tk3, path3, root3) = (pf.clone(), token.clone(), path.clone(), ctx.root);
                let set_path: Rc<dyn Fn(String)> = Rc::new(move |p| {
                    *path3.borrow_mut() = p.clone();
                    if let Some(f) = pf3.borrow().as_ref() {
                        post(f, &tk3, serde_json::json!({"type":"base","href":dir_url(root3, &p)}));
                    }
                });
                (ctx.register)(ViewerApi {
                    can_edit: true,
                    find: Some(find),
                    clear_find: Some(clear),
                    focus_find: None,
                    save: None,
                    jump_to_heading: None,
                    set_path: Some(set_path),
                    goto_line: None,
                    disk: None,
                });
            });
        });
    }

    {
        let cleanup = Local::new((destroyed, guard, pf, token));
        on_cleanup(move || {
            let (destroyed, guard, pf, token) = cleanup.take();
            destroyed.set(true);
            let g = guard.borrow_mut().take();
            if let Some(g) = g {
                g.remove();
            }
            let f = pf.borrow_mut().take();
            if let Some(f) = f {
                f.remove();
            }
            drop_preview(&token);
        });
    }

    view! { <div class="nd-host" style="display: contents" node_ref=host></div> }
}

#[component]
pub fn HtmlEditor(ctx: ViewerCtx) -> impl IntoView {
    view! { <SplitEditor ctx=ctx/> }
}
