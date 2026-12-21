//! Helpers shared by the text-family viewers (markdown, html, split, text, basic).
//! OWNER: text-viewers agent. Frame postMessage plumbing, timers, document builders.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

use notedeck_types::{Rendered, WordStats};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{HtmlIFrameElement, HtmlTextAreaElement, MessageEvent};

use crate::viewers::common::IFRAME_BRIDGE_STYLE;
use crate::viewers::FindCount;
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::util::esc;

// ------------------------------------------------------------------ Send/Sync escape hatch

/// WASM is single-threaded, but `on_cleanup` demands `Send + Sync`. Wraps non-Send values.
/// Always unwrap with `take(self)` inside the closure so the whole wrapper is captured.
pub struct Local<T>(T);
unsafe impl<T> Send for Local<T> {}
unsafe impl<T> Sync for Local<T> {}
impl<T> Local<T> {
    pub fn new(t: T) -> Self {
        Local(t)
    }
    pub fn take(self) -> T {
        self.0
    }
}

// ------------------------------------------------------------------ timers

pub fn set_timeout(ms: i32, f: impl FnOnce() + 'static) -> i32 {
    let cb = Closure::once_into_js(f);
    web_sys::window()
        .and_then(|w| w.set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), ms).ok())
        .unwrap_or(0)
}

pub fn clear_timeout(h: i32) {
    if let Some(w) = web_sys::window() {
        w.clear_timeout_with_handle(h);
    }
}

/// Restartable single timer (util.js `debounce`).
#[derive(Default)]
pub struct Debounce {
    handle: Cell<Option<i32>>,
}

impl Debounce {
    pub fn call(&self, ms: i32, f: impl FnOnce() + 'static) {
        self.cancel();
        self.handle.set(Some(set_timeout(ms, f)));
    }
    pub fn cancel(&self) {
        if let Some(h) = self.handle.take() {
            clear_timeout(h);
        }
    }
}

// ------------------------------------------------------------------ frames and messages

/// Post `{nd: true, token, ...msg}` to the frame's window (viewers.js `post`).
pub fn post(frame: &HtmlIFrameElement, token: &str, msg: serde_json::Value) {
    let mut m = match msg {
        serde_json::Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    m.insert("nd".into(), serde_json::Value::Bool(true));
    m.insert("token".into(), serde_json::Value::String(token.to_string()));
    let Ok(v) = serde_json::Value::Object(m).serialize(&serde_wasm_bindgen::Serializer::json_compatible()) else {
        return;
    };
    if let Some(w) = frame.content_window() {
        let _ = w.post_message(&v, "*");
    }
}

/// One message from a preview frame's bridge.
#[derive(Default, Debug)]
pub struct FrameMsg {
    pub kind: String,
    pub current: usize,
    pub total: usize,
    pub ratio: f64,
}

fn parse_msg(data: &JsValue, token: &str) -> Option<FrameMsg> {
    if !data.is_object() {
        return None;
    }
    let get = |k: &str| js_sys::Reflect::get(data, &JsValue::from_str(k)).ok();
    if get("nd")?.as_bool() != Some(true) {
        return None;
    }
    if get("token")?.as_string().as_deref() != Some(token) {
        return None;
    }
    let num = |k: &str| get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
    Some(FrameMsg {
        kind: get("type").and_then(|v| v.as_string()).unwrap_or_default(),
        current: num("current") as usize,
        total: num("total") as usize,
        ratio: num("ratio"),
    })
}

/// Window `message` listener that only passes messages from `get_frame()`'s window carrying
/// `{nd: true, token}` (the two checks viewers.js makes).
pub struct MsgGuard {
    closure: Closure<dyn FnMut(MessageEvent)>,
}

impl MsgGuard {
    pub fn remove(&self) {
        if let Some(w) = web_sys::window() {
            let _ = w.remove_event_listener_with_callback("message", self.closure.as_ref().unchecked_ref());
        }
    }
}

pub fn listen_frame(
    get_frame: impl Fn() -> Option<HtmlIFrameElement> + 'static,
    token: String,
    mut handler: impl FnMut(FrameMsg) + 'static,
) -> MsgGuard {
    let closure = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
        let Some(f) = get_frame() else { return };
        let (Some(src), Some(win)) = (e.source(), f.content_window()) else { return };
        if JsValue::from(src) != JsValue::from(win) {
            return;
        }
        if let Some(m) = parse_msg(&e.data(), &token) {
            handler(m);
        }
    });
    if let Some(w) = web_sys::window() {
        let _ = w.add_event_listener_with_callback("message", closure.as_ref().unchecked_ref());
    }
    MsgGuard { closure }
}

/// Run `f` once when the frame (or any element with a `load` event) has loaded.
pub fn on_load_once(frame: &HtmlIFrameElement, f: impl FnOnce() + 'static) {
    let cb = Closure::once_into_js(f);
    let _ = frame.add_event_listener_with_callback("load", cb.unchecked_ref());
}

// ------------------------------------------------------------------ find through a frame

/// Lets `ViewerApi::find` resolve with the count the frame's bridge reports back
/// (`find-count` message). The JS UI returns nothing; the count reaches the shell through
/// `on_find_count` either way.
#[derive(Default)]
pub struct FindWaiter {
    resolve: RefCell<Option<js_sys::Function>>,
    gen: Cell<u64>,
}

impl FindWaiter {
    pub fn deliver(&self, c: FindCount) {
        if let Some(f) = self.resolve.borrow_mut().take() {
            let arr = js_sys::Array::of2(&JsValue::from_f64(c.current as f64), &JsValue::from_f64(c.total as f64));
            let _ = f.call1(&JsValue::NULL, &arr);
        }
    }

    /// Arm a waiter; post the find message afterwards, then await the returned future.
    pub fn arm(self: &Rc<Self>) -> impl Future<Output = FindCount> {
        self.deliver(FindCount::default());
        let me = self.clone();
        let gen = self.gen.get() + 1;
        self.gen.set(gen);
        let promise = js_sys::Promise::new(&mut |res, _rej| {
            *me.resolve.borrow_mut() = Some(res);
        });
        let me2 = self.clone();
        set_timeout(700, move || {
            if me2.gen.get() == gen {
                me2.deliver(FindCount::default());
            }
        });
        async move {
            match JsFuture::from(promise).await {
                Ok(v) => {
                    let a: js_sys::Array = v.unchecked_into();
                    FindCount {
                        current: a.get(0).as_f64().unwrap_or(0.0) as usize,
                        total: a.get(1).as_f64().unwrap_or(0.0) as usize,
                    }
                }
                Err(_) => FindCount::default(),
            }
        }
    }
}

// ------------------------------------------------------------------ preview documents

fn app_url(rel: &str) -> String {
    let href = web_sys::window().and_then(|w| w.location().href().ok()).unwrap_or_default();
    web_sys::Url::new_with_base(rel, &href).map(|u| u.href()).unwrap_or_else(|_| rel.to_string())
}

/// Absolute app URL of `frame-bridge.js` (for srcdoc frames, which inherit the app CSP).
pub fn app_bridge_url() -> String {
    app_url("frame-bridge.js")
}

fn bridge_script_tag(src: &str, token: &str) -> String {
    format!(r#"<script src="{}" data-nd-token="{}"></script>"#, esc(src), esc(token))
}

/// viewers.js `buildMdDoc`.
pub fn build_md_doc(body: &str, css: &str, theme: &str, base: &str, token: &str) -> String {
    format!(
        r#"<!DOCTYPE html><html data-theme="{}"><head><meta charset="utf-8"><base href="{}"><style id="nd-md-css">{}</style><style>{}</style></head><body>{}</body>{}</html>"#,
        esc(theme),
        esc(base),
        css,
        IFRAME_BRIDGE_STYLE,
        body,
        bridge_script_tag(&app_bridge_url(), token)
    )
}

/// First `<head ...>` tag end (byte index after `>`), ASCII case-insensitive.
fn head_open_end(lower: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(p) = lower[from..].find("<head").map(|p| p + from) {
        let after = lower.as_bytes().get(p + 5).copied();
        if matches!(after, Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') | Some(b'/')) {
            return lower[p..].find('>').map(|e| p + e + 1);
        }
        from = p + 5;
    }
    None
}

/// viewers.js `injectIntoHtml`: `<base>` + bridge style in the head, bridge script before `</body>`.
pub fn inject_into_html(html: &str, base: &str, token: &str, bridge_url: &str) -> String {
    let head_inject = format!(r#"<base href="{}"><style>{}</style>"#, esc(base), IFRAME_BRIDGE_STYLE);
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() + 512);
    match head_open_end(&lower) {
        Some(end) => {
            out.push_str(&html[..end]);
            out.push_str(&head_inject);
            out.push_str(&html[end..]);
        }
        None => {
            out.push_str(&head_inject);
            out.push_str(html);
        }
    }
    let bridge = bridge_script_tag(bridge_url, token);
    let lower2 = out.to_ascii_lowercase();
    match lower2.find("</body>") {
        Some(p) => out.insert_str(p, &bridge),
        None => out.push_str(&bridge),
    }
    out
}

// ------------------------------------------------------------------ backend calls

#[derive(Serialize)]
struct TextArg<'a> {
    text: &'a str,
}

pub async fn render_md(text: &str) -> Result<Rendered, String> {
    invoke("render_markdown_full", &TextArg { text }).await
}

thread_local! {
    static MD_CSS: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// `markdown_css`, fetched once per page (viewers.js `mdCss`).
pub async fn markdown_css() -> Result<String, String> {
    if let Some(c) = MD_CSS.with(|c| c.borrow().clone()) {
        return Ok(c);
    }
    let css: String = invoke("markdown_css", &NoArgs {}).await?;
    MD_CSS.with(|c| *c.borrow_mut() = Some(css.clone()));
    Ok(css)
}

#[derive(Serialize)]
struct PathArg<'a> {
    root: u32,
    path: &'a str,
}

pub async fn read_text(root: u32, path: &str) -> Result<String, String> {
    invoke::<_, notedeck_types::TextFile>("read_text", &PathArg { root, path }).await.map(|f| f.text)
}

pub const NOT_UTF8: &str = "This file isn't UTF-8 text: it is read-only here, because saving would damage it";

#[derive(Serialize)]
struct PreviewArg<'a> {
    token: &'a str,
    html: &'a str,
}

pub async fn set_preview(token: &str, html: &str) -> Result<(), String> {
    invoke_unit("set_preview", &PreviewArg { token, html }).await
}

#[derive(Serialize)]
struct TokenArg<'a> {
    token: &'a str,
}

/// Fire-and-forget `drop_preview` (called from cleanup).
pub fn drop_preview(token: &str) {
    let t = token.to_string();
    wasm_bindgen_futures::spawn_local(async move {
        let _ = invoke_unit("drop_preview", &TokenArg { token: &t }).await;
    });
}

#[derive(Serialize)]
struct StatsArg<'a> {
    text: &'a str,
    markdown: bool,
}

pub async fn word_stats(text: &str, markdown: bool) -> Result<WordStats, String> {
    invoke("word_stats", &StatsArg { text, markdown }).await
}

// ------------------------------------------------------------------ textarea helpers

/// UTF-16 code-unit slice of a string (textarea offsets are UTF-16).
pub fn slice16(units: &[u16], a: usize, b: usize) -> String {
    let a = a.min(units.len());
    let b = b.min(units.len()).max(a);
    String::from_utf16_lossy(&units[a..b])
}

pub fn len16(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

/// Fire an `input` event so the viewer's own handler runs (the JS UI does the same).
pub fn fire_input(ta: &HtmlTextAreaElement) {
    if let Ok(ev) = web_sys::Event::new("input") {
        let _ = ta.dispatch_event(&ev);
    }
}

/// Tab key: two spaces at the caret / over the selection.
pub fn insert_tab(ta: &HtmlTextAreaElement) {
    let s = ta.selection_start().ok().flatten().unwrap_or(0);
    let e = ta.selection_end().ok().flatten().unwrap_or(s);
    let _ = ta.set_range_text_with_start_and_end("  ", s, e);
    let _ = ta.set_selection_range(s + 2, s + 2);
    fire_input(ta);
}

/// A markdown toolbar button (viewers.js `MD_TOOLS`).
pub struct Tool {
    pub icon: &'static str,
    pub title: &'static str,
    pub key: Option<&'static str>,
    pub wrap: Option<(&'static str, &'static str, &'static str)>,
    pub line: Option<&'static str>,
}

pub const MD_TOOLS: &[Tool] = &[
    Tool { icon: "bold", title: "Bold (Ctrl+B)", key: Some("b"), wrap: Some(("**", "**", "bold text")), line: None },
    Tool { icon: "italic", title: "Italic (Ctrl+I)", key: Some("i"), wrap: Some(("*", "*", "italic text")), line: None },
    Tool { icon: "heading", title: "Heading", key: None, wrap: None, line: Some("## ") },
    Tool { icon: "list", title: "Bullet list", key: None, wrap: None, line: Some("- ") },
    Tool { icon: "check", title: "Task", key: None, wrap: None, line: Some("- [ ] ") },
    Tool { icon: "quote", title: "Quote", key: None, wrap: None, line: Some("> ") },
    Tool { icon: "code", title: "Code", key: None, wrap: Some(("`", "`", "code")), line: None },
    Tool { icon: "link", title: "Link (Ctrl+K)", key: Some("k"), wrap: Some(("[", "](https://)", "link text")), line: None },
];

/// viewers.js `applyTool`.
pub fn apply_tool(ta: &HtmlTextAreaElement, t: &Tool) {
    let s = ta.selection_start().ok().flatten().unwrap_or(0);
    let e = ta.selection_end().ok().flatten().unwrap_or(s);
    let value = ta.value();
    let units: Vec<u16> = value.encode_utf16().collect();
    if let Some((a, b, ph)) = t.wrap {
        let sel_text = slice16(&units, s as usize, e as usize);
        let sel = if sel_text.is_empty() { ph.to_string() } else { sel_text };
        let _ = ta.set_range_text_with_start_and_end(&format!("{a}{sel}{b}"), s, e);
        let a_len = len16(a);
        let _ = ta.set_selection_range(s + a_len, s + a_len + len16(&sel));
    } else if let Some(line) = t.line {
        let before = &units[..(s as usize).min(units.len())];
        let ls = before.iter().rposition(|&c| c == b'\n' as u16).map_or(0, |p| p + 1) as u32;
        let _ = ta.set_range_text_with_start_and_end(line, ls, ls);
        let end = ls + len16(line);
        let _ = ta.set_selection_range(end, end);
    }
    let _ = ta.focus();
    fire_input(ta);
}

/// Computed `line-height` in px, or a fallback.
pub fn line_height(ta: &HtmlTextAreaElement, fallback: f64) -> f64 {
    web_sys::window()
        .and_then(|w| w.get_computed_style(ta).ok().flatten())
        .and_then(|cs| cs.get_property_value("line-height").ok())
        .and_then(|v| v.trim_end_matches("px").parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(fallback)
}
