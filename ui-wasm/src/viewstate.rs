//! Where the user was in each file, for the session: view or edit mode, scroll position, cursor.
//!
//! The shell asks for it just before a viewer is unmounted and gives it back when the same file
//! opens again in the same mode. A viewer takes part in one of these ways:
//! - It calls `ctx.keep_view` with a function returning its state as JSON, and applies
//!   `ctx.saved_view` when it is ready (CodeMirror editors: `ctx.track_editor(&editor)`).
//! - It remembers its place itself (Markdown view, PDF): `ctx.keep_view` with `|| None`, or
//!   nothing for a `.pdf-container`.
//! - It does nothing: the shell restores the scroll position of the elements inside `#viewer`,
//!   and the scroll position of a preview frame.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use leptos::prelude::*;
use serde_json::{json, Value};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlIFrameElement};

use crate::state::{key, Current, MainView, Store};
use crate::util::{by_id, document, query, sleep, spawn};

pub type GetState = Rc<dyn Fn() -> Option<Value>>;

/// What is remembered of one file.
#[derive(Default, Clone)]
struct Saved {
    edit: bool,
    /// State per mode: [view, edit].
    state: [Option<Value>; 2],
}

/// The mounted viewer.
#[derive(Default)]
struct Live {
    edit: bool,
    getter: Option<GetState>,
    /// Scroll position (0..1) of the preview frame in view mode, as it reports it.
    frame: Option<f64>,
    /// The frame still has to be scrolled to `frame`: until when to keep trying.
    frame_until: f64,
    /// Bumped by the user scrolling or clicking: a restore still waiting for content gives up.
    touched: u32,
}

thread_local! {
    static FILES: RefCell<HashMap<String, Saved>> = RefCell::new(HashMap::new());
    static LIVE: RefCell<Live> = RefCell::new(Live::default());
    /// Set by a View/Edit switch: open the other mode at the same place in the text.
    static PLACE: RefCell<bool> = const { RefCell::new(false) };
}

const RESTORE_MS: f64 = 6_000.0;

/// The mode the file was last shown in, if it was opened this session.
pub fn last_mode(root: u32, path: &str) -> Option<bool> {
    FILES.with_borrow(|f| f.get(&key(root, path)).map(|s| s.edit))
}

/// A file just made: nothing remembered of an earlier one of the same name applies to it.
pub fn forget(root: u32, path: &str) {
    FILES.with_borrow_mut(|f| f.remove(&key(root, path)));
}

/// `delta` characters were added (or taken away) at the start of the file: move the remembered
/// cursor of its editor along.
pub fn shift_cursor(root: u32, path: &str, delta: i64) {
    FILES.with_borrow_mut(|f| {
        let Some(state) = f.get_mut(&key(root, path)).and_then(|s| s.state[1].as_mut()) else { return };
        for field in ["anchor", "head", "line"] {
            if let Some(n) = state.get(field).and_then(Value::as_i64) {
                state[field] = json!((n + delta).max(0));
            }
        }
    });
}

/// The next mount is the same file in the other mode: keep the place.
pub fn keep_place() {
    PLACE.set(true);
}

/// Stop a restore that is waiting for content: the viewer is being sent somewhere else.
pub fn cancel_restore() {
    LIVE.with_borrow_mut(|l| {
        l.touched += 1;
        l.frame_until = 0.0;
    });
}

/// A viewer registered its own state function.
pub fn set_getter(f: GetState) {
    LIVE.with_borrow_mut(|l| {
        l.getter = Some(f);
        l.frame_until = 0.0; // it scrolls its preview frame itself, too
    });
}

/// Start tracking a viewer that is about to mount; returns the state it left last time.
pub fn begin(root: u32, path: &str, edit: bool) -> Option<Value> {
    let saved = FILES.with_borrow(|f| f.get(&key(root, path)).cloned()).unwrap_or_default();
    let mut state = saved.state[edit as usize].clone();
    if PLACE.take() {
        if let Some(r) = saved.state[!edit as usize].as_ref().and_then(|s| s.get("ratio")).and_then(Value::as_f64) {
            let mut v = state.take().unwrap_or_else(|| json!({}));
            v["place"] = json!(r);
            state = Some(v);
        }
    }
    LIVE.with_borrow_mut(|l| {
        let touched = l.touched + 1;
        *l = Live { edit, touched, ..Live::default() };
        if !edit {
            l.frame = state.as_ref().and_then(|s| s.get("place").or(s.get("ratio"))).and_then(Value::as_f64);
            l.frame_until = f64::INFINITY; // starts with the frame's first message
        }
    });
    state
}

fn scrollers() -> Vec<Element> {
    let Some(viewer) = by_id("viewer") else { return Vec::new() };
    let mut out = vec![viewer.clone()];
    if let Ok(list) = viewer.query_selector_all("div, pre, section, article, main") {
        out.extend((0..list.length()).filter_map(|i| list.item(i)?.dyn_into::<Element>().ok()));
    }
    out
}

/// Tag and first class: enough to find the element again, together with its index.
fn selector(el: &Element) -> String {
    if el.id() == "viewer" {
        return "#viewer".into();
    }
    let tag = el.tag_name().to_lowercase();
    match el.class_name().split_whitespace().next() {
        Some(c) if c.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => format!("#viewer {tag}.{c}"),
        _ => format!("#viewer {tag}"),
    }
}

fn nth(sel: &str, i: u64) -> Option<Element> {
    document().query_selector_all(sel).ok()?.item(i as u32)?.dyn_into().ok()
}

fn ratio(el: &Element) -> f64 {
    let max = el.scroll_height() - el.client_height();
    if max > 0 { el.scroll_top() as f64 / max as f64 } else { 0.0 }
}

/// Scroll positions read from the page.
fn capture_dom() -> Value {
    let mut list = Vec::new();
    let mut biggest = (0, 0.0);
    for el in scrollers() {
        let (top, left) = (el.scroll_top(), el.scroll_left());
        // PDF panes remember their page themselves (`PdfHandle::remember_place`).
        if (top == 0 && left == 0) || el.class_list().contains("pdf-container") {
            continue;
        }
        let area = el.client_width() * el.client_height();
        if area > biggest.0 {
            biggest = (area, ratio(&el));
        }
        let sel = selector(&el);
        let idx = document()
            .query_selector_all(&sel)
            .ok()
            .and_then(|l| (0..l.length()).find(|i| l.item(*i).is_some_and(|n| n.is_same_node(Some(&el)))))
            .unwrap_or(0);
        list.push(json!({"sel": sel, "i": idx, "top": top, "left": left}));
    }
    json!({ "scroll": list, "ratio": biggest.1 })
}

impl Store {
    /// Note where the user is, before the current viewer goes away.
    pub fn remember_view(self) {
        let Some(Current::Entry { root, path, is_dir, .. }) = self.current.get_untracked() else { return };
        let main = self.main.get_untracked();
        if !matches!(main, MainView::File(_) | MainView::Folder) {
            return;
        }
        let (edit, getter, frame) = LIVE.with_borrow_mut(|l| {
            // Once only: the viewer may be asked to go away twice.
            (l.edit && !is_dir, l.getter.take(), l.frame.filter(|_| !l.edit && !is_dir))
        });
        // A viewer that never finished loading has nothing to say; keep what was known.
        if !is_dir && self.viewer.with_value(|v| v.is_none()) {
            return;
        }
        let state = match (getter, frame) {
            (Some(g), _) => g(),
            (None, Some(r)) => Some(json!({ "ratio": r })),
            (None, None) => Some(capture_dom()),
        };
        FILES.with_borrow_mut(|f| {
            let s = f.entry(key(root, &path)).or_default();
            s.edit = edit;
            if state.is_some() {
                s.state[edit as usize] = state;
            }
        });
    }

    /// Put the page back where it was, once enough of it has loaded. `epoch` is the viewer's
    /// mount, None for a folder.
    pub fn restore_view(self, epoch: Option<u64>) {
        if let Some(v) = by_id("viewer") {
            v.set_scroll_top(0); // the element is shared by all views
        }
        let state = match (epoch, self.current.get_untracked()) {
            (None, Some(Current::Entry { root, path, .. })) => begin(root, &path, false),
            _ => return,
        };
        self.restore_dom(None, state);
    }

    /// Restore a viewer that has no state function of its own.
    pub fn restore_dom(self, epoch: Option<u64>, state: Option<Value>) {
        let Some(state) = state else { return };
        let touched = LIVE.with_borrow(|l| l.touched);
        let live = move || {
            LIVE.with_borrow(|l| l.touched == touched && l.getter.is_none())
                && match epoch {
                    Some(e) => self.epoch_live(e),
                    None => self.main.get_untracked() == MainView::Folder,
                }
        };
        spawn(async move {
            let until = js_sys::Date::now() + RESTORE_MS;
            let mut left: Vec<Value> = state.get("scroll").and_then(Value::as_array).cloned().unwrap_or_default();
            loop {
                sleep(if epoch.is_some() { 40 } else { 0 }).await;
                if !live() {
                    return;
                }
                let last = js_sys::Date::now() > until;
                left.retain(|e| !scroll_back(e, last));
                if last || left.is_empty() {
                    return;
                }
            }
        });
    }
}

/// Scroll one element back; false while it is missing or still too short.
fn scroll_back(e: &Value, last: bool) -> bool {
    let num = |k: &str| e.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let left = num("left") as i32;
    let Some(el) = e.get("sel").and_then(Value::as_str).and_then(|s| nth(s, num("i") as u64)) else { return false };
    let top = num("top");
    if !last && ((el.scroll_height() - el.client_height()) as f64) < top - 1.0 {
        return false;
    }
    el.set_scroll_top(top.round() as i32);
    el.set_scroll_left(left);
    true
}

/// The preview frame of `#viewer` that sent a message.
fn sender(e: &web_sys::MessageEvent) -> Option<HtmlIFrameElement> {
    let f: HtmlIFrameElement = query("#viewer iframe.note-frame")?.dyn_into().ok()?;
    let src: JsValue = e.source()?.into();
    (JsValue::from(f.content_window()?) == src).then_some(f)
}

/// Listeners for the whole session: the user moving in the document, and preview frames (which
/// report their scroll position, and key presses the page inside does not use).
pub fn install(store: Store) {
    let Some(win) = web_sys::window() else { return };
    let user = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
        let key = e.dyn_ref::<web_sys::KeyboardEvent>();
        if key.is_some_and(|k| k.ctrl_key() || k.alt_key() || k.meta_key()) || crate::util::closest(&e, "#viewer").is_none() {
            return;
        }
        cancel_restore();
    });
    for name in ["wheel", "pointerdown", "keydown"] {
        let _ = win.add_event_listener_with_callback_and_bool(name, user.as_ref().unchecked_ref(), true);
    }
    user.forget();

    let msg = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |e: web_sys::MessageEvent| {
        let d = e.data();
        let get = |k: &str| js_sys::Reflect::get(&d, &JsValue::from_str(k)).unwrap_or(JsValue::NULL);
        if !d.is_object() || get("nd").as_bool() != Some(true) {
            return;
        }
        let kind = get("type").as_string().unwrap_or_default();
        if kind != "key" && kind != "scroll" && kind != "size" {
            return;
        }
        let Some(frame) = sender(&e) else { return };
        if kind == "key" {
            // Scripts of the note can send messages too; only real key presses carry the secret.
            if get("secret").as_string().is_none_or(|s| s != crate::viewers::text_util::key_secret()) {
                return;
            }
            crate::keys::from_frame(store, |k| get(k));
            return;
        }
        let now = js_sys::Date::now();
        let again = LIVE.with_borrow_mut(|l| {
            if l.edit {
                return None;
            }
            if kind == "scroll" {
                l.frame = get("ratio").as_f64().map(|r| r.clamp(0.0, 1.0));
                l.frame_until = 0.0; // the user scrolled (our own scrolling is not reported)
                return None;
            }
            // The page got its size, or grew as images and formulas loaded.
            if l.frame_until == f64::INFINITY {
                l.frame_until = now + 2_500.0;
            }
            l.frame.filter(|r| *r > 0.0 && now < l.frame_until)
        });
        if let Some(r) = again {
            let m = js_sys::Object::new();
            for (k, v) in [
                ("nd", JsValue::TRUE),
                ("token", get("token")),
                ("type", JsValue::from_str("scroll-ratio")),
                ("ratio", JsValue::from_f64(r)),
            ] {
                let _ = js_sys::Reflect::set(&m, &JsValue::from_str(k), &v);
            }
            if let Some(w) = frame.content_window() {
                let _ = w.post_message(&m, "*");
            }
        }
    });
    let _ = win.add_event_listener_with_callback("message", msg.as_ref().unchecked_ref());
    msg.forget();
}
