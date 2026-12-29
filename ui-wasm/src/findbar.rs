//! Ctrl+F find bar and outline popover (port of `initFindBar` / `renderOutline` in app.js).

use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::state::{use_store, Store};
use crate::util::{by_id, icon_view, spawn, Timer};
use crate::viewers::FindCount;

thread_local! {
    static FIND_TIMER: Timer = Timer::new();
}

fn input_el() -> Option<web_sys::HtmlInputElement> {
    by_id("find-input").and_then(|e| e.dyn_into().ok())
}

impl Store {
    pub fn update_find_count(self, res: Option<FindCount>) {
        self.find_count.set(res);
    }

    /// Run a search step through the viewer and show its count.
    pub fn find_step(self, q: String, forward: bool, again: bool) {
        let Some(f) = self.viewer.get_value().and_then(|a| a.find) else { return };
        spawn(async move {
            let r = f(q, forward, again).await;
            self.update_find_count(Some(r));
        });
    }

    pub fn open_find(self) -> bool {
        if !self.viewer.get_value().is_some_and(|a| a.find.is_some()) {
            return false;
        }
        if self.viewer.get_value().and_then(|a| a.focus_find).is_some_and(|f| f()) {
            return true;
        }
        self.find_open.set(true);
        // The bar becomes visible on the next reactive flush; focus after that.
        crate::util::timeout(0, move || {
            if let Some(inp) = input_el() {
                let _ = inp.focus();
                inp.select();
                let v = inp.value();
                if !v.is_empty() {
                    self.find_query.set(v.clone());
                    self.find_step(v, true, false);
                }
            }
        });
        true
    }

    pub fn close_find(self, silent: bool) {
        self.find_open.set(false);
        if !silent {
            if let Some(f) = self.viewer.get_value().and_then(|a| a.clear_find) {
                f();
            }
        }
        self.find_query.set(String::new());
        self.find_count.set(None);
    }

    pub fn toggle_outline(self) {
        self.outline_open.update(|o| *o = !*o);
    }

    pub fn close_outline(self) {
        if self.outline_open.get_untracked() {
            self.outline_open.set(false);
        }
    }
}

#[component]
pub fn FindBar() -> impl IntoView {
    let store = use_store();
    let on_input = move |ev: web_sys::Event| {
        let q = event_target_value(&ev);
        FIND_TIMER.with(|t| {
            t.set(100, move || {
                store.find_query.set(q.clone());
                if q.is_empty() {
                    if let Some(f) = store.viewer.get_value().and_then(|a| a.clear_find) {
                        f();
                    }
                    store.update_find_count(None);
                } else {
                    store.find_step(q, true, false);
                }
            })
        });
    };
    let on_key = move |ev: web_sys::KeyboardEvent| {
        if ev.key() == "Enter" {
            ev.prevent_default();
            let q = input_el().map(|i| i.value()).unwrap_or_default();
            if !q.is_empty() {
                store.find_step(q, !ev.shift_key(), true);
            }
        } else if ev.key() == "Escape" {
            ev.prevent_default();
            store.close_find(false);
        }
    };
    let step = move |forward: bool| {
        move |_| {
            let q = input_el().map(|i| i.value()).unwrap_or_default();
            if !q.is_empty() {
                store.find_step(q, forward, true);
            }
        }
    };
    view! {
        <div id="find-bar" class="find-bar" hidden=move || !store.find_open.get()>
            {icon_view("search", "")}
            <input id="find-input" placeholder="Find" spellcheck="false" autocomplete="off" on:input=on_input on:keydown=on_key/>
            <span id="find-count" class="find-count">{move || {
                match (store.find_count.get(), store.find_query.with(|q| q.is_empty())) {
                    (Some(c), false) => if c.total > 0 { format!("{}/{}", c.current, c.total) } else { "0/0".into() },
                    _ => String::new(),
                }
            }}</span>
            <button class="icon-btn" id="find-prev" title="Previous match (Shift+Enter)" on:click=step(false)>{icon_view("chevronUp", "")}</button>
            <button class="icon-btn" id="find-next" title="Next match (Enter)" on:click=step(true)>{icon_view("chevronDown", "")}</button>
            <button class="icon-btn" id="find-close" title="Close (Esc)" on:click=move |_| store.close_find(false)>{icon_view("x", "")}</button>
        </div>
    }
}

#[component]
pub fn OutlinePopover() -> impl IntoView {
    let store = use_store();
    view! {
        <div id="toc-popover" class="toc-popover" hidden=move || !store.outline_open.get()>
            <div class="outline-head">
                <span>"Outline"</span>
                <button class="icon-btn small" id="toc-close" title="Close" on:click=move |_| store.close_outline()>{icon_view("x", "")}</button>
            </div>
            <div class="outline-list">
                {move || {
                    let items = store.outline_items.get();
                    if items.is_empty() {
                        return view! { <div class="outline-empty">"No headings (h1\u{2013}h4) found."</div> }.into_any();
                    }
                    items.into_iter().map(|it| {
                        let lvl = it.level.clamp(1, 4);
                        let idx = it.index;
                        view! {
                            <button class=format!("outline-item lvl-{lvl}") data-idx=idx data-slug=it.slug.clone() title=it.text.clone()
                                on:click=move |_| {
                                    if let Some(f) = store.viewer.get_value().and_then(|a| a.jump_to_heading) {
                                        f(idx);
                                    }
                                    store.close_outline();
                                }>{it.text.clone()}</button>
                        }
                    }).collect_view().into_any()
                }}
            </div>
        </div>
    }
}
