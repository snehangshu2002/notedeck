//! What is typed right after "New Page", before its editor is there.
//!
//! From the click until the editor takes over, printable characters, Enter and Backspace are kept
//! and then typed into the page. Anything that shows the user meant something else (a press of
//! the pointer, Escape, a shortcut, a dialog, another input) ends it and nothing is typed.

use std::cell::RefCell;

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

/// A page that takes longer than this to open gets nothing typed into it.
const PATIENCE_MS: u64 = 5_000;

struct Pending {
    keys: Vec<String>,
    /// (root, path) of the page, once it is made.
    page: Option<(u32, String)>,
    key: Closure<dyn FnMut(web_sys::KeyboardEvent)>,
    press: Closure<dyn FnMut(web_sys::Event)>,
    number: u32,
}

thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static COUNT: RefCell<u32> = const { RefCell::new(0) };
}

fn end() -> Option<Pending> {
    let pending = PENDING.with_borrow_mut(Option::take)?;
    if let Some(w) = web_sys::window() {
        let _ = w.remove_event_listener_with_callback_and_bool("keydown", pending.key.as_ref().unchecked_ref(), true);
        let _ = w.remove_event_listener_with_callback_and_bool("pointerdown", pending.press.as_ref().unchecked_ref(), true);
    }
    Some(pending)
}

/// The listener that is running can't be dropped from inside itself.
pub fn cancel() {
    if let Some(pending) = end() {
        crate::util::timeout(0, move || drop(pending));
    }
}

fn pressed(e: &web_sys::KeyboardEvent) {
    let key = e.key();
    // AltGr arrives as Ctrl+Alt and types a character.
    let shortcut = e.meta_key() || (e.ctrl_key() != e.alt_key()) && (e.ctrl_key() || e.alt_key());
    let elsewhere = e
        .target()
        .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
        .is_some_and(|t| t.is_content_editable() || matches!(t.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT"));
    if matches!(key.as_str(), "Shift" | "Control" | "Alt" | "AltGraph" | "CapsLock") {
        return;
    }
    // Composed text can't be kept.
    if shortcut || elsewhere || e.is_composing() || crate::dialogs::modal_open() || matches!(key.as_str(), "Escape" | "Process" | "Dead") {
        cancel();
        return;
    }
    if key.chars().count() == 1 || key == "Enter" || key == "Backspace" {
        e.prevent_default();
        e.stop_propagation();
        PENDING.with_borrow_mut(|p| {
            if let Some(p) = p {
                p.keys.push(key);
            }
        });
    }
}

/// "New Page" was asked for.
pub fn start() {
    cancel();
    let Some(w) = web_sys::window() else { return };
    // The button that was pressed must not take Enter or Space again.
    if let Some(focused) = w.document().and_then(|d| d.active_element()).and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = focused.blur();
    }
    let key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(|e: web_sys::KeyboardEvent| pressed(&e));
    let press = Closure::<dyn FnMut(web_sys::Event)>::new(|_| cancel());
    let _ = w.add_event_listener_with_callback_and_bool("keydown", key.as_ref().unchecked_ref(), true);
    let _ = w.add_event_listener_with_callback_and_bool("pointerdown", press.as_ref().unchecked_ref(), true);
    let number = COUNT.with_borrow_mut(|n| {
        *n = n.wrapping_add(1);
        *n
    });
    PENDING.set(Some(Pending { keys: Vec::new(), page: None, key, press, number }));
    crate::util::timeout(PATIENCE_MS, move || {
        if PENDING.with_borrow(|p| p.as_ref().is_some_and(|p| p.number == number)) {
            cancel();
        }
    });
}

/// The page that was made: only its editor gets the keys.
pub fn page(root: u32, path: &str) {
    PENDING.with_borrow_mut(|p| {
        if let Some(p) = p {
            p.page = Some((root, path.to_string()));
        }
    });
}

/// The editor of `path` is there: what was typed for it.
pub fn take(root: u32, path: &str) -> Option<Vec<String>> {
    let mine = PENDING.with_borrow(|p| p.as_ref().and_then(|p| p.page.as_ref()).is_some_and(|(r, p)| *r == root && p == path));
    if !mine {
        return None;
    }
    end().map(|mut p| std::mem::take(&mut p.keys))
}
