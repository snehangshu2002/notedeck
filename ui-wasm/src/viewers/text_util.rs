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
use web_sys::{HtmlIFrameElement, MessageEvent};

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

/// How long to wait after a key press before work that reads the whole text: longer the larger
/// the text is, so that such work does not get between key presses.
pub fn typing_delay(len: usize, base: i32) -> i32 {
    match len {
        0..=100_000 => base,
        100_001..=500_000 => base * 3,
        _ => base * 8,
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
    /// Source line of a Markdown note (fractional in `scroll` messages).
    pub line: f64,
    pub checked: bool,
    pub target: String,
    pub list: Vec<String>,
    /// `diagram` messages: the drawing, and where in the frame its button is.
    pub svg: String,
    pub x: f64,
    pub y: f64,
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
        line: num("line"),
        checked: get("checked").and_then(|v| v.as_bool()).unwrap_or(false),
        target: get("target").and_then(|v| v.as_string()).unwrap_or_default(),
        svg: get("svg").and_then(|v| v.as_string()).unwrap_or_default(),
        x: num("x"),
        y: num("y"),
        list: get("list")
            .and_then(|v| v.dyn_into::<js_sys::Array>().ok())
            .map(|a| a.iter().take(400).filter_map(|v| v.as_string()).collect())
            .unwrap_or_default(),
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

pub fn app_url(rel: &str) -> String {
    let href = web_sys::window().and_then(|w| w.location().href().ok()).unwrap_or_default();
    web_sys::Url::new_with_base(rel, &href).map(|u| u.href()).unwrap_or_else(|_| rel.to_string())
}

/// Absolute app URL of `frame-bridge.js` (for srcdoc frames, which inherit the app CSP).
pub fn app_bridge_url() -> String {
    app_url("frame-bridge.js")
}

thread_local! {
    static KEY_SECRET: String = {
        #[wasm_bindgen::prelude::wasm_bindgen]
        extern "C" {
            #[wasm_bindgen(js_namespace = crypto, js_name = getRandomValues)]
            fn random_values(a: &js_sys::Uint8Array);
        }
        let a = js_sys::Uint8Array::new_with_length(24);
        random_values(&a);
        a.to_vec().iter().map(|b| format!("{b:02x}")).collect()
    };
}

/// What `frame-keys.js` puts in its messages to show that they are real key presses.
pub fn key_secret() -> String {
    KEY_SECRET.with(String::clone)
}

/// Tag of `frame-keys.js`. It has to come before anything of the note (see that file).
fn keys_script_tag(bridge_url: &str, secret: &str) -> String {
    let src = bridge_url.replace("frame-bridge.js", "frame-keys.js");
    format!(r#"<script src="{}" data-nd-key="{}"></script>"#, esc(&src), esc(secret))
}

/// Where the first script of `html` can go without changing how the page is laid out: right
/// after the doctype. Whatever is not surely white space, a comment or the doctype ends the
/// search, and then the script goes to the very start.
fn script_start(html: &str) -> usize {
    let mut at = 0;
    loop {
        let rest = &html[at..];
        let skip = rest.len() - rest.trim_start_matches(['\u{feff}', ' ', '\t', '\n', '\r', '\u{c}']).len();
        at += skip;
        let rest = &html[at..];
        if rest.get(..9).is_some_and(|d| d.eq_ignore_ascii_case("<!doctype")) {
            return rest.find('>').map_or(0, |e| at + e + 1);
        }
        let Some(body) = rest.strip_prefix("<!--") else { return 0 };
        // `<!-->`, `<!--->` and `--!>` end a comment as well.
        if body.starts_with('>') || body.starts_with("->") {
            return 0;
        }
        let end = [body.find("-->").map(|p| p + 3), body.find("--!>").map(|p| p + 4)].into_iter().flatten().min();
        match end {
            Some(e) => at += 4 + e,
            None => return 0,
        }
    }
}

fn bridge_script_tag(src: &str, token: &str) -> String {
    format!(r#"<script src="{}" data-nd-token="{}"></script>"#, esc(src), esc(token))
}

/// viewers.js `buildMdDoc`. `tasks`: task checkboxes can be ticked.
pub fn build_md_doc(body: &str, css: &str, theme: &str, base: &str, token: &str, tasks: bool) -> String {
    let wide = if md_wide() { " data-nd-wide" } else { "" };
    let tasks = if tasks { " data-nd-tasks" } else { "" };
    format!(
        r#"<!DOCTYPE html><html data-nd-md{wide}{tasks} data-theme="{}"><head><meta charset="utf-8">{}<base href="{}"><style id="nd-md-css">{}</style><style>{}</style></head><body>{}</body>{}</html>"#,
        esc(theme),
        keys_script_tag(&app_bridge_url(), &key_secret()),
        esc(base),
        css,
        IFRAME_BRIDGE_STYLE,
        body,
        bridge_script_tag(&app_bridge_url(), token)
    )
}

/// Markdown notes use the whole width instead of a comfortable line length.
pub fn md_wide() -> bool {
    crate::util::storage_get("ndMdWide").as_deref() == Some("1")
}

pub fn set_md_wide(on: bool) {
    crate::util::storage_set("ndMdWide", if on { "1" } else { "0" });
}

thread_local! {
    static LINES: RefCell<std::collections::HashMap<(u32, String), f64>> = RefCell::default();
}

/// Source line at the top of a note, kept for this session so that View and Edit (and coming
/// back to the file) show the same place.
pub fn remember_line(root: u32, path: &str, line: f64) {
    if line >= 1.0 {
        LINES.with(|l| l.borrow_mut().insert((root, path.to_string()), line));
    }
}

pub fn recall_line(root: u32, path: &str) -> Option<f64> {
    LINES.with(|l| l.borrow().get(&(root, path.to_string())).copied())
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
    inject(html, base, token, bridge_url, &key_secret())
}

fn inject(html: &str, base: &str, token: &str, bridge_url: &str, secret: &str) -> String {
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
    // Last, so that nothing above ends up before it.
    let at = script_start(&out);
    out.insert_str(at, &keys_script_tag(bridge_url, secret));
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

/// A button of the Markdown toolbar; `cmd` is a command of `editor/src/format.js`.
pub struct Tool {
    pub icon: &'static str,
    pub title: &'static str,
    pub cmd: &'static str,
    /// Starts a new group.
    pub sep: bool,
}

const fn tool(icon: &'static str, title: &'static str, cmd: &'static str, sep: bool) -> Tool {
    Tool { icon, title, cmd, sep }
}

pub const MD_TOOLS: &[Tool] = &[
    tool("bold", "Bold (Ctrl+B)", "bold", true),
    tool("italic", "Italic (Ctrl+I)", "italic", false),
    tool("code", "Code (Ctrl+`)", "code", false),
    tool("link", "Link (Ctrl+K)", "link", false),
    tool("heading", "Heading: press again for the next level", "heading", true),
    tool("list", "Bullet list", "bullet", false),
    tool("check", "Task list", "task", false),
    tool("quote", "Quote", "quote", false),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_script_comes_before_everything_in_the_note() {
        let tag = r#"<script src="x/frame-keys.js" data-nd-key="S"></script>"#;
        let go = |html: &str| inject(html, "b/", "t", "x/frame-bridge.js", "S");
        for start in ["<!DOCTYPE html>", " \n<!-- a > b -->\n<!doctype html>", "\u{feff}<!DOCTYPE html PUBLIC \"x\">"] {
            let out = go(&format!("{start}<html><head></head><body><script>1</script></body></html>"));
            assert!(out.starts_with(&format!("{start}{tag}")), "{out}");
            assert_eq!(out.matches("data-nd-key").count(), 1);
        }
        // Tricks to get a script in front of it.
        for html in [
            "<script>1</script><!doctype html><head></head>",
            "<!--><script>1</script>--><!doctype html>",
            "<!---><script>1</script>--><!doctype html>",
            "<!--x--!><script>1</script>--><!doctype html>",
            "<?x><script>1</script><!doctype html>",
            "<!-- never closed <!doctype html><script>1</script>",
            "<!doctype html",
            "",
        ] {
            let out = go(html);
            assert!(out.starts_with(tag) || !out[..out.find(tag).unwrap()].contains("<script"), "{html}: {out}");
        }
    }
}
