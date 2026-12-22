//! Small UI pieces of the LaTeX viewers: toast, confirm dialog, status chip and the problems
//! panel (ui/latex.js `problemsPanel`, `chip`; ui/util.js `toast`, `confirmBox`).
//! OWNER: pdf-latex agent. (The shell stage may provide shared toast/modal helpers later;
//! these write to the same `#toast` / `#modal-root` elements with the same classes.)

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use leptos::leptos_dom::helpers::set_timeout;
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::util::icon;

fn document() -> web_sys::Document {
    web_sys::window().and_then(|w| w.document()).expect("document")
}

thread_local! {
    static TOAST_GEN: Cell<u32> = const { Cell::new(0) };
}

/// util.js `toast`: text in `#toast` with class `show <type>`.
pub fn toast(msg: &str, kind: &str) {
    let doc = document();
    let el = doc.get_element_by_id("toast").unwrap_or_else(|| {
        let e = doc.create_element("div").expect("div");
        e.set_id("toast");
        if let Some(b) = doc.body() {
            let _ = b.append_child(&e);
        }
        e
    });
    el.set_text_content(Some(msg));
    el.set_class_name(&format!("show {kind}"));
    let gen = TOAST_GEN.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    let ms = if kind == "error" { 5000 } else { 2600 };
    set_timeout(
        move || {
            if TOAST_GEN.with(|g| g.get()) == gen {
                if let Some(e) = document().get_element_by_id("toast") {
                    e.set_class_name("");
                }
            }
        },
        Duration::from_millis(ms),
    );
}

/// util.js `confirmBox(title, message, okLabel)`: Cancel / OK modal; true when confirmed.
pub async fn confirm_box(title: &str, message: &str, ok_label: &str) -> bool {
    let doc = document();
    let (title, message, ok_label) = (title.to_string(), message.to_string(), ok_label.to_string());
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let backdrop = doc.create_element("div").expect("div");
        backdrop.set_class_name("modal-backdrop");
        backdrop.set_inner_html(&format!(
            "<form class=\"modal\"><h2>{}</h2><p class=\"modal-msg\">{}</p><div class=\"modal-actions\"><button type=\"button\" class=\"btn\">Cancel</button><button type=\"submit\" class=\"btn primary\">{}</button></div></form>",
            crate::util::esc(&title),
            crate::util::esc(&message),
            crate::util::esc(&ok_label)
        ));
        let key_slot: Rc<std::cell::RefCell<Option<Closure<dyn FnMut(web_sys::KeyboardEvent)>>>> = Rc::new(Default::default());
        // The modal's other listeners, kept until it closes.
        let listeners: Rc<std::cell::RefCell<Vec<Box<dyn std::any::Any>>>> = Rc::new(Default::default());
        let finish = {
            let backdrop = backdrop.clone();
            let key_slot = key_slot.clone();
            let listeners = listeners.clone();
            let resolve = resolve.clone();
            Rc::new(move |ok: bool| {
                backdrop.remove();
                let key = key_slot.borrow_mut().take();
                if let Some(cb) = &key {
                    let _ = document().remove_event_listener_with_callback_and_bool("keydown", cb.as_ref().unchecked_ref(), true);
                }
                // One of these closures is the caller, so free them on a later tick.
                let done = std::mem::take(&mut *listeners.borrow_mut());
                wasm_bindgen_futures::spawn_local(async move { drop((key, done)) });
                let _ = resolve.call1(&JsValue::NULL, &JsValue::from_bool(ok));
            })
        };
        let key = {
            let finish = finish.clone();
            Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
                if e.key() == "Escape" {
                    e.prevent_default();
                    e.stop_propagation();
                    finish(false);
                }
            })
        };
        let _ = doc.add_event_listener_with_callback_and_bool("keydown", key.as_ref().unchecked_ref(), true);
        *key_slot.borrow_mut() = Some(key);
        if let Ok(Some(form)) = backdrop.query_selector("form") {
            let f = finish.clone();
            let submit = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
                e.prevent_default();
                f(true);
            });
            let _ = form.add_event_listener_with_callback("submit", submit.as_ref().unchecked_ref());
            listeners.borrow_mut().push(Box::new(submit));
        }
        if let Ok(Some(cancel)) = backdrop.query_selector("button[type=button]") {
            let f = finish.clone();
            let click = Closure::<dyn FnMut()>::new(move || f(false));
            let _ = cancel.add_event_listener_with_callback("click", click.as_ref().unchecked_ref());
            listeners.borrow_mut().push(Box::new(click));
        }
        {
            let f = finish.clone();
            let bd = backdrop.clone();
            let down = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
                if e.target().is_some_and(|t| t == *bd.unchecked_ref::<web_sys::EventTarget>()) {
                    f(false);
                }
            });
            let _ = backdrop.add_event_listener_with_callback("mousedown", down.as_ref().unchecked_ref());
            listeners.borrow_mut().push(Box::new(down));
        }
        let root = doc.get_element_by_id("modal-root").or_else(|| doc.body().map(|b| b.unchecked_into()));
        if let Some(root) = root {
            let _ = root.append_child(&backdrop);
        }
        if let Ok(Some(p)) = backdrop.query_selector(".primary") {
            if let Some(h) = p.dyn_ref::<web_sys::HtmlElement>() {
                let _ = h.focus();
            }
        }
    });
    JsFuture::from(promise).await.ok().and_then(|v| v.as_bool()).unwrap_or(false)
}

// ------------------------------------------------------------------ status chip

/// Build status: "busy" | "ok" | "fail" | "" and a short text; details go in the tooltip.
#[derive(Clone, Copy)]
pub struct Chip {
    state: RwSignal<&'static str>,
    text: RwSignal<String>,
    title: RwSignal<String>,
}

pub type ChipState = (&'static str, String, String);

impl Chip {
    pub fn new() -> Self {
        Chip { state: RwSignal::new(""), text: RwSignal::new(String::new()), title: RwSignal::new(String::new()) }
    }

    fn set(&self, state: &'static str, text: &str, title: &str) {
        self.state.try_set(state);
        self.text.try_set(text.to_string());
        self.title.try_set(title.to_string());
    }

    /// A finished state (a build under way isn't carried over).
    pub fn state(&self) -> ChipState {
        let get = || Some((self.state.try_get_untracked()?, self.text.try_get_untracked()?, self.title.try_get_untracked()?));
        get().filter(|s| s.0 != "busy").unwrap_or_default()
    }

    pub fn restore(&self, s: ChipState) {
        self.set(s.0, &s.1, &s.2);
    }

    pub fn busy(&self, text: &str) {
        self.set("busy", text, text);
    }

    pub fn ok(&self, text: &str, title: &str) {
        self.set("ok", text, title);
    }

    pub fn fail(&self, text: &str, title: &str) {
        self.set("fail", text, title);
    }

    pub fn clear(&self) {
        self.set("", "", "");
    }

    pub fn view(&self, on_click: impl Fn() + 'static) -> impl IntoView {
        let (state, text, title) = (self.state, self.text, self.title);
        view! {
            <button
                class=move || format!("tex-chip {}", state.get())
                title=move || title.get()
                hidden=move || text.with(|t| t.is_empty())
                on:click=move |_| on_click()
            >
                <span class="tex-chip-dot"></span>
                <span class="tex-chip-text" role="status">{move || text.get()}</span>
            </button>
        }
    }
}

// ------------------------------------------------------------------ problems panel

/// One compiler problem (`latex::Diagnostic`).
pub use notedeck_types::Diagnostic as Diag;

/// A client-side error shown in the problems panel.
pub fn diag_error(message: String) -> Diag {
    Diag { severity: "error".into(), message, ..Default::default() }
}

#[derive(Clone, Copy)]
pub struct Problems {
    items: RwSignal<Vec<Diag>>,
    log: RwSignal<String>,
    /// Main file of the build: problems name their files from its folder.
    main: RwSignal<String>,
    open: RwSignal<bool>,
    /// Opened by an error, not by the reader: closes again once the errors are gone.
    auto_opened: RwSignal<bool>,
    show_log: RwSignal<bool>,
}

impl Problems {
    pub fn new() -> Self {
        Problems {
            items: RwSignal::new(Vec::new()),
            log: RwSignal::new(String::new()),
            main: RwSignal::new(String::new()),
            open: RwSignal::new(false),
            auto_opened: RwSignal::new(false),
            show_log: RwSignal::new(false),
        }
    }

    pub fn show(&self, diags: Vec<Diag>, log: &str, main: &str) {
        let errs = diags.iter().filter(|d| d.severity == "error").count();
        if self.items.try_with_untracked(|v| *v != diags) == Some(true) {
            self.items.try_set(diags);
        }
        self.log.try_set(log.to_string());
        self.main.try_set(main.to_string());
        // Warnings alone never open the list; the reader does.
        if errs > 0 {
            if self.open.try_get_untracked() == Some(false) {
                self.open.try_set(true);
                self.auto_opened.try_set(true);
            }
        } else if self.auto_opened.try_get_untracked() == Some(true) {
            self.open.try_set(false);
            self.auto_opened.try_set(false);
        }
    }

    pub fn first_error(&self) -> Option<Diag> {
        self.items.with_untracked(|v| v.iter().find(|d| d.severity == "error" && d.line.is_some()).cloned())
    }

    pub fn all(&self) -> Vec<Diag> {
        self.items.get_untracked()
    }

    pub fn toggle(&self) {
        self.auto_opened.set(false);
        self.open.update(|o| *o = !*o);
    }

    pub fn open(&self) {
        self.open.set(true);
    }

    pub fn show_log(&self) {
        self.open.set(true);
        self.show_log.set(true);
    }
}

#[component]
pub fn ProblemsPanel(state: Problems, on_pick: Rc<dyn Fn(Diag)>) -> impl IntoView {
    let Problems { items, log, main, open, auto_opened, show_log } = state;
    let on_pick_sv: StoredValue<Rc<dyn Fn(Diag)>, LocalStorage> = StoredValue::new_local(on_pick);
    let log_ref = NodeRef::<leptos::html::Pre>::new();
    Effect::new(move |_| {
        // The end of the log is the interesting part.
        if show_log.get() && open.get() {
            if let Some(pre) = log_ref.get() {
                let cb = Closure::once_into_js(move || pre.set_scroll_top(pre.scroll_height()));
                if let Some(w) = web_sys::window() {
                    let _ = w.request_animation_frame(cb.unchecked_ref());
                }
            }
        }
    });
    let count_view = move || {
        let n = items.with(|v| v.len());
        let e = items.with(|v| v.iter().filter(|d| d.severity == "error").count());
        let w = n - e;
        if n == 0 {
            return view! { <span class="muted">"No problems"</span> }.into_any();
        }
        let err_view = (e > 0).then(|| view! { <span class="tex-err-n">{format!("{e} error{}", if e == 1 { "" } else { "s" })}</span> });
        let warn_view = (w > 0).then(|| view! { <span class="tex-warn-n">{format!("{w} warning{}", if w == 1 { "" } else { "s" })}</span> });
        view! { {err_view}{warn_view} }.into_any()
    };
    let rows = move || {
        let main = main.get();
        items
            .get()
            .into_iter()
            .map(|d| {
                let file = d.path.as_deref().map(|p| super::latex_doc::in_project(&main, p)).unwrap_or_else(|| d.file.clone());
                let where_ = match d.line {
                    Some(l) if !file.is_empty() => format!("{file}:{l}"),
                    Some(l) => format!("line {l}"),
                    None => file,
                };
                let clickable = d.line.is_some() && (d.path.is_some() || d.file.is_empty());
                let class = format!("tex-problem {}", d.severity);
                let msg = d.message.clone();
                let pick = on_pick_sv.get_value();
                let sev = if d.severity == "error" { "Error" } else { "Warning" };
                view! {
                    <li>
                        <button class=class disabled=!clickable title=if clickable { "Go to this line" } else { "" } on:click=move |_| pick(d.clone())>
                            <span class="sev" role="img" aria-label=sev></span>
                            <span class="msg">{msg}</span>
                            <span class="where">{where_}</span>
                        </button>
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <div class="tex-problems" class:collapsed=move || !open.get() hidden=move || items.with(|v| v.is_empty()) && !open.get()>
            <div class="tex-problems-head">
                <button
                    class="tex-problems-toggle"
                    title="Show or hide the problems"
                    aria-expanded=move || if open.get() { "true" } else { "false" }
                    on:click=move |_| state.toggle()
                >
                    <span class="tex-caret" inner_html=icon("chevron", "")></span>
                    <span class="tex-count">{count_view}</span>
                </button>
                <span class="grow"></span>
                <button class="tex-link" hidden=move || !open.get() on:click=move |_| show_log.update(|s| *s = !*s)>
                    {move || if show_log.get() { "Hide log" } else { "Show log" }}
                </button>
                <button
                    class="icon-btn small"
                    title="Close"
                    hidden=move || !open.get()
                    inner_html=icon("x", "")
                    on:click=move |_| {
                        auto_opened.set(false);
                        open.set(false);
                    }
                ></button>
            </div>
            <ul class="tex-problems-list">{rows}</ul>
            <pre class="tex-log" node_ref=log_ref hidden=move || !show_log.get()>{move || log.get()}</pre>
        </div>
    }
}
