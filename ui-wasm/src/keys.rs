//! Global keyboard shortcuts and window-level handlers.
//!
//! `SHORTCUTS` is the one list of them: it drives the key handling and the help window (F1).
//! Keys that belong to a viewer are listed there without an action.

use leptos::ev;
use leptos::leptos_dom::helpers::{window_event_listener, window_event_listener_untyped};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::dialogs::{cancel_modal, close_menu, menu_open, modal_open};
use crate::state::{Current, Store};
use crate::util::{closest, icon_view, query, spawn, timeout, toast};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum When {
    /// Before the editor or viewer sees the key.
    First,
    /// Unless the editor or viewer used the key.
    Free,
    /// Only while no text is being edited.
    NotTyping,
}

#[derive(Clone, Copy)]
enum Act {
    /// Handled by a viewer; listed for the help window only.
    Viewer,
    /// Returns false when there is nothing to do, which leaves the key alone.
    Run(When, fn(Store) -> bool),
    /// Ctrl+1 to Ctrl+9.
    Digit(fn(Store, usize) -> bool),
}

pub struct Shortcut {
    /// Alternatives separated by " / ".
    pub keys: &'static str,
    pub label: &'static str,
    act: Act,
}

const fn run(keys: &'static str, label: &'static str, when: When, f: fn(Store) -> bool) -> Shortcut {
    Shortcut { keys, label, act: Act::Run(when, f) }
}

const fn viewer(keys: &'static str, label: &'static str) -> Shortcut {
    Shortcut { keys, label, act: Act::Viewer }
}

use When::*;

pub const SHORTCUTS: &[(&str, &[Shortcut])] = &[
    (
        "General",
        &[
            run("Ctrl+K / Ctrl+P", "Search and commands", Free, |s| {
                s.open_search();
                true
            }),
            run("Ctrl+N", "New note in the current folder", Free, |s| {
                let Some((root, dir)) = s.drop_target() else { return false };
                spawn(async move { s.new_note(root, &dir).await });
                true
            }),
            run("Ctrl+O", "Open a file", Free, |s| {
                spawn(async move { s.open_file().await });
                true
            }),
            run("Ctrl+Shift+O", "Add a folder as library", Free, |s| {
                spawn(async move { s.add_root().await });
                true
            }),
            run("Alt+D", "Today's note", First, |s| {
                spawn(async move { s.open_today().await });
                true
            }),
            run("F2", "Rename the open file", Free, |s| {
                let Some(Current::Entry { root, path, .. }) = s.current.get_untracked() else { return false };
                if path.is_empty() {
                    return false;
                }
                spawn(async move { s.rename_entry(root, &path).await });
                true
            }),
            run("F1 / Ctrl+/", "Keyboard shortcuts", Free, |s| {
                s.open_shortcuts();
                true
            }),
        ],
    ),
    (
        "Tabs and history",
        &[
            run("Ctrl+Tab / Ctrl+PageDown", "Next tab", First, |s| {
                s.cycle_tab(1);
                true
            }),
            run("Ctrl+Shift+Tab / Ctrl+PageUp", "Previous tab", First, |s| {
                s.cycle_tab(-1);
                true
            }),
            Shortcut { keys: "Ctrl+1 to 9", label: "Go to a tab (9: the last one)", act: Act::Digit(go_to_nth) },
            run("Ctrl+W", "Close the tab", First, |s| {
                let Some(i) = untrack(|| s.active_tab()) else { return s.tabs.with_untracked(|t| !t.is_empty()) };
                spawn(async move { s.close_tab(i).await });
                true
            }),
            run("Ctrl+Shift+T", "Reopen the last closed tab", First, |s| {
                spawn(async move { s.reopen_closed_tab().await });
                true
            }),
            run("Alt+Left", "Back", First, |s| {
                spawn(async move { s.nav_history(-1).await });
                true
            }),
            run("Alt+Right", "Forward", First, |s| {
                spawn(async move { s.nav_history(1).await });
                true
            }),
        ],
    ),
    (
        "View",
        &[
            run("Ctrl+E", "Switch between view and edit", Free, |s| {
                let on = !s.edit.get_untracked();
                spawn(async move { s.set_edit(on).await });
                true
            }),
            run("Ctrl+F", "Find in the document", Free, |s| s.open_find()),
            run("Alt+N", "Companion note", Free, |s| {
                if !s.is_file_open() {
                    return false;
                }
                s.toggle_notes(None);
                true
            }),
            run("Ctrl+\\", "Show or hide the sidebar", First, |s| {
                s.toggle_sidebar();
                true
            }),
            run("Ctrl+B", "The same, while not editing text", NotTyping, |s| {
                s.toggle_sidebar();
                true
            }),
            run("F11", "Focus mode", First, |s| {
                s.toggle_zen();
                true
            }),
            viewer("Ctrl+Plus / Ctrl+Minus / Ctrl+0", "Zoom a PDF or picture in, out, to fit"),
            viewer("Ctrl+Wheel", "Zoom a PDF or picture at the pointer"),
        ],
    ),
    (
        "Editing",
        &[
            run("Ctrl+S", "Save", Free, |s| {
                spawn(async move {
                    s.save(false).await;
                });
                true
            }),
            viewer("Ctrl+E", "Markdown: switch between Live, Split and Source"),
            viewer("Ctrl+B / Ctrl+I", "Markdown and LaTeX: bold, italic"),
            viewer("Ctrl+K", "Markdown: link"),
            viewer("Ctrl+`", "Markdown: code"),
            viewer("Ctrl+M", "LaTeX: inline math"),
            viewer("Ctrl+Enter", "Markdown: tick a task. LaTeX: compile. Notebook: run the cell"),
            viewer("Ctrl+J", "LaTeX: show this line in the PDF"),
            viewer("F12", "LaTeX: go to the file, label or citation"),
            viewer("Ctrl+Alt+1 / Ctrl+Alt+2 / Ctrl+Alt+3", "LaTeX: source, both, PDF"),
            viewer("Ctrl+Alt+O", "LaTeX: contents and files"),
            viewer("Click / Double-click / Ctrl+Click", "LaTeX: in the PDF, go to the word in the source (click: beside the source)"),
            viewer("Shift+Enter", "Notebook: run the cell and go to the next"),
            viewer("Alt+Enter", "Notebook: run the cell and add one below"),
            viewer("F2 / Enter", "Spreadsheet: edit the cell"),
            viewer("Ctrl+C / Ctrl+X / Ctrl+V", "Spreadsheet: copy, cut, paste cells"),
            viewer("Ctrl+Z / Ctrl+Y", "Spreadsheet: undo, redo"),
        ],
    ),
];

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
        Press { key: e.key().to_lowercase(), code: e.code(), ctrl: e.ctrl_key() || e.meta_key(), shift: e.shift_key(), alt: e.alt_key() }
    }

    fn matches(&self, combo: &str) -> bool {
        let (mut ctrl, mut shift, mut alt, mut key) = (false, false, false, String::new());
        for part in combo.split('+') {
            match part {
                "Ctrl" => ctrl = true,
                "Shift" => shift = true,
                "Alt" => alt = true,
                "Left" => key = "arrowleft".into(),
                "Right" => key = "arrowright".into(),
                k => key = k.to_lowercase(),
            }
        }
        // Symbols such as "/" need Shift on some keyboards.
        let symbol = key.len() == 1 && !key.as_bytes()[0].is_ascii_alphanumeric();
        self.key == key && self.ctrl == ctrl && self.alt == alt && (self.shift == shift || symbol)
    }
}

/// Run the shortcut for a key press. True when there was one.
fn dispatch(store: Store, p: &Press, typing: bool, phase: impl Fn(When) -> bool) -> bool {
    for s in SHORTCUTS.iter().flat_map(|(_, list)| list.iter()) {
        match s.act {
            Act::Run(when, f) if phase(when) && !(when == NotTyping && typing) => {
                if s.keys.split(" / ").any(|c| p.matches(c)) {
                    return f(store);
                }
            }
            Act::Digit(f) if phase(First) && p.ctrl && !p.shift && !p.alt => {
                if let Some(n) = p.code.strip_prefix("Digit").and_then(|d| d.parse().ok()).filter(|n| *n > 0) {
                    return f(store, n);
                }
            }
            _ => {}
        }
    }
    false
}

/// A key press the page in a preview frame passed on (`frame-keys.js`).
pub fn from_frame(store: Store, get: impl Fn(&str) -> JsValue) {
    if modal_open() || store.shortcuts_open.get_untracked() {
        return;
    }
    let flag = |k: &str| get(k).as_bool().unwrap_or(false);
    let text = |k: &str| get(k).as_string().unwrap_or_default();
    let p = Press { key: text("key").to_lowercase(), code: text("code"), ctrl: flag("ctrl"), shift: flag("shift"), alt: flag("alt") };
    if p.key == "escape" {
        escape(store);
    } else {
        dispatch(store, &p, false, |_| true);
    }
}

pub fn install(store: Store) {
    // First chance: shortcuts that must also work where the editor has its own use for the key.
    let first = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
        if store.shortcuts_open.get_untracked() {
            e.stop_propagation();
            if e.key() == "Escape" || e.key() == "F1" {
                e.prevent_default();
                store.shortcuts_open.set(false);
            }
            return;
        }
        if !modal_open() && !store.bulk_open.get_untracked() && dispatch(store, &Press::of(&e), false, |w| w == First) {
            e.prevent_default();
            e.stop_propagation();
        }
    });
    if let Some(w) = web_sys::window() {
        let _ = w.add_event_listener_with_callback_and_bool("keydown", first.as_ref().unchecked_ref(), true);
    }
    first.forget();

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
    if dispatch(store, &Press::of(&e), typing, |w| w != First) {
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
fn key_caps(combo: &'static str) -> impl IntoView {
    combo.split('+').map(|k| view! { <kbd>{k}</kbd> }).collect_view()
}

#[component]
pub fn ShortcutsHelp() -> impl IntoView {
    let store = crate::state::use_store();
    let close = move || store.shortcuts_open.set(false);
    move || {
        store.shortcuts_open.get().then(|| {
            view! {
                <div class="modal-backdrop" on:mousedown=move |ev| {
                    if ev.target() == ev.current_target() { close(); }
                }>
                    <div class="modal shortcuts" role="dialog" aria-modal="true" aria-labelledby="shortcuts-title">
                        <div class="shortcuts-head">
                            <h2 id="shortcuts-title">"Keyboard shortcuts"</h2>
                            <button class="icon-btn" id="shortcuts-close" title="Close (Esc)" aria-label="Close" on:click=move |_| close()>{icon_view("x", "")}</button>
                        </div>
                        <div class="shortcuts-groups">
                            {SHORTCUTS.iter().map(|(group, list)| view! {
                                <section>
                                    <h3>{*group}</h3>
                                    <dl>
                                        {list.iter().map(|s| view! {
                                            <div>
                                                <dt>{s.label}</dt>
                                                <dd>{s.keys.split(" / ").enumerate().map(|(i, c)| view! {
                                                    {(i > 0).then(|| view! { <span class="or">"or"</span> })}
                                                    <span class="combo">{key_caps(c)}</span>
                                                }).collect_view()}</dd>
                                            </div>
                                        }).collect_view()}
                                    </dl>
                                </section>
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

    fn press(key: &str, ctrl: bool, shift: bool, alt: bool) -> Press {
        Press { key: key.to_lowercase(), code: String::new(), ctrl, shift, alt }
    }

    #[test]
    fn combos_match_exactly() {
        assert!(press("K", true, false, false).matches("Ctrl+K"));
        assert!(!press("K", true, true, false).matches("Ctrl+K"));
        assert!(press("T", true, true, false).matches("Ctrl+Shift+T"));
        assert!(!press("t", true, false, false).matches("Ctrl+Shift+T"));
        assert!(press("ArrowLeft", false, false, true).matches("Alt+Left"));
        assert!(press("PageDown", true, false, false).matches("Ctrl+PageDown"));
        assert!(press("\\", true, false, false).matches("Ctrl+\\"));
        // Shift+7 on a German keyboard.
        assert!(press("/", true, true, false).matches("Ctrl+/"));
        assert!(press("F11", false, false, false).matches("F11"));
    }

    #[test]
    fn no_shortcut_has_two_actions() {
        let mut seen = std::collections::HashSet::new();
        for s in SHORTCUTS.iter().flat_map(|(_, l)| l.iter()).filter(|s| !matches!(s.act, Act::Viewer)) {
            for k in s.keys.split(" / ") {
                assert!(seen.insert(k), "{k} is bound twice");
            }
        }
    }
}
