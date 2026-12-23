//! Small UI pieces of the LaTeX viewers: confirm dialog, status chip and the problems panel
//! (ui/latex.js `problemsPanel`, `chip`; ui/util.js `confirmBox`). The dialog writes to the
//! shared `#modal-root` element with the same classes as `dialogs.rs`.

use std::rc::Rc;

use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::util::icon;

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
