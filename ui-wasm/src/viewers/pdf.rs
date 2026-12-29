//! PDF viewer on pdf.js (viewers.js `pdfView`, `loadPdfJs`). OWNER: pdf-latex agent.
//!
//! PUBLIC API (fixed: the documents agent's office/pptx views and the LaTeX editor use it):
//! - `PdfFileView(ctx)`: a library .pdf file (read in ranges from its `notefile:` URL).
//! - `PdfPane(ctx, bytes, note)`: PDF from bytes with the full toolbar (page nav, zoom, find),
//!   registering its `ViewerApi` through `ctx.register`. `note` is the badge text
//!   (e.g. "LibreOffice preview"). Used for LibreOffice conversions and pptx high fidelity.
//!
//! Internal (shared with `latex.rs`): `PdfHandle` + `PdfSurface`, the toolbar and the document
//! area without a `ViewerCtx`. pdf.js itself is driven by `pdf_glue.js` (the app CSP has no
//! eval, so it is loaded with plain dynamic `import()` from `vendor/pdfjs/`).

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use leptos::ev;
use leptos::html;
use leptos::leptos_dom::helpers::{set_timeout_with_handle, window_event_listener, TimeoutHandle};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use super::common::read_bytes;
use super::{Cb, FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::util::icon;

// ------------------------------------------------------------------ pdf.js glue

#[wasm_bindgen(module = "/src/viewers/pdf_glue.js")]
extern "C" {
    type PdfCore;

    #[wasm_bindgen(constructor)]
    fn new(area: &web_sys::Element, cb: &JsValue) -> PdfCore;
    #[wasm_bindgen(method, js_name = reload)]
    fn reload_promise(this: &PdfCore, bytes: &js_sys::Uint8Array) -> js_sys::Promise;
    #[wasm_bindgen(method, js_name = rememberPlace)]
    fn remember_place(this: &PdfCore, key: &str);
    #[wasm_bindgen(method, js_name = reloadUrl)]
    fn reload_url_promise(this: &PdfCore, url: &str) -> js_sys::Promise;
    #[wasm_bindgen(method, js_name = numPages)]
    fn num_pages(this: &PdfCore) -> u32;
    #[wasm_bindgen(method, js_name = setPage)]
    fn set_page(this: &PdfCore, n: u32);
    #[wasm_bindgen(method)]
    fn prev(this: &PdfCore);
    #[wasm_bindgen(method)]
    fn next(this: &PdfCore);
    #[wasm_bindgen(method, js_name = zoomIn)]
    fn zoom_in(this: &PdfCore);
    #[wasm_bindgen(method, js_name = zoomOut)]
    fn zoom_out(this: &PdfCore);
    #[wasm_bindgen(method, js_name = setScale)]
    fn set_scale(this: &PdfCore, v: &str);
    #[wasm_bindgen(method)]
    fn find(this: &PdfCore, query: &str, again: bool, prev: bool) -> js_sys::Promise;
    #[wasm_bindgen(method, js_name = clearFind)]
    fn clear_find(this: &PdfCore);
    #[wasm_bindgen(method, js_name = inverseAt)]
    fn inverse_at(this: &PdfCore, x: f64, y: f64, target: &web_sys::Element) -> JsValue;
    #[wasm_bindgen(method, js_name = textAt)]
    fn text_at(this: &PdfCore, x: f64, y: f64, target: &web_sys::Element) -> JsValue;
    #[wasm_bindgen(method, js_name = showLocation)]
    fn show_location(this: &PdfCore, page: u32, x: f64, y: f64, w: f64, h: f64) -> bool;
    #[wasm_bindgen(method, js_name = setHighlights)]
    fn set_highlights(this: &PdfCore, annots: &JsValue);
    #[wasm_bindgen(method, js_name = selectionRect)]
    fn selection_rect(this: &PdfCore) -> JsValue;
    #[wasm_bindgen(method, js_name = setView)]
    fn set_view(this: &PdfCore, json: &str);
    #[wasm_bindgen(method, js_name = ocrSet)]
    fn ocr_set(this: &PdfCore, pages: &JsValue);
    #[wasm_bindgen(method, js_name = ocrHasText)]
    fn ocr_has_text(this: &PdfCore, page: u32) -> js_sys::Promise;
    #[wasm_bindgen(method, js_name = ocrRender)]
    fn ocr_render(this: &PdfCore, page: u32) -> js_sys::Promise;
    #[wasm_bindgen(method)]
    fn clear(this: &PdfCore);
    #[wasm_bindgen(method)]
    fn park(this: &PdfCore);
    #[wasm_bindgen(method)]
    fn adopt(this: &PdfCore, area: &web_sys::Element, cb: &JsValue);
    #[wasm_bindgen(method)]
    fn destroy(this: &PdfCore);
}

/// A PDF viewer taken off the page with its document still drawn (see `PdfHandle::set_park`).
pub struct ParkedPdf(Option<PdfCore>);

impl Drop for ParkedPdf {
    fn drop(&mut self) {
        if let Some(c) = self.0.take() {
            c.destroy();
        }
    }
}

/// Zoom presets of the toolbar select (value, label).
const ZOOM_PRESETS: &[(&str, &str)] = &[
    ("page-width", "Fit width"),
    ("page-fit", "Fit page"),
    ("auto", "Auto"),
    ("0.75", "75%"),
    ("1", "100%"),
    ("1.25", "125%"),
    ("1.5", "150%"),
    ("2", "200%"),
];

// ------------------------------------------------------------------ handle

struct Inner {
    core: RefCell<Option<PdfCore>>,
    /// Closures handed to JS; kept alive until `destroy`.
    keep: RefCell<Vec<Box<dyn Any>>>,
    on_find: RefCell<Option<Cb<FindCount>>>,
    destroyed: Cell<bool>,
    /// The viewer to put on the page instead of a new one.
    adopted: RefCell<Option<ParkedPdf>>,
    /// Takes over the viewer when this handle is destroyed.
    park_to: RefCell<Option<Box<dyn FnOnce(ParkedPdf)>>>,
    on_view: RefCell<Option<Cb<String>>>,
    next_view: RefCell<Option<String>>,
    /// Page asked for before the document finished loading.
    pending_page: Cell<Option<u32>>,
    has_doc: RwSignal<bool>,
    /// Goes up with every document that opens (also the same file, changed on disk).
    loaded: RwSignal<u32>,
    placeholder: RwSignal<String>,
    pages: RwSignal<u32>,
    page: RwSignal<String>,
    zoom: RwSignal<String>,
    custom_zoom: RwSignal<Option<(String, String)>>,
    find_text: RwSignal<String>,
    find_label: RwSignal<String>,
    /// The toolbar's own find box, unless the surface is compact.
    find_box: NodeRef<html::Input>,
}

/// Controls one PDF surface (`PdfSurface`). Cheap to clone.
#[derive(Clone)]
pub struct PdfHandle(Rc<Inner>);

impl PdfHandle {
    pub fn new() -> Self {
        PdfHandle(Rc::new(Inner {
            core: RefCell::new(None),
            keep: RefCell::new(Vec::new()),
            on_find: RefCell::new(None),
            destroyed: Cell::new(false),
            adopted: RefCell::new(None),
            park_to: RefCell::new(None),
            on_view: RefCell::new(None),
            next_view: RefCell::new(None),
            pending_page: Cell::new(None),
            has_doc: RwSignal::new(false),
            loaded: RwSignal::new(0),
            placeholder: RwSignal::new(String::new()),
            pages: RwSignal::new(0),
            page: RwSignal::new("1".into()),
            zoom: RwSignal::new("page-width".into()),
            custom_zoom: RwSignal::new(None),
            find_text: RwSignal::new(String::new()),
            find_label: RwSignal::new(String::new()),
            find_box: NodeRef::new(),
        }))
    }

    /// Where find counts go (the shell's find bar).
    pub fn set_on_find(&self, cb: Cb<FindCount>) {
        *self.0.on_find.borrow_mut() = Some(cb);
    }

    /// Hand the viewer, document and all, to `f` when the pane goes away (if it shows a document).
    pub fn set_park(&self, f: impl FnOnce(ParkedPdf) + 'static) {
        *self.0.park_to.borrow_mut() = Some(Box::new(f));
    }

    /// Show a parked viewer in this pane. Call before the surface is mounted.
    pub fn adopt(&self, p: ParkedPdf) {
        self.0.has_doc.set(true);
        *self.0.adopted.borrow_mut() = Some(p);
    }

    /// Called with the reader's place (page, zoom, …) as JSON whenever it changes.
    pub fn set_on_view(&self, cb: Cb<String>) {
        *self.0.on_view.borrow_mut() = Some(cb);
    }

    /// Open the next document at a place reported by `set_on_view`.
    pub fn set_view(&self, json: &str) {
        match self.0.core.borrow().as_ref() {
            Some(c) => c.set_view(json),
            None => *self.0.next_view.borrow_mut() = Some(json.to_string()),
        }
    }

    /// Close the document: the placeholder shows again.
    pub fn clear(&self) {
        self.0.adopted.borrow_mut().take();
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.clear();
        }
        self.0.has_doc.try_set(false);
        self.0.pages.try_set(0);
        self.0.page.try_set("1".into());
    }

    /// Create the pdf.js side inside `area` (called once the surface is mounted).
    fn attach(&self, area: web_sys::Element) {
        if self.0.destroyed.get() || self.0.core.borrow().is_some() {
            return;
        }
        let i = &self.0;
        let cb = js_sys::Object::new();
        let set = |name: &str, f: &JsValue| {
            let _ = js_sys::Reflect::set(&cb, &JsValue::from_str(name), f);
        };
        let (has_doc, pages, page, zoom, custom, label) = (i.has_doc, i.pages, i.page, i.zoom, i.custom_zoom, i.find_label);
        let loaded = i.loaded;
        let on_doc = Closure::<dyn Fn(u32)>::new(move |n: u32| {
            has_doc.try_set(true);
            pages.try_set(n);
            loaded.try_update(|v| *v += 1);
        });
        let on_page = Closure::<dyn Fn(u32)>::new(move |n: u32| {
            page.try_set(n.to_string());
        });
        let on_scale = Closure::<dyn Fn(String, f64)>::new(move |preset: String, scale: f64| {
            let v = if preset.is_empty() { format!("{}", (scale * 100.0).round() / 100.0) } else { preset };
            if !ZOOM_PRESETS.iter().any(|(p, _)| *p == v) {
                custom.try_set(Some((v.clone(), format!("{}%", (scale * 100.0).round()))));
            }
            zoom.try_set(v);
        });
        let me = Rc::downgrade(&self.0);
        let on_find = Closure::<dyn Fn(u32, u32)>::new(move |current: u32, total: u32| {
            label.try_set(if total > 0 { format!("{current}/{total}") } else { String::new() });
            if let Some(i) = me.upgrade() {
                let cbk = i.on_find.borrow().clone();
                if let Some(cbk) = cbk {
                    cbk(FindCount { current: current as usize, total: total as usize });
                }
            }
        });
        set("onDoc", on_doc.as_ref());
        set("onPage", on_page.as_ref());
        set("onScale", on_scale.as_ref());
        set("onFind", on_find.as_ref());
        i.keep.borrow_mut().extend([Box::new(on_doc) as Box<dyn Any>, Box::new(on_page), Box::new(on_scale), Box::new(on_find)]);
        let on_view = i.on_view.borrow().clone();
        if let Some(f) = on_view {
            let c = Closure::<dyn Fn(String)>::new(move |v: String| f(v));
            set("onView", c.as_ref());
            i.keep.borrow_mut().push(Box::new(c));
        }
        let core = match i.adopted.borrow_mut().take().and_then(|mut p| p.0.take()) {
            Some(core) => {
                core.adopt(&area, &cb);
                core
            }
            None => PdfCore::new(&area, &cb),
        };
        if let Some(v) = i.next_view.borrow_mut().take() {
            core.set_view(&v);
        }
        *i.core.borrow_mut() = Some(core);
    }

    async fn wait_core(&self) -> Result<(), String> {
        for _ in 0..600 {
            if self.0.destroyed.get() {
                return Err("closed".into());
            }
            if self.0.core.borrow().is_some() {
                return Ok(());
            }
            next_frame().await;
        }
        Err("PDF viewer did not start".into())
    }

    /// Render `bytes` behind the current document and swap when drawn, keeping zoom and scroll.
    /// Ok(None) when a newer reload superseded this one.
    pub async fn reload(&self, bytes: &js_sys::Uint8Array) -> Result<Option<u32>, String> {
        self.open(|core| core.reload_promise(bytes)).await
    }

    /// Open the document where `key` was left last time (page, position, zoom). Call before loading.
    pub async fn remember_place(&self, key: &str) {
        if self.wait_core().await.is_ok() {
            if let Some(core) = self.0.core.borrow().as_ref() {
                core.remember_place(key);
            }
        }
    }

    /// Like `reload`, but pdf.js reads the parts it needs from `url`, and the current document is
    /// freed before the new one is opened.
    pub async fn reload_url(&self, url: &str) -> Result<Option<u32>, String> {
        self.open(|core| core.reload_url_promise(url)).await
    }

    async fn open(&self, start: impl FnOnce(&PdfCore) -> js_sys::Promise) -> Result<Option<u32>, String> {
        self.wait_core().await?;
        let promise = {
            let core = self.0.core.borrow();
            let Some(core) = core.as_ref() else { return Err("closed".into()) };
            start(core)
        };
        let v = JsFuture::from(promise).await.map_err(|e| js_err(&e))?;
        let n = v.as_f64().unwrap_or(0.0) as u32;
        if n > 0 {
            if let Some(page) = self.0.pending_page.take() {
                self.set_page(page);
            }
        }
        Ok((n > 0).then_some(n))
    }

    /// Show a message in place of the document (only while there is none).
    pub fn set_placeholder(&self, text: &str) {
        self.0.placeholder.try_set(text.to_string());
    }

    /// pdf.js find; `again` steps to the next/previous match of the same query.
    pub async fn find(&self, query: &str, again: bool, prev: bool) -> FindCount {
        let p = {
            let core = self.0.core.borrow();
            match core.as_ref() {
                Some(c) => c.find(query, again, prev),
                None => return FindCount::default(),
            }
        };
        match JsFuture::from(p).await {
            Ok(v) => {
                let a = js_sys::Array::from(&v);
                FindCount {
                    current: a.get(0).as_f64().unwrap_or(0.0) as usize,
                    total: a.get(1).as_f64().unwrap_or(0.0) as usize,
                }
            }
            Err(_) => FindCount::default(),
        }
    }

    /// Jump directly to a 1-based PDF page number.
    pub fn set_page(&self, page: u32) {
        let page = page.max(1);
        match self.0.core.borrow().as_ref() {
            Some(core) if core.num_pages() > 0 => core.set_page(page),
            _ => self.0.pending_page.set(Some(page)),
        }
    }

    /// Set PDF highlight overlays and repaint.
    pub fn set_highlights(&self, annots: &[notedeck_types::PdfAnnotation]) {
        if let Some(core) = self.0.core.borrow().as_ref() {
            let ser = serde_wasm_bindgen::Serializer::json_compatible();
            if let Ok(v) = serde::Serialize::serialize(annots, &ser) {
                core.set_highlights(&v);
            }
        }
    }

    /// Return `(page, rect_json, quote)` for the active PDF text selection, if any.
    pub fn selection_rect(&self) -> Option<(i64, String, String)> {
        let v = self.0.core.borrow().as_ref()?.selection_rect();
        if v.is_null() || v.is_undefined() {
            return None;
        }
        let page = js_sys::Reflect::get(&v, &JsValue::from_str("page")).ok()?.as_f64()? as i64;
        let rect_json = js_sys::Reflect::get(&v, &JsValue::from_str("rect_json")).ok()?.as_string()?;
        let quote = js_sys::Reflect::get(&v, &JsValue::from_str("quote")).ok()?.as_string()?;
        Some((page, rect_json, quote))
    }

    /// Counts the documents opened (0: none yet).
    pub fn loaded(&self) -> RwSignal<u32> {
        self.0.loaded
    }

    /// The number of pages and the one being read.
    pub fn place(&self) -> (RwSignal<u32>, RwSignal<String>) {
        (self.0.pages, self.0.page)
    }

    /// Use recognized text (a list of `OcrPage`) for pages without their own.
    pub fn ocr_set(&self, pages: &[notedeck_types::ocr::OcrPage]) {
        if let (Some(core), Ok(v)) = (self.0.core.borrow().as_ref(), serde_wasm_bindgen::to_value(pages)) {
            core.ocr_set(&v);
        }
    }

    pub async fn ocr_has_text(&self, page: u32) -> Result<bool, String> {
        let p = self.0.core.borrow().as_ref().map(|c| c.ocr_has_text(page)).ok_or("closed")?;
        Ok(JsFuture::from(p).await.map_err(|e| js_err(&e))?.is_truthy())
    }

    /// The picture of a page, as a PNG.
    pub async fn ocr_render(&self, page: u32) -> Result<js_sys::Uint8Array, String> {
        let p = self.0.core.borrow().as_ref().map(|c| c.ocr_render(page)).ok_or("closed")?;
        Ok(JsFuture::from(p).await.map_err(|e| js_err(&e))?.unchecked_into())
    }

    pub fn clear_find(&self) {
        self.0.find_text.try_set(String::new());
        if let Some(c) = self.0.core.borrow().as_ref() {
            c.clear_find();
        }
    }

    /// Mirror the query in the toolbar's own find box (the shell's bar drives pdf.js).
    pub fn show_query(&self, q: &str) {
        self.0.find_text.try_set(q.to_string());
    }

    /// Put the cursor in the toolbar's own find box. False when it has none.
    pub fn focus_find(&self) -> bool {
        let Some(input) = self.0.find_box.get_untracked().filter(|e| e.offset_parent().is_some()) else { return false };
        let _ = input.focus();
        input.select();
        true
    }

    /// SyncTeX inverse search: a click in the document -> (page, x, y) in bp from the page's top-left.
    pub fn inverse_at(&self, client_x: f64, client_y: f64, target: &web_sys::Element) -> Option<(u32, f64, f64)> {
        let core = self.0.core.borrow();
        let v = core.as_ref()?.inverse_at(client_x, client_y, target);
        if v.is_null() || v.is_undefined() {
            return None;
        }
        let a = js_sys::Array::from(&v);
        Some((a.get(0).as_f64()? as u32, a.get(1).as_f64()?, a.get(2).as_f64()?))
    }

    /// The page text before and after a click, or None when it is not on text.
    pub fn text_at(&self, client_x: f64, client_y: f64, target: &web_sys::Element) -> Option<(String, String)> {
        let core = self.0.core.borrow();
        let v = core.as_ref()?.text_at(client_x, client_y, target);
        if v.is_null() || v.is_undefined() {
            return None;
        }
        let a = js_sys::Array::from(&v);
        Some((a.get(0).as_string()?, a.get(1).as_string()?))
    }

    /// SyncTeX forward search: scroll to the place and flash a marker. False when the page isn't there.
    pub fn show_location(&self, page: u32, x: f64, y: f64, w: f64, h: f64) -> bool {
        self.0.core.borrow().as_ref().is_some_and(|c| c.show_location(page, x, y, w, h))
    }

    pub fn destroy(&self) {
        self.0.destroyed.set(true);
        let park_to = self.0.park_to.borrow_mut().take();
        if let Some(c) = self.0.core.borrow_mut().take() {
            match park_to.filter(|_| c.num_pages() > 0) {
                Some(f) => {
                    c.park();
                    f(ParkedPdf(Some(c)));
                }
                None => c.destroy(),
            }
        } else if let (Some(p), Some(f)) = (self.0.adopted.borrow_mut().take(), park_to) {
            f(p); // closed before it was on the page
        }
        self.0.keep.borrow_mut().clear();
    }
}

impl Default for PdfHandle {
    fn default() -> Self {
        Self::new()
    }
}

fn js_err(e: &JsValue) -> String {
    if let Some(s) = e.as_string() {
        return s;
    }
    js_sys::Reflect::get(e, &JsValue::from_str("message"))
        .ok()
        .and_then(|m| m.as_string())
        .unwrap_or_else(|| format!("{e:?}"))
}

async fn next_frame() {
    let p = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = web_sys::window() {
            let _ = w.request_animation_frame(&resolve);
        }
    });
    let _ = JsFuture::from(p).await;
}

// ------------------------------------------------------------------ surface

fn modal_open() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(".modal-backdrop").ok().flatten())
        .is_some()
}

/// True when Night Paper dimming should apply (only in dark mode).
pub(super) fn paper_dim_active(store: crate::state::Store) -> bool {
    store.theme.get() == "dark" && store.paper_dim.get()
}

const MOON_SVG: &str = r#"<svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>"#;
const SUN_SVG: &str = r#"<svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41"/></svg>"#;

/// Moon/sun "Night Paper" toggle button for document viewer sub-bars (shown in dark mode).
pub(super) fn night_paper_button(store: crate::state::Store) -> impl IntoView {
    view! {
        <button
            class="icon-btn"
            class:active=move || store.paper_dim.get()
            hidden=move || store.theme.get() != "dark"
            title=move || {
                if store.paper_dim.get() {
                    "Night Paper: on (switch to original paper)"
                } else {
                    "Night Paper: off (dim bright pages in dark mode)"
                }
            }
            aria-label="Toggle Night Paper"
            aria-pressed=move || if store.paper_dim.get() { "true" } else { "false" }
            inner_html=move || if store.paper_dim.get() { SUN_SVG } else { MOON_SVG }
            on:click=move |_| {
                store.toggle_paper_dim();
            }
        ></button>
    }
}

/// Toolbar and document area (viewers.js `pdfView` markup). `extra` fills the `.pdf-extra` slot
/// (LaTeX: status chip, recompile, export). `compact` hides the find box.
#[component]
pub fn PdfSurface(
    handle: PdfHandle,
    #[prop(optional)] compact: bool,
    #[prop(optional, into)] note: String,
    #[prop(optional)] extra: Option<Rc<dyn Fn() -> AnyView>>,
) -> impl IntoView {
    let store = crate::state::use_store();
    let i = handle.0.clone();
    let area_ref = NodeRef::<html::Div>::new();
    let zoom_ref = NodeRef::<html::Select>::new();
    let find_ref = i.find_box;

    {
        let handle = handle.clone();
        area_ref.on_load(move |el| {
            spawn_local(async move {
                for _ in 0..60 {
                    if el.is_connected() {
                        break;
                    }
                    next_frame().await;
                }
                handle.attach(el.unchecked_into());
            });
        });
    }

    // Keep the select in step with the zoom signals (custom option first, then the value).
    {
        let (zoom, custom) = (i.zoom, i.custom_zoom);
        Effect::new(move |_| {
            let v = zoom.get();
            let _ = custom.get();
            if let Some(sel) = zoom_ref.get() {
                sel.set_value(&v);
            }
        });
    }

    // Ctrl +/-/0 zoom (viewers.js onPdfKey).
    {
        let h = handle.clone();
        let key_listener = window_event_listener(ev::keydown, move |e: web_sys::KeyboardEvent| {
            if modal_open() || h.0.destroyed.get() || !(e.ctrl_key() || e.meta_key()) || e.alt_key() {
                return;
            }
            let core = h.0.core.borrow();
            let Some(core) = core.as_ref() else { return };
            match e.key().as_str() {
                "+" | "=" => {
                    e.prevent_default();
                    core.zoom_in();
                }
                "-" | "_" => {
                    e.prevent_default();
                    core.zoom_out();
                }
                "0" => {
                    e.prevent_default();
                    core.set_scale("page-width");
                }
                _ => {}
            }
        });
        on_cleanup(move || key_listener.remove());
    }

    let find_timer: StoredValue<Option<TimeoutHandle>, LocalStorage> = StoredValue::new_local(None);
    let do_find = {
        let h = handle.clone();
        move |again: bool, prev: bool| {
            let q = h.0.find_text.get_untracked();
            if q.is_empty() {
                return;
            }
            let h = h.clone();
            spawn_local(async move {
                h.find(&q, again, prev).await;
            });
        }
    };

    let on_cleanup_handle: StoredValue<PdfHandle, LocalStorage> = StoredValue::new_local(handle.clone());
    on_cleanup(move || {
        on_cleanup_handle.with_value(|h| h.destroy());
    });

    let with_core = {
        let h = handle.clone();
        move |f: &dyn Fn(&PdfCore)| {
            if let Some(c) = h.0.core.borrow().as_ref() {
                f(c);
            }
        }
    };

    let (page, pages, has_doc, placeholder) = (i.page, i.pages, i.has_doc, i.placeholder);
    let (custom, find_text, find_label) = (i.custom_zoom, i.find_text, i.find_label);
    let wc = with_core.clone();
    let on_prev = move |_| wc(&|c| c.prev());
    let wc = with_core.clone();
    let on_next = move |_| wc(&|c| c.next());
    let wc = with_core.clone();
    let on_in = move |_| wc(&|c| c.zoom_in());
    let wc = with_core.clone();
    let on_out = move |_| wc(&|c| c.zoom_out());
    let wc = with_core.clone();
    let on_page_change = move |ev: web_sys::Event| {
        let n = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
            .and_then(|i| i.value().trim().parse::<u32>().ok())
            .unwrap_or(1);
        wc(&|c| c.set_page(n));
    };
    let wc = with_core.clone();
    let on_zoom = move |ev: web_sys::Event| {
        let v = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlSelectElement>().ok()).map(|s| s.value());
        if let Some(v) = v {
            wc(&|c| c.set_scale(&v));
        }
    };

    let h1 = handle.clone();
    let on_find_input = move |ev: web_sys::Event| {
        let v = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()).map(|s| s.value()).unwrap_or_default();
        h1.0.find_text.set(v.clone());
        if let Some(t) = find_timer.get_value() {
            t.clear();
        }
        if v.is_empty() {
            if let Some(c) = h1.0.core.borrow().as_ref() {
                c.clear_find();
            }
        } else {
            let do_find = do_find.clone();
            let t = set_timeout_with_handle(move || do_find(false, false), Duration::from_millis(180)).ok();
            find_timer.set_value(t);
        }
    };
    let do_find_k = {
        let h = handle.clone();
        let find_text_sig = find_text;
        move |again: bool, prev: bool| {
            let q = find_text_sig.get_untracked();
            if q.is_empty() {
                return;
            }
            let h = h.clone();
            spawn_local(async move {
                h.find(&q, again, prev).await;
            });
        }
    };
    let dk = do_find_k.clone();
    let hk = handle.clone();
    let on_find_key = move |e: web_sys::KeyboardEvent| match e.key().as_str() {
        "Enter" => {
            e.prevent_default();
            dk(true, e.shift_key());
        }
        "Escape" => hk.clear_find(),
        _ => {}
    };
    let dk1 = do_find_k.clone();
    let dk2 = do_find_k;
    let hclear = handle.clone();

    let extra_view = extra.map(|f| view! { <span class="pdf-extra">{f()}</span> });
    let note_view = (!note.is_empty()).then(|| view! { <span class="note-badge">{note.clone()}</span> });

    view! {
        <div class="pdf-wrap">
            <div class="sub-toolbar">
                {note_view}
                <button class="icon-btn" title="Previous page" on:click=on_prev>"‹"</button>
                <span class="pager">
                    <input class="page-input" prop:value=move || page.get() on:change=on_page_change/>
                    " / "
                    <span class="page-count">{move || if pages.get() > 0 { pages.get().to_string() } else { "–".to_string() }}</span>
                </span>
                <button class="icon-btn" title="Next page" on:click=on_next>"›"</button>
                <span class="sep"></span>
                <button class="icon-btn" title="Zoom out (Ctrl -)" inner_html=icon("zoomOut", "") on:click=on_out></button>
                <select class="zoom" node_ref=zoom_ref on:change=on_zoom>
                    {ZOOM_PRESETS.iter().map(|(v, l)| view! { <option value=*v>{*l}</option> }).collect_view()}
                    {move || custom.get().map(|(v, l)| view! { <option class="custom" value=v>{l}</option> })}
                </select>
                <button class="icon-btn" title="Zoom in (Ctrl +)" inner_html=icon("zoomIn", "") on:click=on_in></button>
                <span class="grow"></span>
                {night_paper_button(store)}
                {extra_view}
                <span class="find-box" hidden=compact>
                    <input
                        class="find"
                        placeholder="Find in document"
                        spellcheck="false"
                        node_ref=find_ref
                        prop:value=move || find_text.get()
                        on:input=on_find_input
                        on:keydown=on_find_key
                    />
                    <button class="icon-btn small" title="Previous match (Shift+Enter)" on:click=move |_| dk1(true, true)>"‹"</button>
                    <button class="icon-btn small" title="Next match (Enter)" on:click=move |_| dk2(true, false)>"›"</button>
                    <button
                        class="icon-btn small"
                        title="Clear find"
                        on:click=move |_| {
                            hclear.clear_find();
                            if let Some(f) = find_ref.get_untracked() {
                                let _ = f.focus();
                            }
                        }
                    >"×"</button>
                    <span class="find-count">{move || find_label.get()}</span>
                </span>
            </div>
            <div class="pdf-area" class:paper-dim=move || paper_dim_active(store) node_ref=area_ref>
                <div class="pdf-placeholder empty-state" hidden=move || has_doc.get() || placeholder.get().is_empty()>
                    <p class="muted">{move || placeholder.get()}</p>
                </div>
            </div>
        </div>
    }
}

// ------------------------------------------------------------------ public viewers

/// ViewerApi shared by the PDF viewers (find through pdf.js, no editing).
pub(super) fn pdf_api(handle: &PdfHandle) -> ViewerApi {
    let h = handle.clone();
    let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> = Rc::new(move |q, forward, again| {
        let h = h.clone();
        Box::pin(async move {
            if q.is_empty() {
                h.clear_find();
                return FindCount::default();
            }
            h.show_query(&q);
            h.find(&q, again, !forward).await
        })
    });
    let h_clear = handle.clone();
    let clear: Rc<dyn Fn()> = Rc::new(move || h_clear.clear_find());
    let h_focus = handle.clone();
    let focus_find: Rc<dyn Fn() -> bool> = Rc::new(move || h_focus.focus_find());
    let h_goto = handle.clone();
    let goto_line: Rc<dyn Fn(u32)> = Rc::new(move |page| h_goto.set_page(page));
    ViewerApi {
        can_edit: false,
        find: Some(find),
        clear_find: Some(clear),
        focus_find: Some(focus_find),
        set_path: Some(Rc::new(|_| {})),
        goto_line: Some(goto_line),
        ..Default::default()
    }
}

fn pages_status(n: u32) -> String {
    format!("{n} page{}", if n == 1 { "" } else { "s" })
}

/// A library .pdf file with non-destructive highlight overlays & selection toolbar.
#[component]
pub fn PdfFileView(ctx: ViewerCtx) -> impl IntoView {
    let store = crate::state::use_store();
    let handle = PdfHandle::new();
    handle.set_on_find(ctx.on_find_count.clone());
    (ctx.register)(pdf_api(&handle));
    handle.set_placeholder("Loading…");

    let wrap_ref = NodeRef::<html::Div>::new();
    let sel_pending: RwSignal<Option<(i64, String, String)>> = RwSignal::new(None);
    let sel_pos: RwSignal<Option<(f64, f64)>> = RwSignal::new(None);
    let note_draft = RwSignal::new(String::new());
    let (h_load, ctx_load) = (handle.clone(), ctx.clone());
    let refresh_hl = Rc::new(move || {
        let (h, c) = (h_load.clone(), ctx_load.clone());
        spawn_local(async move {
            if let Ok(list) = crate::tauri::list_pdf_annotations(c.root, &c.path).await {
                h.set_highlights(&list);
            }
        });
    });

    {
        let (handle, ctx, refresh_hl) = (handle.clone(), ctx.clone(), refresh_hl.clone());
        spawn_local(async move {
            handle.remember_place(&format!("{}:{}", ctx.root, ctx.path)).await;
            let mut res = handle.reload_url(&crate::util::file_url(ctx.root, &ctx.path, "")).await;
            if res.is_err() && !handle.0.destroyed.get() {
                // The webview refused the range requests, or the PDF is damaged: try the whole file.
                res = match read_bytes(ctx.root, &ctx.path).await {
                    Ok(bytes) => handle.reload(&bytes).await,
                    Err(e) => {
                        handle.set_placeholder(&e);
                        return;
                    }
                };
            }
            match res {
                Ok(Some(n)) => {
                    (ctx.set_status)(pages_status(n));
                    refresh_hl();
                }
                Ok(None) => {}
                Err(e) => handle.set_placeholder(&format!("Cannot open this PDF: {e}")),
            }
        });
    }

    // Repaint when highlights change here, in the Notes drawer or from outside (an AI client).
    {
        let refresh = StoredValue::new_local(refresh_hl.clone());
        Effect::new(move |prev: Option<()>| {
            store.annot_rev.track();
            store.index_rev.track();
            if prev.is_some() {
                refresh.with_value(|f| f());
            }
        });
    }

    let h_sel = handle.clone();
    let on_mouseup = move |ev: web_sys::MouseEvent| {
        if ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|el| el.closest(".nd-pdf-hl-bar").ok().flatten().is_some())
        {
            return;
        }
        if let Some(sel) = h_sel.selection_rect() {
            let pos = (|| {
                let wrap = wrap_ref.get_untracked()?;
                let wr = wrap.get_bounding_client_rect();
                let wsel = web_sys::window()?.get_selection().ok()??;
                if wsel.range_count() == 0 {
                    return None;
                }
                let rr = wsel.get_range_at(0).ok()?.get_bounding_client_rect();
                if rr.width() == 0.0 && rr.height() == 0.0 {
                    return None;
                }
                let bar_w = 392.0_f64.min((wr.width() - 24.0).max(180.0));
                let bar_h = 40.0_f64;
                let pad = 12.0_f64;
                let top_min = 48.0_f64;
                let rel_cx = rr.left() + rr.width() * 0.5 - wr.left();
                let left = (rel_cx - bar_w * 0.5).clamp(pad, (wr.width() - bar_w - pad).max(pad));
                let rel_top = rr.top() - wr.top();
                let rel_bot = rr.bottom() - wr.top();
                let top_above = rel_top - bar_h - 10.0;
                let raw_top = if top_above < top_min { rel_bot + 10.0 } else { top_above };
                let top = raw_top.clamp(top_min, (wr.height() - bar_h - pad).max(top_min));
                Some((left, top))
            })();
            sel_pos.set(pos);
            sel_pending.set(Some(sel));
        } else if note_draft.with_untracked(|n| n.trim().is_empty()) {
            // A click elsewhere closes the bar, but not over a note that is not saved yet.
            sel_pos.set(None);
            sel_pending.set(None);
        }
    };

    // Enter and "Save" use the colour of the last highlight.
    let last_color: StoredValue<&'static str> = StoredValue::new("yellow");
    let dismiss = move || {
        sel_pending.set(None);
        sel_pos.set(None);
        note_draft.set(String::new());
    };
    let save_hl: StoredValue<Rc<dyn Fn(&'static str)>, LocalStorage> = StoredValue::new_local({
        let (root, path, set_status) = (ctx.root, ctx.path.clone(), ctx.set_status.clone());
        Rc::new(move |color: &'static str| {
            let Some((page, rect_json, quote)) = sel_pending.get_untracked() else { return };
            let comment = note_draft.get_untracked().trim().to_string();
            last_color.set_value(color);
            let (p, st) = (path.clone(), set_status.clone());
            sel_pending.set(None);
            sel_pos.set(None);
            note_draft.set(String::new());
            if let Some(sel) = web_sys::window().and_then(|w| w.get_selection().ok().flatten()) {
                let _ = sel.remove_all_ranges();
            }
            spawn_local(async move {
                match crate::tauri::add_pdf_annotation(root, &p, page, &rect_json, &quote, &comment, color).await {
                    Ok(_) => {
                        store.annot_rev.update(|t| *t += 1);
                        st(format!("Saved {color} highlight on page {page}"));
                    }
                    Err(e) => {
                        // Keep what was typed.
                        crate::util::toast_err(format!("Could not save highlight: {e}"));
                        note_draft.set(comment);
                        sel_pending.set(Some((page, rect_json, quote)));
                    }
                }
            });
        })
    });

    // Text recognition keeps its results in the library's own folder: not on a server.
    let ocr_handle = handle.clone();
    let ocr_bar = (!ctx.remote).then(|| view! { <crate::ocr::OcrBar handle=ocr_handle root=ctx.root path=ctx.path.clone()/> });

    view! {
        <div class="nd-pdf-wrap" node_ref=wrap_ref on:mouseup=on_mouseup>
            {ocr_bar}
            <PdfSurface handle=handle/>
            {move || sel_pending.get().map(|(page, _, _)| {
                let pos_style = sel_pos
                    .get()
                    .map(|(l, t)| format!("left: {l:.1}px; top: {t:.1}px; bottom: auto; transform: none;"))
                    .unwrap_or_default();
                view! {
                    <div class="nd-pdf-hl-bar" role="toolbar" aria-label="Highlight selection"
                        style=pos_style
                        on:mouseup=move |e: web_sys::MouseEvent| e.stop_propagation()>
                        <span class="nd-pdf-hl-lbl">{format!("p.{page}")}</span>
                        <button class="nd-hl-swatch yellow" title="Highlight yellow" on:click=move |_| save_hl.with_value(|f| f("yellow"))></button>
                        <button class="nd-hl-swatch green" title="Highlight green" on:click=move |_| save_hl.with_value(|f| f("green"))></button>
                        <button class="nd-hl-swatch blue" title="Highlight blue" on:click=move |_| save_hl.with_value(|f| f("blue"))></button>
                        <button class="nd-hl-swatch pink" title="Highlight pink" on:click=move |_| save_hl.with_value(|f| f("pink"))></button>
                        <input class="nd-pdf-hl-note" placeholder="Add note, then Enter" aria-label="Note for this highlight"
                            prop:value=move || note_draft.get()
                            on:input=move |ev| note_draft.set(event_target_value(&ev))
                            on:keydown=move |ev: web_sys::KeyboardEvent| match ev.key().as_str() {
                                // Enter also picks a word in an input method (Bengali, Hindi, Chinese…).
                                "Enter" if !ev.is_composing() => {
                                    ev.prevent_default();
                                    ev.stop_propagation();
                                    save_hl.with_value(|f| f(last_color.get_value()));
                                }
                                "Escape" => {
                                    ev.stop_propagation();
                                    dismiss();
                                }
                                _ => {}
                            }/>
                        <button class="nd-pdf-hl-save" title="Save the highlight and its note (Enter)"
                            on:click=move |_| save_hl.with_value(|f| f(last_color.get_value()))>"Save"</button>
                        <button class="notes-annot-del" title="Dismiss" on:click=move |_| dismiss()>"×"</button>
                    </div>
                }
            })}
        </div>
    }
}

/// PDF from bytes with the full toolbar; `note` is the badge text.
#[component]
pub fn PdfPane(ctx: ViewerCtx, bytes: js_sys::Uint8Array, #[prop(optional, into)] note: String) -> impl IntoView {
    let handle = PdfHandle::new();
    handle.set_on_find(ctx.on_find_count.clone());
    (ctx.register)(pdf_api(&handle));
    {
        let (handle, ctx) = (handle.clone(), ctx.clone());
        spawn_local(async move {
            match handle.reload(&bytes).await {
                Ok(Some(n)) => (ctx.set_status)(pages_status(n)),
                Ok(None) => {}
                Err(e) => handle.set_placeholder(&format!("Cannot open this PDF: {e}")),
            }
        });
    }
    view! { <PdfSurface handle=handle note=note/> }
}
