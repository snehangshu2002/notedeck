//! Global keyboard shortcuts and window-level handlers.
//!
//! `notedeck_types::shortcuts` lists the commands, their default keys and the fixed viewer keys;
//! the user's changes are in `Config::shortcuts`. Key handling and the help window (F1) use the
//! result of the two, and `run_action` is what each command does.

use std::cell::RefCell;
use std::rc::Rc;

use leptos::ev;
use leptos::leptos_dom::helpers::{window_event_listener, window_event_listener_untyped};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use notedeck_types::shortcuts::{effective, Combo, Command, Overrides, When, GROUPS, TAB_GROUP, VIEWER_KEYS};

use crate::dialogs::{cancel_modal, close_menu, menu_open, modal_open};
use crate::state::{Current, Store};
use crate::util::{closest, icon_view, is_mac, query, spawn, timeout, toast};

type Keys = Rc<Vec<(&'static Command, Vec<Combo>)>>;

thread_local! {
    /// The keys in use, worked out again only when the changes are others.
    static CACHE: RefCell<Option<(Overrides, Keys)>> = const { RefCell::new(None) };
}

fn keys_for(changes: &Overrides) -> Keys {
    CACHE.with_borrow_mut(|cache| match cache {
        Some((seen, keys)) if seen == changes => keys.clone(),
        _ => {
            let keys: Keys = Rc::new(effective(changes));
            *cache = Some((changes.clone(), keys.clone()));
            keys
        }
    })
}

fn first_key(changes: &Overrides, id: &str) -> Option<String> {
    keys_for(changes).iter().find(|(c, _)| c.id == id).and_then(|(_, k)| k.first()).map(|k| shown(&k.format()))
}

/// A combination as this computer's keyboard names it. Only for showing: stored keys say "Ctrl".
pub fn shown(combo: &str) -> String {
    if !is_mac() {
        return combo.to_string();
    }
    // Cmd+Tab belongs to macOS: the Control key is the one that works there.
    let ctrl = if combo.contains("Tab") { "\u{2303}" } else { "\u{2318}" };
    combo.replace("Ctrl", ctrl).replace("Alt", "\u{2325}").replace("Shift", "\u{21e7}")
}

/// The key of a press, lower case. With Option held a Mac reports the character that it types
/// (Option+D: "\u{2202}", Option+N: a dead key), so letters and digits are then read by their place.
pub fn key_name(key: &str, code: &str, alt: bool) -> String {
    if alt && is_mac() {
        if let Some(c) = code.strip_prefix("Key").or_else(|| code.strip_prefix("Digit")).filter(|c| c.len() == 1) {
            return c.to_lowercase();
        }
    }
    key.to_lowercase()
}

/// Do what a command does. False when there is nothing to do, which leaves the key alone.
fn run_action(s: Store, id: &str) -> bool {
    match id {
        "search" => s.open_search(),
        "new-page" => s.new_page_here(),
        "new-note" => s.new_file_here(),
        "open-file" => spawn(async move { s.open_file().await }),
        "open-folder" => spawn(async move { s.add_root().await }),
        "today" => spawn(async move { s.open_today().await }),
        "rename" => {
            let Some(Current::Entry { root, path, .. }) = s.current.get_untracked() else { return false };
            if path.is_empty() || s.is_loose(root) {
                return false;
            }
            spawn(async move { s.rename_entry(root, &path).await });
        }
        "shortcuts" => s.open_shortcuts(),
        "next-tab" => s.cycle_tab(1),
        "prev-tab" => s.cycle_tab(-1),
        "close-tab" => {
            let Some(i) = untrack(|| s.active_tab()) else { return s.tabs.with_untracked(|t| !t.is_empty()) };
            spawn(async move { s.close_tab(i).await });
        }
        "reopen-tab" => spawn(async move { s.reopen_closed_tab().await }),
        "back" => spawn(async move { s.nav_history(-1).await }),
        "forward" => spawn(async move { s.nav_history(1).await }),
        "view-edit" => {
            let on = !s.edit.get_untracked();
            spawn(async move { s.set_edit(on).await });
        }
        "find" => return s.open_find(),
        "companion-note" => {
            if !s.is_file_open() {
                return false;
            }
            s.toggle_notes(None);
        }
        "toggle-sidebar" | "sidebar-not-typing" => s.toggle_sidebar(),
        "focus-mode" => s.toggle_zen(),
        "save" => spawn(async move {
            s.save(false).await;
        }),
        "toggle-favorite" => {
            if !s.is_file_open() || matches!(s.current.get_untracked(), Some(Current::Entry { root, .. }) if s.is_loose(root)) {
                return false;
            }
            spawn(async move { s.toggle_favorite_current().await });
        }
        // The others are commands of the search palette, under the same ids.
        _ => {
            s.close_search();
            crate::search::run_command(s, id);
        }
    }
    true
}

fn go_to_nth(s: Store, n: usize) -> bool {
    let len = s.tabs.with_untracked(|t| t.len());
    if len == 0 {
        return false;
    }
    if n == 9 || n <= len {
        s.go_to_tab(if n == 9 { len - 1 } else { n - 1 });
    }
    true
}

/// A key press, from this page or from inside a preview frame.
struct Press {
    /// Lower case, as in `KeyboardEvent.key`.
    key: String,
    code: String,
    ctrl: bool,
    shift: bool,
    alt: bool,
}

impl Press {
    fn of(e: &web_sys::KeyboardEvent) -> Self {
        Press { key: key_name(&e.key(), &e.code(), e.alt_key()), code: e.code(), ctrl: e.ctrl_key() || e.meta_key(), shift: e.shift_key(), alt: e.alt_key() }
    }

    fn matches(&self, combo: &Combo) -> bool {
        combo.matches(&self.key, self.ctrl, self.shift, self.alt)
    }
}

/// Run the shortcut for a key press. True when there was one.
fn dispatch(store: Store, p: &Press, typing: bool, phase: impl Fn(When) -> bool) -> bool {
    let keys = store.config.with_untracked(|c| keys_for(&c.shortcuts));
    for (c, combos) in keys.iter() {
        if phase(c.when) && !(c.when == When::NotTyping && typing) && combos.iter().any(|k| p.matches(k)) {
            return run_action(store, c.id);
        }
    }
    if phase(When::First) && p.ctrl && !p.shift && !p.alt {
        if let Some(n) = p.code.strip_prefix("Digit").and_then(|d| d.parse().ok()).filter(|n| *n > 0) {
            return go_to_nth(store, n);
        }
    }
    false
}

/// A key press the page in a preview frame passed on (`frame-keys.js`).
pub fn from_frame(store: Store, get: impl Fn(&str) -> JsValue) {
    if crate::applock::is_locked() || modal_open() || store.shortcuts_open.get_untracked() {
        return;
    }
    let flag = |k: &str| get(k).as_bool().unwrap_or(false);
    let text = |k: &str| get(k).as_string().unwrap_or_default();
    let p = Press { key: key_name(&text("key"), &text("code"), flag("alt")), code: text("code"), ctrl: flag("ctrl"), shift: flag("shift"), alt: flag("alt") };
    if p.key == "escape" {
        escape(store);
    } else {
        dispatch(store, &p, false, |_| true);
    }
}

pub fn install(store: Store) {
    // First chance: shortcuts that must also work where the editor has its own use for the key.
    let first = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
        if crate::applock::is_locked() {
            return;
        }
        // While a new key is recorded, nothing else gets to see the press.
        if store.recording.get_untracked().is_some() {
            crate::shortcuts_page::record_key(store, &e);
            return;
        }
        if store.shortcuts_open.get_untracked() {
            e.stop_propagation();
            let p = Press::of(&e);
            let closes = store.config.with_untracked(|c| keys_for(&c.shortcuts))
                .iter()
                .any(|(c, k)| c.id == "shortcuts" && k.iter().any(|k| p.matches(k)));
            if e.key() == "Escape" || closes {
                e.prevent_default();
                store.shortcuts_open.set(false);
            }
            return;
        }
        let p = Press::of(&e);
        if p.ctrl && p.alt && !p.shift && p.key == "l" && !modal_open() {
            e.prevent_default();
            e.stop_propagation();
            crate::applock::lock_now();
            return;
        }
        if !modal_open() && !store.bulk_open.get_untracked() && dispatch(store, &p, false, |w| w == When::First) {
            e.prevent_default();
            e.stop_propagation();
        }
    });
    if let Some(w) = web_sys::window() {
        let _ = w.add_event_listener_with_callback_and_bool("keydown", first.as_ref().unchecked_ref(), true);
    }
    first.forget();

    // Changed in another window (or this one).
    spawn(async move {
        let _ = crate::tauri::listen("shortcuts-changed", move |p: JsValue| {
            if let Ok(changes) = serde_wasm_bindgen::from_value::<Overrides>(p) {
                if store.config.with_untracked(|c| c.shortcuts != changes) {
                    store.config.update(|c| c.shortcuts = changes);
                }
            }
        })
        .await;
    });

    let h = window_event_listener(ev::keydown, move |e| on_key(store, e));
    on_cleanup(move || h.remove());

    // Click outside the outline or tags popover closes it.
    let h2 = window_event_listener_untyped("mousedown", move |e| {
        if store.outline_open.get_untracked() && closest(&e, "#toc-popover").is_none() && closest(&e, "#tb-outline").is_none() {
            store.close_outline();
        }
        if store.tags_open.get_untracked() && closest(&e, ".tags-edit").is_none() {
            store.tags_open.set(false);
        }
    });
    on_cleanup(move || h2.remove());

    // Warn before leaving with unsaved work.
    let h3 = window_event_listener_untyped("beforeunload", move |e| {
        if store.dirty.get_untracked() || store.notes_dirty.get_value() {
            e.prevent_default();
            let _ = js_sys::Reflect::set(&e, &JsValue::from_str("returnValue"), &JsValue::from_str(""));
        }
    });
    on_cleanup(move || h3.remove());

    // Rows of the tree and of file lists: double-click or Ctrl+click opens a permanent tab,
    // a middle click opens one in the background.
    const ROWS: &str = "#sidebar .row[data-path], .fl-row[data-path], .recent-card[data-path]";
    let row = |e: &web_sys::Event| closest(e, ROWS).map(|r| crate::sidebar::row_target(&r));
    let pin = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        if e.type_() == "dblclick" || e.ctrl_key() || e.meta_key() {
            if let Some(t) = row(&e) {
                store.pin_tab(t.root, &t.path);
            }
        }
    });
    let aux = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        let Some(t) = row(&e).filter(|_| e.button() == 1) else { return };
        e.prevent_default();
        if e.type_() == "auxclick" {
            let kind = store.find_node(t.root, &t.path).map(|n| (n.kind, n.is_dir));
            if let Some((kind, is_dir)) = kind {
                store.open_in_background(crate::state::Target { kind, is_dir, ..t });
            }
        }
    });
    if let Some(w) = web_sys::window() {
        for name in ["click", "dblclick"] {
            let _ = w.add_event_listener_with_callback_and_bool(name, pin.as_ref().unchecked_ref(), true);
        }
        // "mousedown": keeps the middle button from starting to scroll.
        for name in ["mousedown", "auxclick"] {
            let _ = w.add_event_listener_with_callback(name, aux.as_ref().unchecked_ref());
        }
    }
    pin.forget();
    aux.forget();

    guard_close(store);
    crate::recovery::watch_typing(store);
}

/// While there is unsaved text, closing the window saves it first (or asks).
fn guard_close(store: Store) {
    let current = || {
        let win = js_sys::Reflect::get(&js_sys::global(), &"__TAURI__".into()).ok()?;
        let api = js_sys::Reflect::get(&win, &"window".into()).ok()?;
        crate::util::js_call(&api, "getCurrentWindow", &[])
    };
    let unlisten: StoredValue<Option<js_sys::Function>, LocalStorage> = StoredValue::new_local(None);
    let asking = StoredValue::new(false);
    let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        if asking.get_value() {
            return;
        }
        asking.set_value(true);
        spawn(async move {
            // Keys pressed just before closing may still be on their way: let them arrive, and
            // save again if they changed something.
            let mut ok = store.confirm_leave().await;
            while ok {
                crate::util::sleep(120).await;
                if !store.dirty.get_untracked() {
                    break;
                }
                ok = store.confirm_leave().await;
            }
            if ok {
                store.flush_notes_save().await;
                if let Some(w) = current() {
                    crate::util::js_call(&w, "destroy", &[]);
                }
            }
            asking.set_value(false);
        });
    });
    let on_close = StoredValue::new_local(on_close);
    // From the start of editing, not from the first change: attaching takes a moment, in which
    // closing the window would lose what was just typed.
    let unsaved = Memo::new(move |_| store.edit.get() || store.dirty.get() || store.notes_status.with(|s| s.starts_with("Saving")));
    // Listening only while needed: without a listener the window closes by itself, always.
    Effect::new(move |_| {
        if !unsaved.get() {
            if let Some(f) = unlisten.try_update_value(|u| u.take()).flatten() {
                let _ = f.call0(&JsValue::NULL);
            }
            return;
        }
        spawn(async move {
            let Some(w) = current() else { return };
            let cb = on_close.with_value(|c| c.as_ref().clone());
            let Some(p) = crate::util::js_call(&w, "listen", &["tauri://close-requested".into(), cb]) else { return };
            let Ok(f) = wasm_bindgen_futures::JsFuture::from(js_sys::Promise::from(p)).await else { return };
            let Ok(f) = f.dyn_into::<js_sys::Function>() else { return };
            let old = if unsaved.get_untracked() { unlisten.try_update_value(|u| u.replace(f)).flatten() } else { Some(f) };
            if let Some(old) = old {
                let _ = old.call0(&JsValue::NULL);
            }
        });
    });
}

fn on_key(store: Store, e: web_sys::KeyboardEvent) {
    if crate::applock::is_locked() {
        return;
    }
    if modal_open() {
        if e.key() == "Escape" {
            e.prevent_default();
            e.stop_propagation();
            cancel_modal();
        }
        return;
    }
    if store.bulk_open.get_untracked() {
        match e.key().as_str() {
            "Escape" => {
                e.prevent_default();
                store.close_bulk();
            }
            "Tab" => crate::dialogs::trap_tab(&e, ".bulk-panel"),
            _ => {}
        }
        return;
    }
    if e.default_prevented() {
        return;
    }
    if e.key() == "Escape" {
        escape(store);
        return;
    }
    let typing = {
        let ev: &web_sys::Event = e.as_ref();
        closest(ev, "input, textarea, select, [contenteditable=\"true\"], .editor").is_some()
    };
    if dispatch(store, &Press::of(&e), typing, |w| w != When::First) {
        e.prevent_default();
    }
}

fn escape(store: Store) {
    if menu_open() {
        close_menu();
        return;
    }
    if store.tags_open.get_untracked() {
        store.tags_open.set(false);
        return;
    }
    store.close_search();
    if store.find_open.get_untracked() {
        store.close_find(false);
    }
    store.close_outline();
}

impl Store {
    /// The first key of a command, for tooltips; follows changes.
    pub fn key_of(self, id: &str) -> Option<String> {
        self.config.with(|c| first_key(&c.shortcuts, id))
    }

    /// The same, for menus and messages made on the spot.
    pub fn key_of_untracked(self, id: &str) -> Option<String> {
        self.config.with_untracked(|c| first_key(&c.shortcuts, id))
    }

    /// "Back (Alt+Left)", or just the label when the command has no key.
    pub fn tip(self, label: &str, id: &str) -> String {
        match self.key_of(id) {
            Some(k) => format!("{label} ({k})"),
            None => label.to_string(),
        }
    }

    /// The help window listing every shortcut (F1).
    pub fn open_shortcuts(self) {
        self.close_search();
        self.shortcuts_open.set(true);
        timeout(0, || {
            if let Some(b) = query("#shortcuts-close").and_then(|b| b.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = b.focus();
            }
        });
    }

    /// Focus mode: full screen with only the toolbar and the document.
    pub fn toggle_zen(self) {
        let on = !self.zen.get_untracked();
        self.zen.set(on);
        let win = js_sys::Reflect::get(&js_sys::global(), &"__TAURI__".into())
            .and_then(|t| js_sys::Reflect::get(&t, &"window".into()))
            .ok()
            .and_then(|api| crate::util::js_call(&api, "getCurrentWindow", &[]));
        if let Some(w) = win {
            crate::util::js_call(&w, "setFullscreen", &[JsValue::from_bool(on)]);
        }
        if on {
            toast("Focus mode. Press F11 to leave.", "info");
        }
    }
}

/// `Ctrl+K` as key caps.
pub fn key_caps(combo: &str) -> impl IntoView {
    shown(combo).split('+').map(|k| view! { <kbd>{k.to_string()}</kbd> }).collect_view()
}

/// Alternatives such as `["Ctrl+K", "Ctrl+P"]` as key caps with "or" between.
fn alternatives(keys: Vec<String>) -> impl IntoView {
    keys.into_iter().enumerate().map(|(i, c)| view! {
        {(i > 0).then(|| view! { <span class="or">"or"</span> })}
        <span class="combo">{key_caps(&c)}</span>
    }).collect_view()
}

fn help_row(label: &'static str, keys: Vec<String>) -> impl IntoView {
    view! {
        <div>
            <dt>{label}</dt>
            <dd>{if keys.is_empty() { view! { <span class="or">"Not set"</span> }.into_any() } else { alternatives(keys).into_any() }}</dd>
        </div>
    }
}

#[component]
pub fn ShortcutsHelp() -> impl IntoView {
    let store = crate::state::use_store();
    let close = move || store.shortcuts_open.set(false);
    move || {
        store.shortcuts_open.get().then(|| {
            let keys = store.config.with(|c| keys_for(&c.shortcuts));
            view! {
                <div class="modal-backdrop" on:mousedown=move |ev| {
                    if ev.target() == ev.current_target() { close(); }
                }>
                    <div class="modal shortcuts" role="dialog" aria-modal="true" aria-labelledby="shortcuts-title">
                        <div class="shortcuts-head">
                            <h2 id="shortcuts-title">"Keyboard shortcuts"</h2>
                            <button class="btn small" id="shortcuts-change" on:click=move |_| {
                                close();
                                store.open_settings_at("shortcuts");
                            }>"Change shortcuts\u{2026}"</button>
                            <button class="icon-btn" id="shortcuts-close" title="Close (Esc)" aria-label="Close" on:click=move |_| close()>{icon_view("x", "")}</button>
                        </div>
                        <div class="shortcuts-groups">
                            {GROUPS.iter().map(|&group| {
                                // Commands without a key are listed only if they had one by default.
                                let commands = keys.iter()
                                    .filter(|(c, k)| c.group == group && !(k.is_empty() && c.keys.is_empty()))
                                    .map(|(c, k)| help_row(c.label, k.iter().map(Combo::format).collect()))
                                    .collect_view();
                                let digits = (group == TAB_GROUP).then(|| help_row("Go to a tab (9: the last one)", vec!["Ctrl+1 to 9".into()]));
                                let fixed: Vec<_> = VIEWER_KEYS.iter().filter(|f| f.0 == group).collect();
                                let empty = digits.is_none() && fixed.is_empty()
                                    && keys.iter().all(|(c, k)| c.group != group || k.is_empty() && c.keys.is_empty());
                                (!empty).then(|| view! {
                                    <section>
                                        <h3>{group}</h3>
                                        <dl>
                                            {commands}
                                            {digits}
                                            {fixed.into_iter().map(|&(_, k, label)| help_row(label, k.split(" / ").map(String::from).collect())).collect_view()}
                                        </dl>
                                    </section>
                                })
                            }).collect_view()}
                        </div>
                    </div>
                </div>
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_matches_a_combination() {
        let p = Press { key: "arrowleft".into(), code: String::new(), ctrl: false, shift: false, alt: true };
        assert!(p.matches(&Combo::parse("Alt+Left").unwrap()));
        assert!(!p.matches(&Combo::parse("Ctrl+Left").unwrap()));
    }
}
