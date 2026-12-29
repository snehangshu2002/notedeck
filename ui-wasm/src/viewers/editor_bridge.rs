//! CodeMirror 6 editor bridge (`window.NoteDeckEditor` via `editor_glue.js`).
//!
//! Mirrors the `pdf_glue.js` / `pdf.rs` pattern so closures passed to JS stay owned by
//! `EditorHandle` and are dropped cleanly when `destroy()` runs in `on_cleanup`.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use notedeck_types::LinkTarget;
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::future_to_promise;

use super::LocalFuture;

#[wasm_bindgen(module = "/src/viewers/editor_glue.js")]
extern "C" {
    #[wasm_bindgen(js_name = ensureEditorLoaded, catch)]
    async fn ensure_editor_loaded_js(math: bool) -> Result<(), JsValue>;

    type EditorCore;

    #[wasm_bindgen(constructor, catch)]
    fn new(container: &web_sys::Element, opts: &JsValue) -> Result<EditorCore, JsValue>;
    #[wasm_bindgen(method, js_name = getValue)]
    fn get_value(this: &EditorCore) -> String;
    #[wasm_bindgen(method, js_name = setValue)]
    fn set_value(this: &EditorCore, v: &str, preserve_cursor: bool);
    #[wasm_bindgen(method, js_name = setMode)]
    fn set_mode(this: &EditorCore, mode: &str);
    #[wasm_bindgen(method, js_name = setPage)]
    fn set_page(this: &EditorCore, page: bool);
    #[wasm_bindgen(method, js_name = setWrap)]
    fn set_wrap(this: &EditorCore, wrap: bool);
    #[wasm_bindgen(method, js_name = setTheme)]
    fn set_theme(this: &EditorCore, theme: &str);
    #[wasm_bindgen(method)]
    fn focus(this: &EditorCore);
    #[wasm_bindgen(method)]
    fn comments(this: &EditorCore, what: &str, arg: &JsValue) -> JsValue;
    #[wasm_bindgen(method, js_name = replayKeys)]
    fn replay_keys(this: &EditorCore, keys: &js_sys::Array);

    #[wasm_bindgen(method, js_name = revealLine)]
    fn reveal_line(this: &EditorCore, line: u32);
    #[wasm_bindgen(method, js_name = revealPlace)]
    fn reveal_place(this: &EditorCore, line: u32, col: u32, len: u32);
    #[wasm_bindgen(method, js_name = getCursorLine)]
    fn get_cursor_line(this: &EditorCore) -> u32;
    #[wasm_bindgen(method, js_name = getSelectionText)]
    fn get_selection_text(this: &EditorCore) -> String;
    #[wasm_bindgen(method, js_name = replaceSelection)]
    fn replace_selection(this: &EditorCore, text: &str);
    #[wasm_bindgen(method, js_name = getTopLine)]
    fn get_top_line(this: &EditorCore) -> f64;
    #[wasm_bindgen(method, js_name = scrollToLine)]
    fn scroll_to_line(this: &EditorCore, line: f64);
    #[wasm_bindgen(method, js_name = setCursorLine)]
    fn set_cursor_line(this: &EditorCore, line: f64);
    #[wasm_bindgen(method)]
    fn format(this: &EditorCore, name: &str);
    #[wasm_bindgen(method, js_name = beginInsert)]
    fn begin_insert(this: &EditorCore, x: f64, y: f64) -> u32;
    #[wasm_bindgen(method, js_name = finishInsert)]
    fn finish_insert(this: &EditorCore, id: u32, links: js_sys::Array) -> bool;
    #[wasm_bindgen(method, js_name = setCrumbs)]
    fn set_crumbs(this: &EditorCore, names: js_sys::Array);
    #[wasm_bindgen(method, js_name = setNote)]
    fn set_note(this: &EditorCore, path: &str);
    #[wasm_bindgen(method, js_name = refreshSynced)]
    fn refresh_synced(this: &EditorCore);
    #[wasm_bindgen(method, js_name = setBaseUrl)]
    fn set_base_url(this: &EditorCore, url: &str);
    #[wasm_bindgen(method, js_name = openSearch)]
    fn open_search(this: &EditorCore);
    #[wasm_bindgen(method, js_name = setDiagnostics)]
    fn set_diagnostics(this: &EditorCore, items: &JsValue);
    #[wasm_bindgen(method, js_name = viewState)]
    fn view_state(this: &EditorCore) -> JsValue;
    #[wasm_bindgen(method, js_name = restoreView)]
    fn restore_view(this: &EditorCore, state: &JsValue);
    #[wasm_bindgen(method)]
    fn destroy(this: &EditorCore);
}

#[derive(Serialize, Clone, Debug)]
pub struct EditorDiag {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub severity: String,
    pub message: String,
}

#[derive(Default)]
pub struct EditorCallbacks {
    pub on_change: Option<Rc<dyn Fn(String)>>,
    pub on_save: Option<Rc<dyn Fn()>>,
    pub on_find: Option<Rc<dyn Fn()>>,
    pub on_toggle_mode: Option<Rc<dyn Fn()>>,
    pub on_open_link: Option<Rc<dyn Fn(String)>>,
    pub on_query_links: Option<Rc<dyn Fn(String) -> LocalFuture<Vec<LinkTarget>>>>,
    pub on_line_click: Option<Rc<dyn Fn(u32)>>,
    pub on_stage_html: Option<Rc<dyn Fn(String) -> LocalFuture<String>>>,
    pub on_release_html: Option<Rc<dyn Fn(String)>>,
    /// Stage the page of a Mermaid diagram (source, theme); resolves to its URL.
    pub on_stage_diagram: Option<Rc<dyn Fn(String, String) -> LocalFuture<String>>>,
    /// The menu of a drawn diagram was asked for: its SVG and where in the window.
    pub on_diagram: Option<Rc<dyn Fn(String, f64, f64)>>,
    /// URL of the note's folder, for the pictures in it (Markdown live preview).
    pub base_url: Option<String>,
    /// The user scrolled: source line at the top (fractional).
    pub on_scroll: Option<Rc<dyn Fn(f64)>>,
    /// Markup that shows an `![[embed]]` in place.
    pub on_embed: Option<Rc<dyn Fn(String) -> LocalFuture<String>>>,
    /// Save a pasted picture (extension, bytes); resolves to its path relative to the note.
    pub on_paste_image: Option<Rc<dyn Fn(String, js_sys::Uint8Array) -> LocalFuture<String>>>,
    /// Page mode: the cursor or the focus left the title, which reads like this.
    pub on_title_leave: Option<Rc<dyn Fn(String)>>,
    /// Markdown notes: a comment is being written for this anchor, a marked place was clicked,
    /// and where the comments are. With the first one set the editor shows comments.
    pub on_comment: Option<Rc<dyn Fn(serde_json::Value)>>,
    pub on_open_comment: Option<Rc<dyn Fn(String)>>,
    pub on_comment_places: Option<Rc<dyn Fn(serde_json::Value)>>,
    /// Page mode: the "/" menu asks for a sub-page or a file (name, place to put the link).
    pub on_command: Option<Rc<dyn Fn(String, u32)>>,
    /// Synced blocks and bookmarks ask the app: what, and its arguments as JSON.
    pub on_app: Option<Rc<dyn Fn(String, serde_json::Value) -> LocalFuture<Result<serde_json::Value, String>>>>,
}

pub struct EditorConfig {
    pub value: String,
    pub mode: String,
    pub lang: Option<String>,
    pub line_numbers: bool,
    pub wrap: bool,
    pub read_only: bool,
    pub theme: String,
    /// A page (`editor: page`): Live mode hides the Markdown marks.
    pub page: bool,
    /// (library, path): edit live together with others who have the file open.
    pub collab: Option<(u32, String)>,
    /// Sub-pages and files can be added from the "/" menu.
    pub files: bool,
    /// What a breadcrumb block shows.
    pub crumbs: Vec<String>,
    /// The note's path in its folder.
    pub note: String,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            value: String::new(),
            mode: "live".into(),
            lang: None,
            line_numbers: false,
            wrap: true,
            read_only: false,
            theme: "dark".into(),
            page: false,
            collab: None,
            files: false,
            crumbs: Vec::new(),
            note: String::new(),
        }
    }
}

fn names_array(names: &[String]) -> js_sys::Array {
    names.iter().map(|n| JsValue::from_str(n)).collect()
}

fn parse_root_from_base_url(url: &str) -> Option<u32> {
    let rest = url
        .strip_prefix("http://notefile.localhost/")
        .or_else(|| url.strip_prefix("notefile://localhost/"))?;
    rest.split('/').next()?.parse::<u32>().ok()
}

struct Inner {
    core: RefCell<Option<EditorCore>>,
    keep: RefCell<Vec<Box<dyn Any>>>,
    destroyed: Cell<bool>,
    root: Rc<Cell<Option<u32>>>,
    note: Rc<RefCell<String>>,
}

/// Load the CodeMirror bundle (first call only). Await this before `EditorHandle::mount`.
/// `math` also loads KaTeX, for the Markdown live preview.
pub async fn ensure_editor_loaded(math: bool) -> Result<(), String> {
    ensure_editor_loaded_js(math).await.map_err(|e| {
        e.dyn_ref::<js_sys::Error>().map(|e| String::from(e.message())).unwrap_or_else(|| format!("{e:?}"))
    })
}

/// Cheaply cloneable handle to one mounted `NoteDeckEditor` instance.
#[derive(Clone)]
pub struct EditorHandle(Rc<Inner>);

impl EditorHandle {
    pub fn mount(
        container: &web_sys::Element,
        cfg: EditorConfig,
        cbs: EditorCallbacks,
    ) -> Result<Self, String> {
        let opts = js_sys::Object::new();
        let set = |k: &str, v: JsValue| {
            let _ = js_sys::Reflect::set(&opts, &JsValue::from_str(k), &v);
        };
        set("value", JsValue::from_str(&cfg.value));
        set("mode", JsValue::from_str(&cfg.mode));
        if let Some(lang) = cfg.lang {
            set("lang", JsValue::from_str(&lang));
        }
        set("lineNumbers", JsValue::from_bool(cfg.line_numbers));
        set("wrap", JsValue::from_bool(cfg.wrap));
        set("readOnly", JsValue::from_bool(cfg.read_only));
        set("theme", JsValue::from_str(&cfg.theme));
        set("page", JsValue::from_bool(cfg.page));
        set("files", JsValue::from_bool(cfg.files));
        set("crumbs", names_array(&cfg.crumbs).into());
        set("note", JsValue::from_str(&cfg.note));
        if let Some((root, path)) = cfg.collab {
            let c = js_sys::Object::new();
            let _ = js_sys::Reflect::set(&c, &JsValue::from_str("root"), &JsValue::from_f64(root as f64));
            let _ = js_sys::Reflect::set(&c, &JsValue::from_str("path"), &JsValue::from_str(&path));
            set("collab", c.into());
        }

        let root_ref = Rc::new(Cell::new(cbs.base_url.as_deref().and_then(parse_root_from_base_url)));
        let note_ref = Rc::new(RefCell::new(cfg.note.clone()));

        if let Some(url) = cbs.base_url {
            set("baseUrl", JsValue::from_str(&url));
        }

        let mut keep: Vec<Box<dyn Any>> = Vec::new();

        // Offline local cover image picker reusing NoteDeck's existing image asset commands.
        if root_ref.get().is_some() {
            let root_pick = root_ref.clone();
            let note_pick = note_ref.clone();
            let cb = Closure::<dyn FnMut() -> js_sys::Promise>::new(move || {
                let (root_pick, note_pick) = (root_pick.clone(), note_pick.clone());
                future_to_promise(async move {
                    let Some(root) = root_pick.get() else {
                        return Ok(JsValue::from_str(""));
                    };
                    let note = note_pick.borrow().clone();
                    let paths: Vec<String> = match crate::tauri::invoke("pick_attachments", &serde_json::json!({ "kind": "image" })).await {
                        Ok(paths) => paths,
                        Err(e) => {
                            crate::util::toast_err(e);
                            return Ok(JsValue::from_str(""));
                        }
                    };
                    let Some(first) = paths.into_iter().next() else {
                        return Ok(JsValue::from_str(""));
                    };
                    let links = super::note_links::add_dropped_images(root, &note, vec![first]).await;
                    let rel = links.into_iter().next().unwrap_or_default();
                    Ok(JsValue::from_str(&rel))
                })
            });
            set("onPickCoverImage", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }

        if let Some(f) = cbs.on_change {
            let cb = Closure::<dyn FnMut(String)>::new(move |v: String| f(v));
            set("onChange", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_app {
            let cb = Closure::<dyn FnMut(String, JsValue) -> js_sys::Promise>::new(move |what: String, args: JsValue| {
                let fut = f(what, serde_wasm_bindgen::from_value(args).unwrap_or_default());
                future_to_promise(async move {
                    let done = fut.await.map_err(|e| JsValue::from_str(&e))?;
                    let ser = serde_wasm_bindgen::Serializer::json_compatible();
                    done.serialize(&ser).map_err(|e| JsValue::from_str(&e.to_string()))
                })
            });
            set("onApp", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_command {
            let cb = Closure::<dyn FnMut(String, u32)>::new(move |name: String, id: u32| f(name, id));
            set("onCommand", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_save {
            let cb = Closure::<dyn FnMut()>::new(move || f());
            set("onSave", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_find {
            let cb = Closure::<dyn FnMut()>::new(move || f());
            set("onFind", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_toggle_mode {
            let cb = Closure::<dyn FnMut()>::new(move || f());
            set("onToggleMode", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_open_link {
            let cb = Closure::<dyn FnMut(String)>::new(move |target: String| f(target));
            set("onOpenLink", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_query_links {
            let cb = Closure::<dyn FnMut(String) -> js_sys::Promise>::new(move |query: String| {
                let fut = f(query);
                future_to_promise(async move {
                    let items = fut.await;
                    let ser = serde_wasm_bindgen::Serializer::json_compatible();
                    items.serialize(&ser).map_err(|e| JsValue::from_str(&e.to_string()))
                })
            });
            set("onQueryLinks", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_line_click {
            let cb = Closure::<dyn FnMut(u32)>::new(move |line: u32| f(line));
            set("onLineClick", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_stage_html {
            let cb = Closure::<dyn FnMut(String) -> js_sys::Promise>::new(move |html: String| {
                let fut = f(html);
                future_to_promise(async move { Ok(JsValue::from_str(&fut.await)) })
            });
            set("onStageHtml", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_stage_diagram {
            let cb = Closure::<dyn FnMut(String, String) -> js_sys::Promise>::new(move |source: String, theme: String| {
                let fut = f(source, theme);
                future_to_promise(async move { Ok(JsValue::from_str(&fut.await)) })
            });
            set("onStageDiagram", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_diagram {
            let cb = Closure::<dyn FnMut(String, f64, f64)>::new(move |svg: String, x: f64, y: f64| f(svg, x, y));
            set("onDiagram", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_release_html {
            let cb = Closure::<dyn FnMut(String)>::new(move |url: String| f(url));
            set("onReleaseHtml", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }

        if let Some(f) = cbs.on_scroll {
            let cb = Closure::<dyn FnMut(f64)>::new(move |line: f64| f(line));
            set("onScroll", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_embed {
            let cb = Closure::<dyn FnMut(String) -> js_sys::Promise>::new(move |target: String| {
                let fut = f(target);
                future_to_promise(async move { Ok(JsValue::from_str(&fut.await)) })
            });
            set("onEmbed", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_paste_image {
            let cb = Closure::<dyn FnMut(String, js_sys::Uint8Array) -> js_sys::Promise>::new(
                move |ext: String, bytes: js_sys::Uint8Array| {
                    let fut = f(ext, bytes);
                    future_to_promise(async move { Ok(JsValue::from_str(&fut.await)) })
                },
            );
            set("onPasteImage", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }

        for (name, f) in [("onComment", cbs.on_comment), ("onCommentPlaces", cbs.on_comment_places)] {
            let Some(f) = f else { continue };
            let cb = Closure::<dyn FnMut(JsValue)>::new(move |v: JsValue| f(serde_wasm_bindgen::from_value(v).unwrap_or_default()));
            set(name, cb.as_ref().clone());
            keep.push(Box::new(cb));
        }
        if let Some(f) = cbs.on_open_comment {
            let cb = Closure::<dyn FnMut(String)>::new(move |id: String| f(id));
            set("onOpenComment", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }

        if let Some(f) = cbs.on_title_leave {
            let cb = Closure::<dyn FnMut(String)>::new(move |title: String| f(title));
            set("onTitleLeave", cb.as_ref().clone());
            keep.push(Box::new(cb));
        }

        let core = EditorCore::new(container, &opts.into())
            .map_err(|e| e.as_string().unwrap_or_else(|| format!("{e:?}")))?;

        Ok(Self(Rc::new(Inner {
            core: RefCell::new(Some(core)),
            keep: RefCell::new(keep),
            destroyed: Cell::new(false),
            root: root_ref,
            note: note_ref,
        })))
    }

    pub fn get_value(&self) -> String {
        self.0.core.borrow().as_ref().map(|c| c.get_value()).unwrap_or_default()
    }

    pub fn set_value(&self, v: &str, preserve_cursor: bool) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.set_value(v, preserve_cursor);
        }
    }

    pub fn set_mode(&self, mode: &str) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.set_mode(mode);
        }
    }

    /// Page mode on or off; the text is not touched.
    pub fn set_page(&self, page: bool) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.set_page(page);
        }
    }

    pub fn set_wrap(&self, wrap: bool) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.set_wrap(wrap);
        }
    }

    pub fn set_theme(&self, theme: &str) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.set_theme(theme);
        }
    }

    pub fn focus(&self) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.focus();
        }
    }

    /// One of the editor's comment functions (`editor/src/comments.js`).
    pub fn comments(&self, what: &str, arg: &serde_json::Value) -> serde_json::Value {
        let core = self.0.core.borrow();
        let Some(core) = core.as_ref() else { return serde_json::Value::Null };
        let arg = arg.serialize(&serde_wasm_bindgen::Serializer::json_compatible()).unwrap_or(JsValue::NULL);
        serde_wasm_bindgen::from_value(core.comments(what, &arg)).unwrap_or_default()
    }

    /// Keys typed before the editor was there (see `typeahead`).
    pub fn replay_keys(&self, keys: &[String]) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.replay_keys(&names_array(keys));
        }
    }

    pub fn reveal_line(&self, line: u32) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.reveal_line(line);
        }
    }

    /// `reveal_line` with the cursor on a word of the line (UTF-16 columns).
    pub fn reveal_place(&self, line: u32, col: u32, len: u32) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.reveal_place(line, col, len);
        }
    }

    pub fn get_cursor_line(&self) -> u32 {
        self.0.core.borrow().as_ref().map(|c| c.get_cursor_line()).unwrap_or(1)
    }

    pub fn get_selection_text(&self) -> String {
        self.0.core.borrow().as_ref().map(|c| c.get_selection_text()).unwrap_or_default()
    }

    pub fn replace_selection(&self, text: &str) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.replace_selection(text);
        }
    }

    /// Source line at the top of the view (fractional).
    pub fn get_top_line(&self) -> f64 {
        self.0.core.borrow().as_ref().map(|c| c.get_top_line()).unwrap_or(1.0)
    }

    pub fn scroll_to_line(&self, line: f64) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.scroll_to_line(line);
        }
    }

    /// Move the cursor without scrolling.
    pub fn set_cursor_line(&self, line: f64) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.set_cursor_line(line);
        }
    }

    /// Run a formatting command (`editor/src/format.js`).
    pub fn format(&self, name: &str) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.format(name);
        }
    }

    /// Remember where pictures dropped at (x, y) go, following later edits; 0 when the text
    /// cannot be changed.
    pub fn begin_insert(&self, x: f64, y: f64) -> u32 {
        self.0.core.borrow().as_ref().map(|c| c.begin_insert(x, y)).unwrap_or(0)
    }

    /// Insert picture links (none: give up) at the place of `begin_insert`, as one undo step.
    /// False when nothing could be inserted.
    pub fn finish_insert(&self, id: u32, links: &[String]) -> bool {
        let list: js_sys::Array = links.iter().map(|l| JsValue::from_str(l)).collect();
        let core = self.0.core.borrow();
        core.as_ref().is_some_and(|c| c.finish_insert(id, list))
    }

    pub fn set_crumbs(&self, names: &[String]) {
        if let Some(core) = self.0.core.borrow().as_ref() {
            core.set_crumbs(names_array(names));
        }
    }

    /// The note has a new path.
    pub fn set_note(&self, path: &str) {
        *self.0.note.borrow_mut() = path.to_string();
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.set_note(path);
        }
    }

    /// Read the originals of synced blocks again.
    pub fn refresh_synced(&self) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.refresh_synced();
        }
    }

    pub fn set_base_url(&self, url: &str) {
        self.0.root.set(parse_root_from_base_url(url));
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.set_base_url(url);
        }
    }

    pub fn open_search(&self) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.open_search();
        }
    }

    pub fn set_diagnostics(&self, items: &[EditorDiag]) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            let ser = serde_wasm_bindgen::Serializer::json_compatible();
            if let Ok(val) = items.serialize(&ser) {
                c.set_diagnostics(&val);
            }
        }
    }

    /// Cursor and scroll position as JSON; None once destroyed.
    pub fn view_state(&self) -> Option<serde_json::Value> {
        let core = self.0.core.borrow();
        serde_wasm_bindgen::from_value(core.as_ref()?.view_state()).ok().flatten()
    }

    /// Apply a `view_state`.
    pub fn restore_view(&self, state: &serde_json::Value) {
        if let Some(c) = self.0.core.borrow().as_ref() {
            if let Ok(v) = state.serialize(&serde_wasm_bindgen::Serializer::json_compatible()) {
                c.restore_view(&v);
            }
        }
    }

    pub fn destroy(&self) {
        if self.0.destroyed.replace(true) {
            return;
        }
        if let Some(c) = self.0.core.borrow_mut().take() {
            c.destroy();
        }
        self.0.keep.borrow_mut().clear();
    }
}
