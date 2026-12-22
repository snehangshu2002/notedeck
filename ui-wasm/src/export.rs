//! Export and print of notes, and the Copy or save menu of a diagram.
//!
//! Nothing of a note runs in the app's page. Diagrams and math are typeset in sandboxed frames;
//! for export and printing that frame only ever gets HTML the backend has cleaned.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use leptos::leptos_dom::helpers::TimeoutHandle;
use leptos::prelude::{Effect, GetUntracked, With};
use serde::Deserialize;
use serde_json::json;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::{HtmlCanvasElement, HtmlIFrameElement, HtmlImageElement, MessageEvent};

use crate::dialogs::CtxItem;
use crate::state::{Current, Store};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{confirm_box, context_menu, document, esc, modal, oneshot, spawn, timeout, toast, toast_err, Btn, ModalSpec};
use crate::viewers::common::{dir_url, next_token, note_bridge_url, preview_url};
use crate::viewers::note_links::embed_html;
use crate::viewers::text_util::{
    app_bridge_url, app_url, drop_preview, inject_into_html, markdown_css, on_load_once, post, read_text, set_preview,
};

/// Largest diagram copied or saved.
const MAX_SVG: usize = 3 * 1024 * 1024;

thread_local! {
    static PANDOC: Cell<bool> = const { Cell::new(false) };
    /// The frame being printed from; gone when printing is over (`end_print`).
    static PRINT: RefCell<Option<Printing>> = const { RefCell::new(None) };
}

/// Longest a print frame stays when it never says it is done. The dialog itself blocks the
/// page, so the time it is open hardly counts.
const PRINT_MAX_MS: u64 = 3 * 60 * 1000;

struct Printing {
    frame: HtmlIFrameElement,
    /// The frame's message token; also the staged page of an HTML note.
    token: String,
    /// Token of a Word document's pictures.
    media: Option<String>,
    /// What was open when the print started.
    opened: Option<String>,
    listener: Closure<dyn FnMut(MessageEvent)>,
    timer: Option<TimeoutHandle>,
}

/// Look for Pandoc, so that menus know whether to offer Word export.
pub fn detect_pandoc() {
    spawn(async {
        if let Ok(found) = invoke::<_, bool>("export_pandoc", &json!({})).await {
            PANDOC.with(|p| p.set(found));
        }
    });
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Markdown,
    Notebook,
    Html,
    Docx,
    Pdf,
    Other,
}

fn kind_of(path: &str) -> Kind {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "md" | "markdown" | "mdown" | "mkd" => Kind::Markdown,
        "ipynb" => Kind::Notebook,
        "html" | "htm" | "xhtml" => Kind::Html,
        "docx" => Kind::Docx,
        "pdf" => Kind::Pdf,
        _ => Kind::Other,
    }
}

#[derive(Clone, Copy)]
pub enum Format {
    Html,
    Word,
}

/// Export and print entries of a file's menu.
pub fn menu_items(store: Store, root: u32, path: &str, items: &mut Vec<CtxItem>) {
    let kind = kind_of(path);
    if matches!(kind, Kind::Markdown | Kind::Notebook) {
        let p = path.to_string();
        items.push(CtxItem::new("Export as HTML\u{2026}", "external", move || export(store, root, p.clone(), Format::Html)));
    }
    // Looked for again each time, so that installing it needs no restart.
    detect_pandoc();
    if kind == Kind::Markdown && PANDOC.with(Cell::get) {
        let p = path.to_string();
        items.push(CtxItem::new("Export as Word\u{2026}", "external", move || export(store, root, p.clone(), Format::Word)));
    }
    if kind != Kind::Other {
        let p = path.to_string();
        items.push(CtxItem::new("Print\u{2026}", "file", move || print(store, root, p.clone())));
    }
}

fn open_file(store: Store) -> Option<(u32, String)> {
    match store.current.get_untracked() {
        Some(Current::Entry { root, path, is_dir: false, .. }) => Some((root, path)),
        _ => None,
    }
}

/// From the command palette: the open file.
pub fn command(store: Store, printing: bool) {
    let Some((root, path)) = open_file(store) else {
        return toast("Open a file first", "info");
    };
    match kind_of(&path) {
        _ if printing => print(store, root, path),
        Kind::Markdown | Kind::Notebook => export(store, root, path, Format::Html),
        _ => toast("Only Markdown notes and notebooks can be exported", "info"),
    }
}

/// Export and print work on the file as saved, so unsaved typing is saved first.
async fn save_first(store: Store, root: u32, path: &str) -> Result<(), String> {
    if open_file(store).is_some_and(|(r, p)| r == root && p == path) && store.dirty.get_untracked() && !store.save(false).await {
        return Err("The file could not be saved, so nothing was exported or printed".into());
    }
    Ok(())
}

#[derive(Deserialize)]
struct Body {
    html: String,
    embeds: Vec<String>,
    problems: Vec<String>,
}

#[derive(Deserialize)]
struct Cleaned {
    html: String,
    problems: Vec<String>,
}

/// The finished body of the page, and what could not be included.
async fn finished_body(root: u32, path: &str, word: bool) -> Result<(String, Vec<String>), String> {
    let body: Body = invoke("export_body", &json!({ "root": root, "path": path })).await?;
    let mut embeds = HashMap::new();
    for target in body.embeds {
        let markup = embed_html(root, &target, false).await;
        embeds.insert(target, markup);
    }
    let args = json!({ "root": root, "path": path, "html": body.html, "embeds": embeds, "word": word });
    let cleaned: Cleaned = invoke("export_clean", &args).await?;
    let mut problems = body.problems;
    problems.extend(cleaned.problems);
    let html = typeset(cleaned.html).await?;
    if html.contains("class=\"nd-mermaid-error\"") {
        problems.push("A diagram could not be drawn; its source is shown instead".into());
    }
    Ok((html, problems))
}

fn hidden_frame(sandbox: &str) -> Option<HtmlIFrameElement> {
    let f: HtmlIFrameElement = document().create_element("iframe").ok()?.unchecked_into();
    let _ = f.set_attribute("sandbox", sandbox);
    let _ = f.set_attribute("aria-hidden", "true");
    let _ = f.set_attribute("tabindex", "-1");
    // Off screen but laid out: text has to be measured, and it can be printed.
    let _ = f.set_attribute("style", "position:fixed;left:-20000px;top:0;width:800px;height:1000px;border:0;");
    Some(f)
}

/// The type of a message that really comes from `frame` and carries its token.
fn frame_message(e: &MessageEvent, frame: &HtmlIFrameElement, token: &str) -> Option<String> {
    let (src, win) = (e.source()?, frame.content_window()?);
    if wasm_bindgen::JsValue::from(src) != wasm_bindgen::JsValue::from(win) {
        return None;
    }
    let data = e.data();
    let get = |k: &str| js_sys::Reflect::get(&data, &k.into()).ok().and_then(|v| v.as_string());
    (get("token").as_deref() == Some(token)).then(|| get("type")).flatten()
}

/// Math and diagrams of cleaned HTML, typeset in a frame of their own.
async fn typeset(html: String) -> Result<String, String> {
    let css = markdown_css().await?;
    let token = next_token();
    let frame = hidden_frame("allow-scripts").ok_or("Cannot make a frame")?;
    frame.set_srcdoc(&format!(
        r#"<!DOCTYPE html><html data-nd-md data-theme="light"><head><meta charset="utf-8"><style>{css}</style></head><body></body><script src="{}" data-nd-token="{}"></script></html>"#,
        esc(&app_bridge_url()),
        esc(&token)
    ));
    let (tx, rx) = oneshot::<Option<String>>();
    let tx = std::rc::Rc::new(RefCell::new(Some(tx)));
    let listener = {
        let (frame, token, tx) = (frame.clone(), token.clone(), tx.clone());
        Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            if frame_message(&e, &frame, &token).as_deref() == Some("rendered") {
                if let Some(tx) = tx.borrow_mut().take() {
                    tx.send(js_sys::Reflect::get(&e.data(), &"html".into()).ok().and_then(|v| v.as_string()));
                }
            }
        })
    };
    let window = web_sys::window().ok_or("no window")?;
    let _ = window.add_event_listener_with_callback("message", listener.as_ref().unchecked_ref());
    {
        let (f, token) = (frame.clone(), token.clone());
        on_load_once(&frame, move || post(&f, &token, json!({ "type": "render", "html": html })));
    }
    let _ = document().body().ok_or("no page")?.append_child(&frame);
    timeout(90_000, move || {
        if let Some(tx) = tx.borrow_mut().take() {
            tx.send(None);
        }
    });
    let out = rx.await;
    let _ = window.remove_event_listener_with_callback("message", listener.as_ref().unchecked_ref());
    frame.remove();
    out.ok_or_else(|| "The page could not be typeset".into())
}

fn report(saved: String, problems: Vec<String>) {
    if problems.is_empty() {
        return toast(format!("Saved {saved}"), "info");
    }
    let mut spec = ModalSpec::new("Saved, with something left out");
    let list: String = problems.iter().map(|p| format!("<li>{}</li>", esc(p))).collect();
    spec.message = format!("<p>{}</p><ul>{list}</ul>", esc(&saved));
    spec.buttons = vec![Btn::primary("OK", "ok")];
    spawn(async move {
        modal(spec).await;
    });
}

pub fn export(store: Store, root: u32, path: String, format: Format) {
    spawn(async move {
        let done: Result<(), String> = async {
            save_first(store, root, &path).await?;
            toast("Preparing the file\u{2026}", "info");
            let word = matches!(format, Format::Word);
            let (mut body, problems) = finished_body(root, &path, word).await?;
            let command = if word {
                body = png_pictures(body).await;
                "export_docx"
            } else {
                "export_html"
            };
            let saved: Option<String> = invoke(command, &json!({ "root": root, "path": path, "body": body })).await?;
            if let Some(saved) = saved {
                report(saved, problems);
            }
            Ok(())
        }
        .await;
        if let Err(e) = done {
            toast_err(e);
        }
    });
}

// ------------------------------------------------------------------ print

/// Remove the print frame and what was staged for it. With `token`, only that print.
fn end_print(token: Option<&str>) {
    let Some(p) = PRINT.with(|p| {
        let mut p = p.borrow_mut();
        p.take_if(|p| token.is_none_or(|t| t == p.token))
    }) else {
        return;
    };
    if let Some(w) = web_sys::window() {
        let _ = w.remove_event_listener_with_callback("message", p.listener.as_ref().unchecked_ref());
    }
    if let Some(t) = p.timer {
        t.clear();
    }
    p.frame.remove();
    drop_preview(&p.token);
    if let Some(m) = p.media {
        drop_preview(&m);
    }
    // This may run inside the listener, which must outlive its own call.
    let listener = p.listener;
    timeout(0, move || drop(listener));
}

fn opened(store: Store) -> Option<String> {
    store.current.get_untracked().and_then(|c| c.key())
}

/// Opening something else ends a print that is still around: the scripts of an HTML note must
/// not stay running out of sight. Call once, from the app component.
pub fn watch_print(store: Store) {
    Effect::new(move |_| {
        let now = store.current.with(|c| c.as_ref().and_then(Current::key));
        let stale = PRINT.with(|p| p.borrow().as_ref().filter(|p| p.opened != now).map(|p| p.token.clone()));
        if let Some(token) = stale {
            end_print(Some(&token));
        }
    });
}

/// Show the frame of a print, until it says `printed` or one of the fallbacks applies.
fn start_print(store: Store, frame: HtmlIFrameElement, token: String, media: Option<String>) {
    end_print(None);
    let listener = {
        let (frame, token) = (frame.clone(), token.clone());
        Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            if frame_message(&e, &frame, &token).as_deref() == Some("printed") {
                end_print(Some(&token));
            }
        })
    };
    if let Some(w) = web_sys::window() {
        let _ = w.add_event_listener_with_callback("message", listener.as_ref().unchecked_ref());
    }
    if let Some(body) = document().body() {
        let _ = body.append_child(&frame);
    }
    let timer = {
        let token = token.clone();
        timeout(PRINT_MAX_MS, move || end_print(Some(&token)))
    };
    let print = Printing { frame, token, media, opened: opened(store), listener, timer };
    PRINT.with(|p| *p.borrow_mut() = Some(print));
}

/// A frame that opens the print dialog for `page`, which holds no scripts of a note.
fn print_page(store: Store, page: String, media: Option<String>) -> Result<(), String> {
    let token = next_token();
    let script = format!(r#"<script src="{}" data-nd-token="{}"></script>"#, esc(&app_url("print-frame.js")), esc(&token));
    let at = page.rfind("</body>").unwrap_or(page.len());
    let Some(frame) = hidden_frame("allow-scripts allow-modals") else {
        if let Some(m) = media {
            drop_preview(&m);
        }
        return Err("Cannot make a frame".into());
    };
    frame.set_srcdoc(&format!("{}{script}{}", &page[..at], &page[at..]));
    start_print(store, frame, token, media);
    Ok(())
}

/// An HTML note prints from a frame like the one it is read in: its own scripts and styles.
async fn print_html(store: Store, root: u32, path: &str) -> Result<(), String> {
    let raw = read_text(root, path).await?;
    let token = next_token();
    let doc = inject_into_html(&raw, &dir_url(root, path), &token, &note_bridge_url());
    set_preview(&token, &doc).await?;
    let frame = hidden_frame("allow-scripts allow-modals").ok_or("Cannot make a frame")?;
    {
        let (f, token) = (frame.clone(), token.clone());
        on_load_once(&frame, move || {
            timeout(600, move || post(&f, &token, json!({ "type": "print" })));
        });
    }
    frame.set_src(&preview_url(&token, 0));
    start_print(store, frame, token, None);
    Ok(())
}

#[derive(Deserialize)]
struct Docx {
    html: String,
    token: String,
}

async fn print_docx(store: Store, root: u32, path: &str) -> Result<(), String> {
    let doc: Docx = invoke("render_docx", &json!({ "root": root, "path": path })).await?;
    let title = path.rsplit('/').next().unwrap_or(path);
    let page = format!(
        r#"<!DOCTYPE html><html data-theme="light"><head><meta charset="utf-8"><title>{}</title><link rel="stylesheet" href="{}"><style>
html, body {{ height: auto; overflow: visible; background: #fff; color: #000; }}
/* No @page margin (see PRINT_PAGE_CSS in the backend); the padding each page has on screen is too much. */
.docx-doc {{ padding: 0; }}
.docx-page {{ box-shadow: none; border: 0; margin: 0; padding: 0 12mm !important; width: auto; max-width: none; min-height: 0; }}
.docx-page + .docx-page {{ break-before: page; }}
h1, h2, h3, h4, h5, h6 {{ break-after: avoid; }} img, tr {{ break-inside: avoid; }}
</style></head><body><div class="docx-doc">{}</div></body></html>"#,
        esc(title),
        esc(&app_url("app.css")),
        doc.html
    );
    print_page(store, page, Some(doc.token))
}

pub fn print(store: Store, root: u32, path: String) {
    spawn(async move {
        let done: Result<(), String> = async {
            match kind_of(&path) {
                Kind::Markdown | Kind::Notebook => {
                    save_first(store, root, &path).await?;
                    toast("Preparing to print\u{2026}", "info");
                    let (body, problems) = finished_body(root, &path, false).await?;
                    let page: String = invoke("export_document", &json!({ "path": path, "body": body })).await?;
                    print_page(store, page, None)?;
                    if let Some(first) = problems.first() {
                        toast(format!("Printing without some parts: {first}"), "info");
                    }
                    Ok(())
                }
                Kind::Html => {
                    save_first(store, root, &path).await?;
                    print_html(store, root, &path).await
                }
                Kind::Docx => print_docx(store, root, &path).await,
                Kind::Pdf => {
                    let text = "NoteDeck cannot print a PDF well itself. Open it in your PDF program and print it there?";
                    if confirm_box("Print PDF", text, "Open", false).await {
                        invoke_unit("open_external", &json!({ "root": root, "path": path })).await?;
                    }
                    Ok(())
                }
                Kind::Other => Err("NoteDeck cannot print this kind of file. Use \u{201c}Open with default app\u{201d}.".into()),
            }
        }
        .await;
        if let Err(e) = done {
            toast_err(e);
        }
    });
}

// ------------------------------------------------------------------ pictures

/// A PNG `data:` URL of the picture at `url`, drawn at `scale` on white.
async fn rasterize(url: &str, scale: f64) -> Result<String, String> {
    let img: HtmlImageElement = document().create_element("img").map_err(|_| "no image")?.unchecked_into();
    let loaded = js_sys::Promise::new(&mut |ok, fail| {
        img.set_onload(Some(&ok));
        img.set_onerror(Some(&fail));
    });
    img.set_src(url);
    wasm_bindgen_futures::JsFuture::from(loaded).await.map_err(|_| "The picture cannot be drawn")?;
    let (w, h) = (img.natural_width().max(1) as f64, img.natural_height().max(1) as f64);
    // WebKit gives an empty canvas when it gets too large.
    let scale = scale.min(8000.0 / w).min(8000.0 / h);
    let canvas: HtmlCanvasElement = document().create_element("canvas").map_err(|_| "no canvas")?.unchecked_into();
    canvas.set_width((w * scale).ceil() as u32);
    canvas.set_height((h * scale).ceil() as u32);
    let ctx: web_sys::CanvasRenderingContext2d = canvas
        .get_context("2d")
        .ok()
        .flatten()
        .ok_or("no canvas")?
        .unchecked_into();
    ctx.set_fill_style_str("#ffffff");
    ctx.fill_rect(0.0, 0.0, w * scale, h * scale);
    ctx.draw_image_with_html_image_element_and_dw_and_dh(&img, 0.0, 0.0, w * scale, h * scale)
        .map_err(|_| "The picture cannot be drawn")?;
    canvas.to_data_url_with_type("image/png").map_err(|_| "The picture cannot be turned into a PNG".into())
}

/// Word cannot show every SVG: replace each inline one by a PNG.
async fn png_pictures(mut body: String) -> String {
    const OPEN: &str = "src=\"data:image/svg+xml";
    let mut from = 0;
    while let Some(at) = body[from..].find(OPEN).map(|p| p + from) {
        let start = at + 5;
        let Some(end) = body[start..].find('"').map(|p| p + start) else { break };
        match rasterize(&body[start..end], 2.0).await {
            Ok(png) => {
                from = start + png.len();
                body.replace_range(start..end, &png);
            }
            Err(_) => from = end,
        }
    }
    body
}

fn svg_url(svg: &str) -> String {
    format!("data:image/svg+xml;charset=utf-8,{}", String::from(js_sys::encode_uri_component(svg)))
}

fn copy_svg(svg: &str) {
    let ok = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w.navigator(), &"clipboard".into()).ok())
        .and_then(|cb| crate::util::js_call(&cb, "writeText", &[svg.into()]))
        .is_some();
    if ok {
        toast("Diagram copied as SVG", "info");
    } else {
        toast("The clipboard is not available", "error");
    }
}

fn save_png(root: u32, path: String, svg: String) {
    spawn(async move {
        // HTML inside a drawing leaves the canvas unreadable.
        if svg.contains("<foreignObject") {
            return toast("This kind of diagram cannot be saved as PNG. Copy it as SVG instead.", "error");
        }
        let done: Result<Option<String>, String> = async {
            let url = rasterize(&svg_url(&svg), 2.0).await?;
            let data = url.split_once(',').map(|(_, d)| d).ok_or("no picture")?;
            invoke("export_png", &json!({ "root": root, "path": path, "data": data })).await
        }
        .await;
        match done {
            Ok(Some(saved)) => toast(format!("Saved {saved}"), "info"),
            Ok(None) => {}
            Err(e) => toast_err(e),
        }
    });
}

/// Whether a tag of `svg` has an event handler attribute.
fn has_handler(svg: &str) -> bool {
    svg.split('<').any(|part| {
        let tag = part.split('>').next().unwrap_or_default();
        tag.split([' ', '\t', '\n', '\r', '/', '"', '\'']).skip(1).any(|a| a.starts_with("on") && a.contains('='))
    })
}

/// A frame asks for the menu of a diagram. A note's own script can send this too, so it only
/// opens a menu: nothing is copied or written without a click in it.
pub fn diagram_menu(root: u32, path: &str, svg: String, x: f64, y: f64) {
    let lower = svg.to_ascii_lowercase();
    if svg.len() > MAX_SVG || !lower.starts_with("<svg") || lower.contains("<script") || lower.contains("javascript:") || has_handler(&lower) {
        return toast("This diagram cannot be copied or saved", "error");
    }
    let (copy, save, path) = (svg.clone(), svg, path.to_string());
    let items = vec![
        CtxItem::new("Copy diagram as SVG", "copy", move || copy_svg(&copy)),
        CtxItem::new("Save diagram as PNG\u{2026}", "import", move || save_png(root, path.clone(), save.clone())),
    ];
    context_menu(x, y, items);
}

/// `diagram_menu` for a message of `frame`, whose coordinates are inside the frame.
pub fn diagram_menu_at(root: u32, path: &str, frame: Option<&HtmlIFrameElement>, svg: String, x: f64, y: f64) {
    let (left, top) = frame.map_or((0.0, 0.0), |f| {
        let r = f.get_bounding_client_rect();
        (r.left(), r.top())
    });
    diagram_menu(root, path, svg, left + x, top + y);
}

/// The page of one diagram, for a frame of its own in Live mode. Returns the frame's URL.
pub async fn stage_diagram(source: String, theme: String) -> String {
    let css = markdown_css().await.unwrap_or_default();
    let token = next_token();
    let doc = format!(
        r#"<!DOCTYPE html><html data-nd-fit data-theme="{}"><head><meta charset="utf-8"><style>{css}</style><style>html, body {{ margin: 0; padding: 0; max-width: none; overflow: hidden; background: transparent; }} .nd-mermaid {{ margin: 0; padding: 8px 0; }}</style></head><body><div class="nd-mermaid"><pre class="nd-mermaid-src"><code>{}</code></pre></div></body><script src="{}" data-nd-token="{}"></script></html>"#,
        esc(&theme),
        esc(&source),
        esc(&note_bridge_url()),
        esc(&token)
    );
    match set_preview(&token, &doc).await {
        Ok(()) => preview_url(&token, 0),
        Err(_) => String::new(),
    }
}
