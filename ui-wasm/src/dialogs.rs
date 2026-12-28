//! Toast, modal dialogs and context menus (port of the UI primitives in `ui/util.js`).
//!
//! The state lives in thread-local signals created once in `init()` (before the app mounts, so
//! no component owner disposes them), which lets any code call `toast`, `modal` or
//! `context_menu` from async tasks and event handlers without a store handle. The `Overlays`
//! component renders it with the same markup and ids as the JS UI.

use std::collections::HashMap;
use std::rc::Rc;

use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::util::{document, icon_view, kind_icon_static, oneshot, query, request_frame, spawn, timeout, Sender};
use crate::viewers::LocalFuture;

// ------------------------------------------------------------------ types

#[derive(Clone, Debug)]
pub enum FieldKind {
    Text,
    /// Text typed hidden (`<input type="password">`).
    Password,
    /// (value, label) pairs
    Select(Vec<(String, String)>),
    Checkbox,
    /// `YYYY-MM-DD`.
    Date,
    /// `HH:MM`.
    Time,
    /// Several lines.
    TextArea,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub label: String,
    /// For checkboxes: "true" / "".
    pub value: String,
    pub kind: FieldKind,
    /// Shown inside an empty text field.
    pub placeholder: String,
    /// Shown under the field.
    pub hint: String,
    /// The text is a file name: select it without its extension when the dialog opens.
    pub file_name: bool,
    /// Shown, and not to be changed.
    pub disabled: bool,
}

impl Field {
    fn new(name: &str, label: &str, value: &str, kind: FieldKind) -> Self {
        Field { name: name.into(), label: label.into(), value: value.into(), kind, placeholder: String::new(), hint: String::new(), file_name: false, disabled: false }
    }
    pub fn text(name: &str, label: &str, value: &str) -> Self {
        Self::new(name, label, value, FieldKind::Text)
    }
    pub fn password(name: &str, label: &str) -> Self {
        Self::new(name, label, "", FieldKind::Password)
    }
    pub fn select(name: &str, label: &str, value: &str, options: Vec<(String, String)>) -> Self {
        Self::new(name, label, value, FieldKind::Select(options))
    }
    pub fn date(name: &str, label: &str, value: &str) -> Self {
        Self::new(name, label, value, FieldKind::Date)
    }
    pub fn time(name: &str, label: &str, value: &str) -> Self {
        Self::new(name, label, value, FieldKind::Time)
    }
    pub fn text_area(name: &str, label: &str, value: &str) -> Self {
        Self::new(name, label, value, FieldKind::TextArea)
    }
    pub fn disabled(mut self, on: bool) -> Self {
        self.disabled = on;
        self
    }
    pub fn checkbox(name: &str, label: &str, on: bool) -> Self {
        Self::new(name, label, if on { "true" } else { "" }, FieldKind::Checkbox)
    }
    pub fn placeholder(mut self, p: &str) -> Self {
        self.placeholder = p.into();
        self
    }
    pub fn hint(mut self, h: &str) -> Self {
        self.hint = h.into();
        self
    }
    pub fn file_name(mut self) -> Self {
        self.file_name = true;
        self
    }
}

/// One row of a list to pick from inside a dialog; picking it closes the dialog.
#[derive(Clone, Debug, Default)]
pub struct Choice {
    pub label: String,
    pub hint: String,
    pub value: String,
}

/// Work a dialog does when its main button is pressed: an error is shown in the dialog, which
/// stays open with what was typed.
#[derive(Clone)]
struct Submit(Rc<dyn Fn(ModalResult) -> LocalFuture<Result<(), String>>>);

impl std::fmt::Debug for Submit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Submit")
    }
}

#[derive(Clone, Debug, Default)]
pub struct Btn {
    pub label: String,
    /// `None` cancels (resolves the modal to `None`).
    pub value: Option<String>,
    pub primary: bool,
    pub danger: bool,
    pub start: bool,
}

impl Btn {
    pub fn cancel() -> Self {
        Btn { label: "Cancel".into(), ..Default::default() }
    }
    pub fn primary(label: &str, value: &str) -> Self {
        Btn { label: label.into(), value: Some(value.into()), primary: true, ..Default::default() }
    }
    pub fn plain(label: &str, value: &str) -> Self {
        Btn { label: label.into(), value: Some(value.into()), ..Default::default() }
    }
}

/// One entry of a list with its own buttons; a button closes the dialog with its value.
#[derive(Clone, Debug)]
pub struct ModalRow {
    pub label: String,
    pub hint: String,
    pub actions: Vec<Btn>,
    /// Greyed: what it names is not there.
    pub dim: bool,
}

#[derive(Clone, Debug)]
pub struct ModalSpec {
    pub title: String,
    /// HTML (escape user text with `util::esc`), as in the JS modal.
    pub message: String,
    pub fields: Vec<Field>,
    pub buttons: Vec<Btn>,
    pub choices: Vec<Choice>,
    pub rows: Vec<ModalRow>,
    /// Heading above `choices`.
    pub choices_label: String,
    /// Icon of each choice.
    pub choice_icon: &'static str,
    /// A field above `choices` that narrows them, with this text in it while empty. Enter
    /// takes the first one left.
    pub filter: Option<&'static str>,
    /// Wider dialog, for diffs.
    pub wide: bool,
    /// A click beside it does not close it: it holds what was typed before.
    pub sticky: bool,
    /// A page of the website that explains this: shows an information button by the title.
    pub help: Option<&'static str>,
    submit: Option<Submit>,
}

impl ModalSpec {
    pub fn new(title: &str) -> Self {
        ModalSpec {
            title: title.into(),
            message: String::new(),
            fields: vec![],
            buttons: vec![Btn::cancel(), Btn::primary("OK", "ok")],
            choices: vec![],
            rows: vec![],
            choices_label: String::new(),
            choice_icon: "folder",
            filter: None,
            wide: false,
            sticky: false,
            help: None,
            submit: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ModalResult {
    pub button: String,
    pub values: HashMap<String, String>,
}

impl ModalResult {
    pub fn text(&self, name: &str) -> String {
        self.values.get(name).cloned().unwrap_or_default()
    }
    pub fn flag(&self, name: &str) -> bool {
        self.values.get(name).is_some_and(|v| v == "true")
    }
}

#[derive(Clone)]
pub struct CtxItem {
    pub label: String,
    pub icon: &'static str,
    pub hint: String,
    pub danger: bool,
    pub action: Rc<dyn Fn()>,
    pub sep: bool,
    /// Items of a submenu, shown on hover or focus.
    pub sub: Vec<CtxItem>,
    /// `Some` for an on/off item, which shows a tick when it is on.
    pub checked: Option<bool>,
}

impl CtxItem {
    pub fn new(label: &str, icon: &'static str, action: impl Fn() + 'static) -> Self {
        CtxItem { label: label.into(), icon, hint: String::new(), danger: false, action: Rc::new(action), sep: false, sub: Vec::new(), checked: None }
    }
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }
    pub fn hint(mut self, h: impl Into<String>) -> Self {
        self.hint = h.into();
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn sep() -> Self {
        CtxItem { label: String::new(), icon: "", hint: String::new(), danger: false, action: Rc::new(|| {}), sep: true, sub: Vec::new(), checked: None }
    }
    pub fn submenu(label: &str, icon: &'static str, sub: Vec<CtxItem>) -> Self {
        CtxItem { sub, ..CtxItem::new(label, icon, || {}) }
    }
}

#[derive(Clone)]
struct ModalState {
    spec: ModalSpec,
    values: Vec<RwSignal<String>>,
    done: Rc<std::cell::RefCell<Option<Sender<Option<ModalResult>>>>>,
    error: RwSignal<String>,
    busy: RwSignal<bool>,
    /// What had the focus before, to give it back.
    opener: Option<web_sys::HtmlElement>,
}

#[derive(Clone)]
struct MenuState {
    x: f64,
    y: f64,
    items: Vec<CtxItem>,
    opener: Option<web_sys::HtmlElement>,
}

/// Label and effect of the button on a toast.
type ToastAction = (String, Rc<dyn Fn()>);

#[derive(Clone)]
struct Toast {
    id: u32,
    text: String,
    error: bool,
    action: Option<ToastAction>,
}

/// Messages shown at once; the oldest goes first.
const MAX_TOASTS: usize = 3;

#[derive(Clone, Copy)]
struct Ui {
    toasts: RwSignal<Vec<Toast>, LocalStorage>,
    /// The pointer or the focus is on the messages: none of them goes away.
    toast_hold: RwSignal<bool>,
    modal: RwSignal<Option<ModalState>, LocalStorage>,
    menu: RwSignal<Option<MenuState>, LocalStorage>,
    /// Open section of the settings (`settings.rs`).
    settings: RwSignal<Option<&'static str>>,
    /// What the version history dialog shows (`versions.rs`).
    versions: RwSignal<Option<crate::versions::VersionsOf>>,
}

thread_local! {
    static UI: std::cell::OnceCell<Ui> = const { std::cell::OnceCell::new() };
    static TOAST_ID: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Create the signals. Call once from `main` before mounting.
pub fn init() {
    UI.with(|c| {
        c.get_or_init(|| Ui {
            toasts: RwSignal::new_local(Vec::new()),
            toast_hold: RwSignal::new(false),
            modal: RwSignal::new_local(None),
            menu: RwSignal::new_local(None),
            settings: RwSignal::new(None),
            versions: RwSignal::new(None),
        });
    });
}

fn ui() -> Ui {
    UI.with(|c| *c.get().expect("dialogs::init() not called"))
}

pub fn settings_signal() -> RwSignal<Option<&'static str>> {
    ui().settings
}

pub fn versions_signal() -> RwSignal<Option<crate::versions::VersionsOf>> {
    ui().versions
}

// ------------------------------------------------------------------ toast

/// `toast(msg, "info" | "error")`.
pub fn toast(msg: impl AsRef<str>, kind: &str) {
    show_toast(msg.as_ref(), kind, None);
}

/// A toast with a button, such as "Undo".
pub fn toast_action(msg: impl AsRef<str>, label: &str, action: impl Fn() + 'static) {
    show_toast(msg.as_ref(), "info", Some((label.to_string(), Rc::new(action))));
}

fn show_toast(msg: &str, kind: &str, action: Option<ToastAction>) {
    let error = kind == "error";
    // Errors need time to be read and acted on, and may come while the user looks elsewhere.
    let ms = match (&action, error) {
        (_, true) => 20_000,
        (Some(_), _) => 8000,
        _ => (2200 + 20 * msg.chars().count() as u64).min(6000),
    };
    let id = TOAST_ID.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    ui().toasts.update(|l| {
        // The same message again takes the place of the first. Notes about what was done
        // follow each other; an error stays next to them.
        l.retain(|t| t.text != msg && (t.error || error));
        l.push(Toast { id, text: msg.to_string(), error, action });
        while l.len() > MAX_TOASTS {
            l.remove(0);
        }
    });
    toast_timer(id, ms);
}

fn toast_timer(id: u32, ms: u64) {
    timeout(ms, move || {
        if ui().toast_hold.get_untracked() {
            toast_timer(id, 1500);
        } else {
            hide_toast(id);
        }
    });
}

fn hide_toast(id: u32) {
    let u = ui();
    if u.toasts.with_untracked(|l| l.iter().any(|t| t.id == id)) {
        u.toasts.update(|l| l.retain(|t| t.id != id));
        // A message removed under the pointer sends no "leave".
        if u.toasts.with_untracked(Vec::is_empty) {
            u.toast_hold.set(false);
        }
    }
}

// ------------------------------------------------------------------ modal

/// Generic modal (`util.js::modal`). Resolves to `None` when cancelled.
pub async fn modal(spec: ModalSpec) -> Option<ModalResult> {
    let u = ui();
    // Replace a dialog that is still open (resolves it as cancelled).
    if let Some(old) = u.modal.get_untracked() {
        let tx = old.done.borrow_mut().take();
        if let Some(tx) = tx {
            tx.send(None);
        }
    }
    let (tx, rx) = oneshot();
    let values = spec.fields.iter().map(|f| RwSignal::new(f.value.clone())).collect();
    let opener = focused().filter(|e| e.closest(".modal").ok().flatten().is_none());
    u.modal.set(Some(ModalState {
        spec,
        values,
        done: Rc::new(std::cell::RefCell::new(Some(tx))),
        error: RwSignal::new(String::new()),
        busy: RwSignal::new(false),
        opener,
    }));
    timeout(0, focus_first_field);
    rx.await
}

/// A dialog whose main button runs `work`: it closes once that succeeds, and shows the error
/// and stays open when it fails.
pub async fn modal_with<F>(mut spec: ModalSpec, work: impl Fn(ModalResult) -> F + 'static) -> Option<ModalResult>
where
    F: std::future::Future<Output = Result<(), String>> + 'static,
{
    spec.submit = Some(Submit(Rc::new(move |r| Box::pin(work(r)))));
    modal(spec).await
}

/// `modal_with` for work that makes something: resolves to it, or to `None` when cancelled.
pub async fn modal_try<T: 'static, F>(spec: ModalSpec, work: impl Fn(ModalResult) -> F + 'static) -> Option<T>
where
    F: std::future::Future<Output = Result<T, String>> + 'static,
{
    let out: Rc<std::cell::RefCell<Option<T>>> = Rc::default();
    let slot = out.clone();
    modal_with(spec, move |r| {
        let (slot, fut) = (slot.clone(), work(r));
        async move {
            let v = fut.await?;
            *slot.borrow_mut() = Some(v);
            Ok(())
        }
    })
    .await?;
    let v = out.borrow_mut().take();
    v
}

/// The focused element, unless it is just the page.
pub fn focused() -> Option<web_sys::HtmlElement> {
    document().active_element().filter(|e| e.tag_name() != "BODY").and_then(|e| e.dyn_into().ok())
}

/// Give the focus back to `el` if it is still on the page, without scrolling to it.
pub fn refocus(el: Option<web_sys::HtmlElement>) {
    if let Some(el) = el.filter(|e| e.is_connected()) {
        let o = web_sys::FocusOptions::new();
        o.set_prevent_scroll(true);
        let _ = el.focus_with_options(&o);
    }
}

/// Keep Tab inside `selector` (dialogs).
pub fn trap_tab(ev: &web_sys::KeyboardEvent, selector: &str) {
    if ev.key() != "Tab" {
        return;
    }
    let Some(list) = query(selector)
        .and_then(|c| c.query_selector_all("button:not(:disabled), input:not(:disabled), select, textarea, [tabindex=\"0\"]").ok())
    else {
        return;
    };
    let els: Vec<web_sys::HtmlElement> = (0..list.length())
        .filter_map(|i| list.item(i)?.dyn_into::<web_sys::HtmlElement>().ok())
        .filter(|e| e.offset_width() > 0)
        .collect();
    let (Some(first), Some(last)) = (els.first(), els.last()) else { return };
    let cur = focused();
    let inside = cur.as_ref().is_some_and(|c| els.contains(c));
    let to = match ev.shift_key() {
        true if !inside || cur.as_ref() == Some(first) => last,
        false if !inside || cur.as_ref() == Some(last) => first,
        _ => return,
    };
    ev.prevent_default();
    let _ = to.focus();
}

fn focus_first_field() {
    if let Some(first) = query(".modal input:not([type=\"checkbox\"])") {
        if let Ok(inp) = first.dyn_into::<web_sys::HtmlInputElement>() {
            let _ = inp.focus();
            // Select the name without its extension.
            let v = inp.value();
            let end = match v.rfind('.') {
                Some(i) if i > 0 && inp.get_attribute("data-file-name").is_some() => v[..i].encode_utf16().count(),
                _ => v.encode_utf16().count(),
            };
            let _ = inp.set_selection_range(0, end as u32);
        }
    } else if let Some(p) = query(".modal .primary").or_else(|| query(".modal-actions .btn")) {
        if let Ok(h) = p.dyn_into::<web_sys::HtmlElement>() {
            let _ = h.focus();
        }
    }
}

/// A dialog, the version history or the settings is open (the global shortcuts wait).
pub fn modal_open() -> bool {
    ui().modal.get_untracked().is_some() || crate::versions::is_open() || crate::settings::is_open() || crate::updates::is_open()
}

fn finish_modal(btn: Option<&Btn>) {
    let u = ui();
    let Some(state) = u.modal.get_untracked() else { return };
    if state.busy.get_untracked() {
        return;
    }
    let result = btn.and_then(|b| b.value.clone()).map(|button| {
        let mut values = HashMap::new();
        for (f, v) in state.spec.fields.iter().zip(&state.values) {
            values.insert(f.name.clone(), v.get_untracked());
        }
        ModalResult { button, values }
    });
    if let (Some(r), Some(work), true) = (&result, &state.spec.submit, btn.is_some_and(|b| b.primary)) {
        state.error.set(String::new());
        state.busy.set(true);
        let (fut, r, state) = (work.0(r.clone()), r.clone(), state.clone());
        spawn(async move {
            let res = fut.await;
            state.busy.set(false);
            match res {
                Ok(()) => close_modal(state, Some(r)),
                Err(e) => {
                    state.error.set(e);
                    timeout(0, || {
                        if let Some(i) = query(".modal input").and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
                            let _ = i.focus();
                        }
                    });
                }
            }
        });
        return;
    }
    close_modal(state, result);
}

fn close_modal(state: ModalState, result: Option<ModalResult>) {
    let u = ui();
    // Another dialog may have replaced this one while it was working.
    if u.modal.get_untracked().is_some_and(|m| Rc::ptr_eq(&m.done, &state.done)) {
        u.modal.set(None);
        refocus(state.opener.clone());
    }
    let tx = state.done.borrow_mut().take();
    if let Some(tx) = tx {
        tx.send(result);
    }
}

/// Esc: cancel the open modal, else close the version history or the settings (called by the
/// global key handler).
pub fn cancel_modal() {
    if ui().modal.get_untracked().is_some() {
        finish_modal(None);
    } else if crate::versions::is_open() {
        crate::versions::close();
    } else if crate::updates::is_open() {
        crate::updates::close();
    } else {
        crate::settings::close();
    }
}

pub async fn prompt_text(title: &str, label: &str, value: &str) -> Option<String> {
    let mut spec = ModalSpec::new(title);
    spec.fields = vec![Field::text("v", label, value)];
    modal(spec).await.map(|r| r.text("v").trim().to_string())
}

/// Ask for a name and use it: `work` gets the trimmed text, and its error keeps the dialog open.
pub async fn prompt_try<T: 'static, F>(title: &str, field: Field, ok_label: &str, work: impl Fn(String) -> F + 'static) -> Option<T>
where
    F: std::future::Future<Output = Result<T, String>> + 'static,
{
    let mut spec = ModalSpec::new(title);
    let name = field.name.clone();
    spec.fields = vec![field];
    spec.buttons = vec![Btn::cancel(), Btn::primary(ok_label, "ok")];
    modal_try(spec, move |r| work(r.text(&name).trim().to_string())).await
}

pub async fn confirm_box(title: &str, message: &str, ok_label: &str, danger: bool) -> bool {
    let mut spec = ModalSpec::new(title);
    spec.message = crate::util::esc(message);
    spec.buttons = vec![Btn::cancel(), Btn { label: ok_label.into(), value: Some("ok".into()), primary: true, danger, start: false }];
    modal(spec).await.is_some()
}

/// `confirm_box` for what can't be taken back: no button is the main one, so Cancel has the
/// focus and Enter does not confirm.
pub async fn confirm_safe(title: &str, message: &str, ok_label: &str) -> bool {
    let mut spec = ModalSpec::new(title);
    spec.message = crate::util::esc(message);
    spec.buttons = vec![Btn::cancel(), Btn { label: ok_label.into(), value: Some("ok".into()), danger: true, ..Default::default() }];
    modal(spec).await.is_some()
}

// ------------------------------------------------------------------ context menu

pub fn context_menu(x: f64, y: f64, items: Vec<CtxItem>) {
    let u = ui();
    let opener = focused().filter(|e| e.closest("#ctx-menu").ok().flatten().is_none());
    u.menu.set(Some(MenuState { x, y, items, opener }));
    // Keep the menu inside the window once its size is known.
    request_frame(move || {
        let Some(el) = query("#ctx-menu").and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) else { return };
        let r = el.get_bounding_client_rect();
        let win = web_sys::window().unwrap();
        let (iw, ih) = (
            win.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(0.0),
            win.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(0.0),
        );
        let left = x.min(iw - r.width() - 6.0).max(6.0);
        let top = y.min(ih - r.height() - 6.0).max(6.0);
        let _ = el.style().set_property("left", &format!("{left}px"));
        let _ = el.style().set_property("top", &format!("{top}px"));
        // No room for a submenu on the right: open it on the left.
        let _ = el.class_list().toggle_with_force("sub-left", left + r.width() + 190.0 > iw);
        let _ = el.focus();
    });
}

/// The entries of the menu (or submenu) `menu`, in order.
fn menu_entries(menu: &web_sys::Element) -> Vec<web_sys::HtmlElement> {
    let kids = menu.children();
    (0..kids.length())
        .filter_map(|i| kids.item(i))
        .filter_map(|c| if c.class_list().contains("ctx-sub") { c.first_element_child() } else { Some(c) })
        .filter(|c| c.class_list().contains("ctx-item"))
        .filter_map(|c| c.dyn_into().ok())
        .collect()
}

fn menu_key(ev: web_sys::KeyboardEvent) {
    let k = ev.key();
    let cur = focused().filter(|e| e.class_list().contains("ctx-item"));
    let Some(menu) = cur.as_ref().and_then(|c| c.closest(".ctx-menu").ok().flatten()).or_else(|| query("#ctx-menu")) else { return };
    let items = menu_entries(&menu);
    let at = cur.as_ref().and_then(|c| items.iter().position(|i| i == c));
    let n = items.len();
    let go = |i: usize| {
        if let Some(el) = items.get(i) {
            let _ = el.focus();
        }
    };
    match k.as_str() {
        "ArrowDown" | "Tab" if !ev.shift_key() && n > 0 => go(at.map_or(0, |i| (i + 1) % n)),
        "ArrowUp" | "Tab" if n > 0 => go(at.map_or(n - 1, |i| (i + n - 1) % n)),
        "Home" => go(0),
        "End" => go(n.saturating_sub(1)),
        "ArrowRight" => {
            let sub = cur.and_then(|c| c.next_element_sibling()).filter(|s| s.class_list().contains("ctx-flyout"));
            if let Some(first) = sub.and_then(|s| menu_entries(&s).into_iter().next()) {
                let _ = first.focus();
            }
        }
        "ArrowLeft" => {
            let parent = menu.closest(".ctx-sub").ok().flatten().and_then(|s| s.first_element_child());
            if let Some(p) = parent.and_then(|p| p.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = p.focus();
            }
        }
        "Escape" => close_menu(),
        // Enter and Space press the focused entry by themselves.
        "Enter" | " " => {
            ev.stop_propagation();
            return;
        }
        _ => return,
    }
    ev.prevent_default();
    ev.stop_propagation();
}

pub fn close_menu() {
    let u = ui();
    if let Some(m) = u.menu.get_untracked() {
        u.menu.set(None);
        refocus(m.opener);
    }
}

pub fn menu_open() -> bool {
    ui().menu.get_untracked().is_some()
}

// ------------------------------------------------------------------ rendering

#[component]
pub fn Overlays() -> impl IntoView {
    let u = ui();

    // Close the context menu on a mousedown outside it.
    let h = leptos::leptos_dom::helpers::window_event_listener_untyped("mousedown", move |e| {
        if u.menu.get_untracked().is_none() {
            return;
        }
        let inside = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|el| el.closest("#ctx-menu").ok().flatten().is_some());
        if !inside {
            u.menu.set(None);
        }
    });
    on_cleanup(move || h.remove());

    view! {
        <div id="modal-root">{move || u.modal.get().map(|m| view! { <ModalView state=m/> })}</div>
        <crate::settings::SettingsPanel/>
        <crate::versions::VersionsPanel/>
        <div id="toasts" role="status"
            on:pointerenter=move |_| u.toast_hold.set(true)
            on:pointerleave=move |_| u.toast_hold.set(false)
            on:focusin=move |_| u.toast_hold.set(true)
            on:focusout=move |_| u.toast_hold.set(false)>
            <For each=move || u.toasts.with(|l| l.iter().map(|t| t.id).collect::<Vec<_>>()) key=|id| *id let:id>
                {u.toasts.with_untracked(|l| l.iter().find(|t| t.id == id).cloned()).map(|t| view! {
                    <div class="toast" class:error=t.error role=t.error.then_some("alert")>
                        <span>{t.text}</span>
                        {t.action.map(|(label, act)| view! {
                            <button class="toast-btn" on:click=move |_| { hide_toast(id); act(); }>{label}</button>
                        })}
                        <button class="toast-x" title="Dismiss" aria-label="Dismiss" on:click=move |_| hide_toast(id)>{icon_view("x", "")}</button>
                    </div>
                })}
            </For>
        </div>
        {move || u.menu.get().map(|m| view! { <MenuView state=m/> })}
    }
}

#[component]
fn ModalView(state: ModalState) -> impl IntoView {
    let spec = state.spec.clone();
    let (error, busy) = (state.error, state.busy);
    // A click beside the dialog closes it, unless that would lose something typed.
    let sticky = spec.sticky;
    let untouched = {
        let values: Vec<_> = spec.fields.iter().map(|f| f.value.clone()).zip(state.values.iter().copied()).collect();
        move || !sticky && values.iter().all(|(v, s)| s.with_untracked(|s| s == v))
    };
    let primary = spec.buttons.iter().find(|b| b.primary).cloned();
    let fields = spec
        .fields
        .iter()
        .cloned()
        .zip(state.values.iter().copied())
        .map(|(f, val)| {
            let label = f.label.clone();
            let name = f.name.clone();
            let hint = (!f.hint.is_empty()).then(|| view! { <small class="field-hint">{f.hint.clone()}</small> });
            match f.kind {
                FieldKind::Select(opts) => {
                    let cur = f.value.clone();
                    view! {
                        <label>{label}
                            <select name=name on:change=move |ev| val.set(event_target_value(&ev))>
                                {opts.into_iter().map(|(v, l)| { let sel = v == cur; view! { <option value=v selected=sel>{l}</option> } }).collect_view()}
                            </select>
                            {hint}
                        </label>
                    }
                    .into_any()
                }
                FieldKind::Checkbox => view! {
                    <label class="check-row">
                        <input type="checkbox" name=name checked=!f.value.is_empty()
                            on:change=move |ev| val.set(if event_target_checked(&ev) { "true".into() } else { String::new() })/>
                        <span>{label}</span>
                    </label>
                }
                .into_any(),
                FieldKind::Password => view! {
                    <label>{label}
                        <input type="password" name=name autocomplete="off"
                            on:input=move |ev| { val.set(event_target_value(&ev)); error.set(String::new()); }/>
                        {hint}
                    </label>
                }
                .into_any(),
                FieldKind::Date | FieldKind::Time => view! {
                    <label data-field=f.name.clone()>{label}
                        <input type=if matches!(f.kind, FieldKind::Date) { "date" } else { "time" } name=name value=f.value.clone() disabled=f.disabled
                            on:input=move |ev| { val.set(event_target_value(&ev)); error.set(String::new()); }/>
                        {hint}
                    </label>
                }
                .into_any(),
                FieldKind::TextArea => view! {
                    <label data-field=f.name.clone()>{label}
                        <textarea name=name rows="4" prop:value=f.value.clone() disabled=f.disabled
                            on:input=move |ev| { val.set(event_target_value(&ev)); error.set(String::new()); }></textarea>
                        {hint}
                    </label>
                }
                .into_any(),
                FieldKind::Text => view! {
                    <label>{label}
                        <input name=name prop:value=f.value.clone() autocomplete="off" spellcheck="false"
                            placeholder=f.placeholder.clone() data-file-name=f.file_name.then_some("1")
                            on:input=move |ev| { val.set(event_target_value(&ev)); error.set(String::new()); }/>
                        {hint}
                    </label>
                }
                .into_any(),
            }
        })
        .collect_view();
    let buttons = spec
        .buttons
        .iter()
        .cloned()
        .map(|b| {
            let b2 = b.clone();
            let is_primary = b.primary;
            view! {
                <button type=if is_primary { "submit" } else { "button" } class="btn"
                    class:primary=b.primary class:danger=b.danger class:start=b.start
                    disabled=move || busy.get()
                    on:click=move |ev| { if !b2.primary { ev.prevent_default(); finish_modal(Some(&b2)); } }>
                    {b.label.clone()}
                </button>
            }
        })
        .collect_view();
    let msg = spec.message.clone();
    let choices = (!spec.choices.is_empty()).then(|| {
        /// Choices listed at once when there is a field to narrow them.
        const FILTERED: usize = 100;
        let typed = RwSignal::new(String::new());
        let filter = spec.filter;
        let all = StoredValue::new(spec.choices.clone());
        let shown = move || {
            let words = typed.get().to_lowercase();
            all.with_value(|all| {
                all.iter()
                    .filter(|c| {
                        let text = format!("{} {}", c.label, c.hint).to_lowercase();
                        words.split_whitespace().all(|w| text.contains(w))
                    })
                    .take(if filter.is_some() { FILTERED } else { usize::MAX })
                    .cloned()
                    .collect::<Vec<_>>()
            })
        };
        let pick = |value: String| finish_modal(Some(&Btn { value: Some(value), ..Default::default() }));
        let icon = spec.choice_icon;
        view! {
            <div class="modal-choices">
                {(!spec.choices_label.is_empty()).then(|| view! { <h3>{spec.choices_label.clone()}</h3> })}
                {filter.map(|hint| view! {
                    <input type="text" class="modal-filter" aria-label=hint placeholder=hint autocomplete="off" spellcheck="false"
                        on:input=move |ev| typed.set(event_target_value(&ev))
                        on:keydown=move |ev| if ev.key() == "Enter" {
                            ev.prevent_default();
                            if let Some(first) = shown().into_iter().next() {
                                pick(first.value);
                            }
                        }/>
                })}
                <div class:filtered=filter.is_some()>
                    {move || shown().into_iter().map(|c| {
                        let value = c.value;
                        view! {
                            <button type="button" class="modal-choice" title=c.label.clone() disabled=move || busy.get() on:click=move |_| pick(value.clone())>
                                {kind_icon_static(icon)}<span>{c.label.clone()}</span><small>{c.hint}</small>
                            </button>
                        }
                    }).collect_view()}
                    {move || shown().is_empty().then(|| view! { <p class="muted">"Nothing found"</p> })}
                </div>
            </div>
        }
    });
    let rows = (!spec.rows.is_empty()).then(|| {
        view! {
            <div class="modal-rows">
                {spec.rows.iter().cloned().map(|row| view! {
                    <div class="draft-row" class:dim=row.dim>
                        <div>{row.label}<small>{row.hint}</small></div>
                        {row.actions.into_iter().map(|b| {
                            let b2 = b.clone();
                            view! {
                                <button type="button" class="btn" class:danger=b.danger data-value=b.value.clone()
                                    on:click=move |_| finish_modal(Some(&b2))>{b.label.clone()}</button>
                            }
                        }).collect_view()}
                    </div>
                }).collect_view()}
            </div>
        }
    });
    view! {
        <div class="modal-backdrop" on:mousedown=move |ev| {
            if ev.target() == ev.current_target() && untouched() { finish_modal(None); }
        }>
            <form class="modal" class:wide=spec.wide role="dialog" aria-modal="true" aria-label=spec.title.clone()
                on:keydown=move |ev| trap_tab(&ev, ".modal") on:submit=move |ev: web_sys::SubmitEvent| {
                ev.prevent_default();
                finish_modal(primary.as_ref());
            }>
                {spec.help.map(help_button)}
                <h2>{spec.title.clone()}</h2>
                {(!msg.is_empty()).then(|| view! { <p class="modal-msg" inner_html=msg></p> })}
                {fields}
                {move || error.with(|e| !e.is_empty()).then(|| view! { <p class="modal-error" role="alert">{error.get()}</p> })}
                {choices}
                {rows}
                <div class="modal-actions">{buttons}</div>
            </form>
        </div>
    }
}

const WEBSITE: &str = "https://snehangshu2002.github.io/notedeck/";

/// Open a page of NoteDeck's website, such as "docs.html", or a full address in the browser.
pub fn open_help(page: &'static str) {
    spawn(async move {
        let url = if page.starts_with("https://") { page.to_string() } else { format!("{WEBSITE}{page}") };
        let args = serde_json::json!({ "url": url });
        if let Err(e) = crate::tauri::invoke_unit("plugin:opener|open_url", &args).await {
            toast(e, "error");
        }
    });
}

/// The information button that opens a page of the website.
pub fn help_button(page: &'static str) -> impl IntoView {
    view! {
        <button type="button" class="icon-btn small help-btn" title="How this works (opens the website)"
            aria-label="How this works (opens the website)" on:click=move |_| open_help(page)>{icon_view("info", "")}</button>
    }
}

#[component]
fn MenuView(state: MenuState) -> impl IntoView {
    view! {
        <div class="ctx-menu" id="ctx-menu" role="menu" tabindex="-1" on:keydown=menu_key on:contextmenu=|ev| ev.prevent_default()
            on:pointermove=|ev: web_sys::PointerEvent| {
                // The highlight follows the pointer and the arrow keys alike: there is only one.
                let e: web_sys::Event = ev.into();
                if let Some(it) = crate::util::closest(&e, ".ctx-item").and_then(|i| i.dyn_into::<web_sys::HtmlElement>().ok()) {
                    if focused().as_ref() != Some(&it) {
                        let _ = it.focus();
                    }
                }
            }
            style=format!("left:{}px;top:{}px", state.x, state.y)>{menu_items(state.items)}</div>
    }
}

fn menu_items(items: Vec<CtxItem>) -> Vec<AnyView> {
    items
        .into_iter()
        .map(|it| {
            if it.sep {
                return view! { <div class="ctx-sep"></div> }.into_any();
            }
            let action = it.action.clone();
            let icon = if let Some(on) = it.checked {
                icon_view(if on { "tick" } else { "" }, if on { "" } else { "blank" }).into_any()
            } else if it.icon.is_empty() {
                view! { <span class="ic"></span> }.into_any()
            } else {
                icon_view(it.icon, "").into_any()
            };
            let hint = it.hint;
            if !it.sub.is_empty() {
                return view! {
                    <div class="ctx-sub">
                        <button class="ctx-item" role="menuitem" tabindex="-1" aria-haspopup="menu">
                            {icon}<span>{it.label.clone()}</span>{icon_view("chevron", "")}
                        </button>
                        <div class="ctx-menu ctx-flyout">{menu_items(it.sub)}</div>
                    </div>
                }
                .into_any();
            }
            view! {
                <button class="ctx-item" role=if it.checked.is_some() { "menuitemcheckbox" } else { "menuitem" }
                    aria-checked=it.checked.map(|c| c.to_string()) tabindex="-1" class:danger=it.danger on:click=move |_| { close_menu(); action(); }>
                    {icon}<span>{it.label.clone()}</span>
                    {(!hint.is_empty()).then(|| view! { <kbd>{hint}</kbd> })}
                </button>
            }
            .into_any()
        })
        .collect()
}
