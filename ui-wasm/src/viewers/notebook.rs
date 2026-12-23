//! Jupyter notebook viewer & runner (`.ipynb`, nbformat v4).
//!
//! Security trust split:
//! - Safe in app DOM: `stream` and `text/plain` via text content + ANSI `<span>`s,
//!   `error` tracebacks via ANSI `<span>`s, `image/png` and `image/jpeg` as `data:` `<img>`,
//!   `image/svg+xml` as a UTF-8 `data:` `<img>` (scripts cannot run inside `<img>`).
//! - Sandboxed iframe ONLY (`set_preview` / `/__preview/<token>`, `NOTE_CSP`, NO
//!   `allow-same-origin`, NO IPC): `text/html`, `text/markdown`, `text/latex`,
//!   `application/javascript`, and markdown cells themselves.
//!
//! Kernels start lazily on the first Run, never on open.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{DraftContent, NbEnvStatus, NbEvent, NbKernelChoice, NbKernelStartResult, NbSetupEvent, NotebookFile};
use serde_json::{json, Map, Value};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlIFrameElement, HtmlSelectElement, HtmlTextAreaElement, MessageEvent};

use super::common::{dir_url, next_token, note_bridge_url, preview_url, DomFinder, IFRAME_BRIDGE_STYLE, SANDBOX};
use super::disk::{Disk, DiskApi};
use super::text_util::{drop_preview, markdown_css, render_md, set_preview, Local};
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::util::{base_name, esc, icon_view, toast_err};

/// Maximum lines shown initially for long stream / text/plain outputs.
const STREAM_TRUNC_LINES: usize = 5000;

/// Small helper to subscribe to a Tauri event and return an unlisten closure.
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["__TAURI__", "event"], js_name = listen, catch)]
    async fn listen_with_unlisten(event: &str, handler: &Closure<dyn FnMut(JsValue)>) -> Result<JsValue, JsValue>;
}

struct EventSub {
    _cb: Closure<dyn FnMut(JsValue)>,
    unlisten: Option<js_sys::Function>,
}

impl EventSub {
    fn remove(mut self) {
        if let Some(f) = self.unlisten.take() {
            let _ = f.call0(&JsValue::NULL);
        }
    }
}

async fn subscribe<F: FnMut(JsValue) + 'static>(event: &str, mut handler: F) -> Result<EventSub, String> {
    let cb = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
        let payload = js_sys::Reflect::get(&ev, &JsValue::from_str("payload")).unwrap_or(JsValue::NULL);
        handler(payload);
    });
    let un = listen_with_unlisten(event, &cb)
        .await
        .map_err(|e| e.as_string().unwrap_or_else(|| format!("{e:?}")))?;
    let unlisten = un.dyn_into::<js_sys::Function>().ok();
    Ok(EventSub { _cb: cb, unlisten })
}

// ------------------------------------------------------------------ JSON helpers

fn value_to_source(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr.iter().filter_map(|x| x.as_str()).collect::<String>(),
        _ => String::new(),
    }
}

fn source_to_value(s: &str) -> Value {
    if s.is_empty() {
        return Value::Array(vec![]);
    }
    let lines: Vec<Value> = s.split_inclusive('\n').map(|l| Value::String(l.to_string())).collect();
    Value::Array(lines)
}

fn bundle_text(bundle: &Map<String, Value>, mime: &str) -> Option<String> {
    let v = bundle.get(mime)?;
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(arr) => Some(arr.iter().filter_map(|x| x.as_str()).collect::<String>()),
        _ => Some(v.to_string()),
    }
}

fn kernel_lang_ext(doc: &Value) -> &'static str {
    let lang = doc
        .pointer("/metadata/kernelspec/language")
        .and_then(|v| v.as_str())
        .or_else(|| doc.pointer("/metadata/language_info/name").and_then(|v| v.as_str()))
        .unwrap_or("python");
    match lang.to_ascii_lowercase().as_str() {
        "python" | "python3" => "py",
        "javascript" | "js" | "node" => "js",
        "typescript" | "ts" => "ts",
        "rust" => "rs",
        "r" | "ir" => "r",
        "julia" => "jl",
        "bash" | "sh" | "zsh" => "sh",
        "sql" => "sql",
        "c" => "c",
        "c++" | "cpp" => "cpp",
        _ => "py",
    }
}

fn kernel_lang_name(doc: &Value) -> String {
    doc.pointer("/metadata/kernelspec/language")
        .and_then(|v| v.as_str())
        .or_else(|| doc.pointer("/metadata/language_info/name").and_then(|v| v.as_str()))
        .unwrap_or("python")
        .to_string()
}

fn data_url_svg(svg: &str) -> String {
    let enc = String::from(js_sys::encode_uri_component(svg));
    format!("data:image/svg+xml;charset=utf-8,{enc}")
}

/// Convert ANSI SGR escape sequences into safe HTML `<span class="ansi-...">` markup.
/// All input text is HTML-escaped so untrusted text can never inject markup.
fn ansi_to_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 64);
    let mut active: Vec<&'static str> = Vec::new();
    let mut span_open = false;

    let close_span = |out: &mut String, span_open: &mut bool| {
        if *span_open {
            out.push_str("</span>");
            *span_open = false;
        }
    };
    let open_span = |out: &mut String, classes: &[&str], span_open: &mut bool| {
        if !classes.is_empty() {
            out.push_str("<span class=\"");
            out.push_str(&classes.join(" "));
            out.push_str("\">");
            *span_open = true;
        }
    };

    let bytes = input.as_bytes();
    let mut i = 0;
    let mut text_start = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            if i > text_start {
                out.push_str(&esc(&input[text_start..i]));
            }
            let mut j = i + 2;
            while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                j += 1;
            }
            if j < bytes.len() {
                if bytes[j] == b'm' {
                    let params = &input[i + 2..j];
                    close_span(&mut out, &mut span_open);
                    if params.is_empty() {
                        active.clear();
                    } else {
                        for code in params.split(';') {
                            let n: u32 = code.parse().unwrap_or(0);
                            match n {
                                0 => active.clear(),
                                1 => active.push("ansi-bold"),
                                2 => active.push("ansi-dim"),
                                3 => active.push("ansi-italic"),
                                4 => active.push("ansi-underline"),
                                22 => active.retain(|c| *c != "ansi-bold" && *c != "ansi-dim"),
                                23 => active.retain(|c| *c != "ansi-italic"),
                                24 => active.retain(|c| *c != "ansi-underline"),
                                39 => active.retain(|c| !c.starts_with("ansi-fg-")),
                                30 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-30"); }
                                31 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-31"); }
                                32 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-32"); }
                                33 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-33"); }
                                34 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-34"); }
                                35 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-35"); }
                                36 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-36"); }
                                37 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-37"); }
                                90 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-90"); }
                                91 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-91"); }
                                92 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-92"); }
                                93 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-93"); }
                                94 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-94"); }
                                95 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-95"); }
                                96 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-96"); }
                                97 => { active.retain(|c| !c.starts_with("ansi-fg-")); active.push("ansi-fg-97"); }
                                _ => {}
                            }
                        }
                    }
                    open_span(&mut out, &active, &mut span_open);
                }
                i = j + 1;
                text_start = i;
                continue;
            }
        }
        i += 1;
    }
    if text_start < input.len() {
        out.push_str(&esc(&input[text_start..]));
    }
    close_span(&mut out, &mut span_open);
    out
}

fn auto_grow(ta: &HtmlTextAreaElement) {
    let style = web_sys::HtmlElement::style(ta);
    let _ = style.set_property("height", "auto");
    let h = ta.scroll_height().max(38);
    let _ = style.set_property("height", &format!("{h}px"));
}

fn build_cell_doc(body_html: &str, css: &str, theme: &str, base: &str, token: &str) -> String {
    let bridge = format!(
        r#"<script src="{}" data-nd-token="{}"></script>"#,
        esc(&note_bridge_url()),
        esc(token)
    );
    let extra = "html, body { margin: 0; padding: 6px 10px; overflow: hidden; } body > :first-child { margin-top: 0; } body > :last-child { margin-bottom: 0; }";
    format!(
        r#"<!DOCTYPE html><html data-theme="{}"><head><meta charset="utf-8"><base href="{}"><style id="nd-md-css">{}</style><style>{}{}</style></head><body>{}</body>{}</html>"#,
        esc(theme),
        esc(base),
        css,
        IFRAME_BRIDGE_STYLE,
        extra,
        body_html,
        bridge
    )
}

fn build_output_html_doc(raw_html: &str, theme: &str, base: &str, token: &str) -> String {
    let bridge = format!(
        r#"<script src="{}" data-nd-token="{}"></script>"#,
        esc(&note_bridge_url()),
        esc(token)
    );
    let bg = if theme == "dark" { "#000000" } else { "#ffffff" };
    let fg = if theme == "dark" { "#ECEEF2" } else { "#171717" };
    let border = if theme == "dark" { "rgba(255,255,255,0.12)" } else { "#e2e5ec" };
    let style = format!(
        "html, body {{ margin: 0; padding: 8px 10px; background: {bg}; color: {fg}; font: 13px/1.45 system-ui, -apple-system, sans-serif; overflow-x: auto; overflow-y: hidden; }}\
         table {{ border-collapse: collapse; font-size: 12.5px; }}\
         th, td {{ border: 1px solid {border}; padding: 4px 8px; text-align: left; }}\
         th {{ font-weight: 600; }}"
    );
    format!(
        r#"<!DOCTYPE html><html data-theme="{}"><head><meta charset="utf-8"><base href="{}"><style>{}{}</style></head><body>{}</body>{}</html>"#,
        esc(theme),
        esc(base),
        style,
        IFRAME_BRIDGE_STYLE,
        raw_html,
        bridge
    )
}

fn build_output_js_doc(js_code: &str, theme: &str, base: &str, token: &str) -> String {
    let bridge = format!(
        r#"<script src="{}" data-nd-token="{}"></script>"#,
        esc(&note_bridge_url()),
        esc(token)
    );
    let safe_script = format!("<div id=\"out\"></div><script>{js_code}</script>");
    build_output_html_doc(&safe_script, theme, base, token).replace(&bridge, &bridge)
}

fn truncate_lines(text: &str, max_lines: usize) -> (String, usize, bool) {
    let total = text.lines().count();
    if total <= max_lines {
        return (text.to_string(), total, false);
    }
    let mut end = 0;
    let mut count = 0;
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            count += 1;
            if count >= max_lines {
                end = idx + 1;
                break;
            }
        }
    }
    let sliced = if end > 0 { &text[..end] } else { text };
    (sliced.to_string(), total, true)
}

// ------------------------------------------------------------------ Cell & Notebook state

#[derive(Clone)]
struct CellState {
    uid: u64,
    raw: Arc<Mutex<Value>>,
    cell_type: RwSignal<String>,
    source: RwSignal<String>,
    execution_count: RwSignal<Option<u64>>,
    running: RwSignal<bool>,
    outputs: RwSignal<Vec<Value>>,
    editing: RwSignal<bool>,
    highlighted: RwSignal<Option<String>>,
    hl_key: Arc<Mutex<String>>,
}

impl CellState {
    fn from_json(uid: u64, val: Value) -> Self {
        let cell_type = val.get("cell_type").and_then(|v| v.as_str()).unwrap_or("code").to_string();
        let source = value_to_source(val.get("source"));
        let execution_count = val.get("execution_count").and_then(|v| v.as_u64());
        let outputs = val
            .get("outputs")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        Self {
            uid,
            raw: Arc::new(Mutex::new(val)),
            cell_type: RwSignal::new(cell_type),
            source: RwSignal::new(source),
            execution_count: RwSignal::new(execution_count),
            running: RwSignal::new(false),
            outputs: RwSignal::new(outputs),
            editing: RwSignal::new(false),
            highlighted: RwSignal::new(None),
            hl_key: Arc::new(Mutex::new(String::new())),
        }
    }

    fn new_empty(uid: u64, cell_type: &str) -> Self {
        let val = if cell_type == "code" {
            json!({
                "cell_type": "code",
                "execution_count": null,
                "metadata": {},
                "outputs": [],
                "source": []
            })
        } else {
            json!({
                "cell_type": "markdown",
                "metadata": {},
                "source": []
            })
        };
        let cs = Self::from_json(uid, val);
        cs.editing.set(true);
        cs
    }

    fn to_json(&self) -> Value {
        let mut obj = self.raw.lock().expect("lock").clone();
        if !obj.is_object() {
            obj = json!({});
        }
        let map = obj.as_object_mut().expect("object");
        let ctype = self.cell_type.get_untracked();
        map.insert("cell_type".into(), Value::String(ctype.clone()));
        map.insert("source".into(), source_to_value(&self.source.get_untracked()));
        if !map.contains_key("metadata") {
            map.insert("metadata".into(), json!({}));
        }
        if ctype == "code" {
            map.insert(
                "execution_count".into(),
                match self.execution_count.get_untracked() {
                    Some(n) => json!(n),
                    None => Value::Null,
                },
            );
            map.insert("outputs".into(), Value::Array(self.outputs.get_untracked()));
        } else {
            map.remove("execution_count");
            map.remove("outputs");
        }
        obj
    }
}

struct NbState {
    ctx: ViewerCtx,
    path: RefCell<String>,
    disk: Rc<Disk>,
    doc: RefCell<Value>,
    cells: RwSignal<Vec<CellState>>,
    next_uid: Cell<u64>,
    selected_uid: RwSignal<Option<u64>>,
    destroyed: Cell<bool>,

    // Kernel state
    kernels: RwSignal<Vec<NbKernelChoice>>,
    selected_choice_id: RwSignal<String>,
    kernel_id: RefCell<Option<String>>,
    kernel_status: RwSignal<String>, // "none" | "starting" | "idle" | "busy" | "dead"
    kernel_label: RwSignal<String>,

    // Execution queue
    queue: RefCell<VecDeque<u64>>,
    active_cell: RefCell<Option<u64>>,
    active_msg_id: RefCell<Option<String>>,
    executing: Cell<bool>,

    // Setup card
    env_status: RwSignal<Option<NbEnvStatus>>,
    setup_log: RwSignal<String>,
    setup_running: RwSignal<bool>,
    setup_error: RwSignal<Option<String>>,

    // Cached markdown css
    md_css: RefCell<String>,

    // DOM refs & cleanup
    cells_ref: NodeRef<html::Div>,
    preview_tokens: RefCell<Vec<String>>,
    subs: RefCell<Vec<EventSub>>,
}

impl NbState {
    fn alloc_uid(&self) -> u64 {
        let u = self.next_uid.get() + 1;
        self.next_uid.set(u);
        u
    }

    fn track_token(&self, token: &str) {
        self.preview_tokens.borrow_mut().push(token.to_string());
    }

    fn release_token(&self, token: &str) {
        self.preview_tokens.borrow_mut().retain(|t| t != token);
        drop_preview(token);
    }

    fn mark_dirty(&self) {
        (self.ctx.on_dirty)(true);
    }

    fn serialize_notebook(&self) -> Value {
        let mut root = self.doc.borrow().clone();
        if !root.is_object() {
            root = json!({
                "cells": [],
                "metadata": {},
                "nbformat": 4,
                "nbformat_minor": 5
            });
        }
        let cells_json: Vec<Value> = self.cells.get_untracked().iter().map(|c| c.to_json()).collect();
        root.as_object_mut().expect("object").insert("cells".into(), Value::Array(cells_json));
        root
    }

    async fn save(self: Rc<Self>) -> Result<bool, String> {
        let _turn = self.disk.turn().await;
        let path = self.path.borrow().clone();
        let notebook = self.serialize_notebook();
        let args = |expected: String| {
            let args = json!({ "root": self.ctx.root, "path": path, "notebook": notebook, "expected": expected });
            async move { invoke::<_, String>("nb_write", &args).await }
        };
        self.disk.save(&path, args).await?;
        // Something typed or printed while the file was being written still needs saving.
        (self.ctx.on_dirty)(self.serialize_notebook() != notebook);
        Ok(true)
    }

    async fn save_copy(self: Rc<Self>, to: String) -> Result<(), String> {
        let args = json!({ "root": self.ctx.root, "path": to, "notebook": self.serialize_notebook(), "expected": "" });
        invoke::<_, String>("nb_write", &args).await.map(|_| ())
    }

    fn find_cell(&self, uid: u64) -> Option<CellState> {
        self.cells.with_untracked(|cs| cs.iter().find(|c| c.uid == uid).cloned())
    }

    fn cell_index(&self, uid: u64) -> Option<usize> {
        self.cells.with_untracked(|cs| cs.iter().position(|c| c.uid == uid))
    }

    fn insert_cell(&self, at: usize, cell_type: &str) -> u64 {
        let uid = self.alloc_uid();
        let cs = CellState::new_empty(uid, cell_type);
        self.cells.update(|list| {
            let idx = at.min(list.len());
            list.insert(idx, cs);
        });
        self.selected_uid.set(Some(uid));
        self.mark_dirty();
        uid
    }

    fn move_cell(&self, uid: u64, delta: isize) {
        let Some(idx) = self.cell_index(uid) else { return };
        let len = self.cells.with_untracked(|l| l.len());
        let next = idx as isize + delta;
        if next < 0 || next >= len as isize {
            return;
        }
        self.cells.update(|list| {
            list.swap(idx, next as usize);
        });
        self.mark_dirty();
    }

    fn delete_cell(&self, uid: u64) {
        let Some(idx) = self.cell_index(uid) else { return };
        self.cells.update(|list| {
            list.remove(idx);
        });
        if self.selected_uid.get_untracked() == Some(uid) {
            let next_sel = self.cells.with_untracked(|list| {
                list.get(idx).or_else(|| idx.checked_sub(1).and_then(|i| list.get(i))).map(|c| c.uid)
            });
            self.selected_uid.set(next_sel);
        }
        self.queue.borrow_mut().retain(|&q| q != uid);
        self.mark_dirty();
    }

    fn toggle_cell_type(&self, uid: u64) {
        let Some(cell) = self.find_cell(uid) else { return };
        let next = if cell.cell_type.get_untracked() == "code" { "markdown" } else { "code" };
        cell.cell_type.set(next.to_string());
        if next != "code" {
            cell.outputs.set(vec![]);
            cell.execution_count.set(None);
        } else {
            *cell.hl_key.lock().expect("lock") = String::new();
        }
        self.mark_dirty();
    }

    fn clear_outputs(&self) {
        self.cells.with_untracked(|list| {
            for c in list {
                if c.cell_type.get_untracked() == "code" {
                    c.outputs.set(vec![]);
                    c.execution_count.set(None);
                }
            }
        });
        self.mark_dirty();
    }

    fn refresh_highlight(self: &Rc<Self>, cell: &CellState) {
        if cell.cell_type.get_untracked() != "code" {
            return;
        }
        let text = cell.source.get_untracked();
        let theme = self.ctx.theme.get_untracked();
        let ext = kernel_lang_ext(&self.doc.borrow());
        let key = format!("{theme}\0{ext}\0{text}");
        if *cell.hl_key.lock().expect("lock") == key {
            return;
        }
        *cell.hl_key.lock().expect("lock") = key.clone();
        if text.is_empty() {
            cell.highlighted.set(None);
            return;
        }
        let cell = cell.clone();
        let me = self.clone();
        let hl_path = format!("cell.{ext}");
        spawn_local(async move {
            match invoke::<_, String>("highlight_code", &json!({ "path": hl_path, "text": text, "theme": theme })).await {
                Ok(html) => {
                    if !me.destroyed.get() && *cell.hl_key.lock().expect("lock") == key {
                        cell.highlighted.try_set(Some(html));
                    }
                }
                Err(_) => {
                    if !me.destroyed.get() && *cell.hl_key.lock().expect("lock") == key {
                        cell.highlighted.try_set(None);
                    }
                }
            }
        });
    }

    async fn load_kernels_and_env(self: Rc<Self>) {
        let path = self.path.borrow().clone();
        let kernels = invoke::<_, Vec<NbKernelChoice>>(
            "nb_kernels",
            &json!({ "root": self.ctx.root, "path": path }),
        )
        .await
        .unwrap_or_default();
        if self.destroyed.get() {
            return;
        }
        let default_id = kernels
            .iter()
            .find(|k| k.is_default)
            .or_else(|| kernels.first())
            .map(|k| k.id.clone())
            .unwrap_or_default();
        self.kernels.try_set(kernels);
        if self.selected_choice_id.get_untracked().is_empty() {
            self.selected_choice_id.try_set(default_id);
        }

        if let Ok(st) = invoke::<_, NbEnvStatus>("nb_env_status", &NoArgs {}).await {
            if !self.destroyed.get() {
                self.setup_running.try_set(st.running);
                self.env_status.try_set(Some(st));
            }
        }
    }

    /// Explicitly chosen by the user in the kernel picker dropdown.
    /// Writes `metadata.kernelspec` and marks the notebook dirty.
    fn user_pick_kernel(self: &Rc<Self>, choice_id: String) {
        self.selected_choice_id.set(choice_id.clone());
        let chosen = self.kernels.with_untracked(|ks| ks.iter().find(|k| k.id == choice_id).cloned());
        if let Some(k) = chosen {
            let ks_name = k.spec_name.clone().unwrap_or_else(|| "python3".into());
            let lang = k.language.clone().unwrap_or_else(|| "python".into());
            {
                let mut doc = self.doc.borrow_mut();
                if !doc.is_object() {
                    *doc = json!({});
                }
                let root = doc.as_object_mut().expect("object");
                let meta = root.entry("metadata".to_string()).or_insert_with(|| json!({}));
                if let Some(m) = meta.as_object_mut() {
                    m.insert(
                        "kernelspec".into(),
                        json!({
                            "name": ks_name,
                            "display_name": k.label,
                            "language": lang,
                        }),
                    );
                }
            }
            self.mark_dirty();
            self.kernel_label.set(k.label);
        }
        // If a kernel is already running, shut it down so the next Run starts the chosen one.
        if self.kernel_id.borrow().is_some() {
            let me = self.clone();
            spawn_local(async move {
                me.shutdown_kernel().await;
            });
        }
    }

    async fn ensure_kernel(self: &Rc<Self>) -> Result<String, String> {
        if let Some(id) = self.kernel_id.borrow().clone() {
            if self.kernel_status.get_untracked() != "dead" {
                return Ok(id);
            }
        }
        let choice_id = self.selected_choice_id.get_untracked();
        if choice_id.is_empty() {
            return Err("No Python kernel is available. Set up Python using the card above.".into());
        }
        self.kernel_status.try_set("starting".into());
        let path = self.path.borrow().clone();
        let res = invoke::<_, NbKernelStartResult>(
            "nb_start",
            &json!({ "root": self.ctx.root, "path": path, "choiceId": choice_id }),
        )
        .await;
        match res {
            Ok(started) => {
                if self.destroyed.get() {
                    let _ = invoke_unit("nb_shutdown", &json!({ "kernelId": started.kernel_id })).await;
                    return Err("notebook closed".into());
                }
                *self.kernel_id.borrow_mut() = Some(started.kernel_id.clone());
                self.kernel_label.try_set(started.label);
                self.kernel_status.try_set("idle".into());
                Ok(started.kernel_id)
            }
            Err(e) => {
                self.kernel_status.try_set("dead".into());
                Err(e)
            }
        }
    }

    async fn shutdown_kernel(&self) {
        self.queue.borrow_mut().clear();
        self.active_cell.borrow_mut().take();
        self.active_msg_id.borrow_mut().take();
        self.executing.set(false);
        self.cells.with_untracked(|list| {
            for c in list {
                c.running.try_set(false);
            }
        });
        let kid = self.kernel_id.borrow_mut().take();
        if let Some(id) = kid {
            let _ = invoke_unit("nb_shutdown", &json!({ "kernelId": id })).await;
        }
        self.kernel_status.try_set("none".into());
    }

    fn enqueue_cell(self: &Rc<Self>, uid: u64) {
        let Some(cell) = self.find_cell(uid) else { return };
        if cell.cell_type.get_untracked() != "code" {
            cell.editing.set(false);
            return;
        }
        self.queue.borrow_mut().push_back(uid);
        cell.running.set(true);
        self.pump_queue();
    }

    fn run_all(self: &Rc<Self>) {
        let code_uids: Vec<u64> = self.cells.with_untracked(|list| {
            list.iter()
                .filter(|c| c.cell_type.get_untracked() == "code")
                .map(|c| c.uid)
                .collect()
        });
        for uid in code_uids {
            self.enqueue_cell(uid);
        }
    }

    fn run_and_advance(self: &Rc<Self>, uid: u64) {
        self.enqueue_cell(uid);
        if let Some(idx) = self.cell_index(uid) {
            let next_uid = self.cells.with_untracked(|list| list.get(idx + 1).map(|c| c.uid));
            match next_uid {
                Some(n) => self.selected_uid.set(Some(n)),
                None => {
                    let new_uid = self.insert_cell(idx + 1, "code");
                    self.selected_uid.set(Some(new_uid));
                }
            }
        }
    }

    fn run_and_insert_below(self: &Rc<Self>, uid: u64) {
        self.enqueue_cell(uid);
        if let Some(idx) = self.cell_index(uid) {
            let new_uid = self.insert_cell(idx + 1, "code");
            self.selected_uid.set(Some(new_uid));
        }
    }

    fn pump_queue(self: &Rc<Self>) {
        if self.executing.get() || self.destroyed.get() {
            return;
        }
        let Some(uid) = self.queue.borrow_mut().pop_front() else {
            return;
        };
        let Some(cell) = self.find_cell(uid) else {
            self.pump_queue();
            return;
        };
        self.executing.set(true);
        *self.active_cell.borrow_mut() = Some(uid);
        cell.outputs.set(vec![]);
        cell.running.set(true);
        let code = cell.source.get_untracked();
        let me = self.clone();
        spawn_local(async move {
            let kid = match me.ensure_kernel().await {
                Ok(id) => id,
                Err(e) => {
                    cell.running.try_set(false);
                    cell.outputs.update(|os| {
                        os.push(json!({
                            "output_type": "error",
                            "ename": "KernelError",
                            "evalue": e,
                            "traceback": [format!("KernelError: {e}")]
                        }));
                    });
                    me.executing.set(false);
                    me.active_cell.borrow_mut().take();
                    me.mark_dirty();
                    toast_err(e);
                    return;
                }
            };
            me.kernel_status.try_set("busy".into());
            match invoke::<_, String>("nb_execute", &json!({ "kernelId": kid, "code": code })).await {
                Ok(msg_id) => {
                    *me.active_msg_id.borrow_mut() = Some(msg_id);
                }
                Err(e) => {
                    cell.running.try_set(false);
                    cell.outputs.update(|os| {
                        os.push(json!({
                            "output_type": "error",
                            "ename": "ExecuteError",
                            "evalue": e,
                            "traceback": [format!("ExecuteError: {e}")]
                        }));
                    });
                    me.executing.set(false);
                    me.active_cell.borrow_mut().take();
                    me.kernel_status.try_set("idle".into());
                    me.mark_dirty();
                }
            }
        });
    }

    fn handle_nb_event(self: &Rc<Self>, ev: NbEvent) {
        if self.destroyed.get() {
            return;
        }
        let cur_kid = self.kernel_id.borrow().clone();
        if cur_kid.as_deref() != Some(ev.kernel.as_str()) {
            return;
        }
        let active_msg = self.active_msg_id.borrow().clone();
        let matches_active = active_msg.as_deref() == Some(ev.parent_msg_id.as_str()) && !ev.parent_msg_id.is_empty();
        let active_cell = self.active_cell.borrow().and_then(|uid| self.find_cell(uid));

        match ev.kind.as_str() {
            "status" => {
                let state = ev.data.get("execution_state").and_then(|v| v.as_str()).unwrap_or("idle");
                self.kernel_status.try_set(state.to_string());
                if state == "idle" && matches_active {
                    if let Some(cell) = active_cell {
                        cell.running.try_set(false);
                    }
                    self.active_cell.borrow_mut().take();
                    self.active_msg_id.borrow_mut().take();
                    self.executing.set(false);
                    self.pump_queue();
                }
            }
            "execute_input" => {
                if let (Some(cell), Some(n)) = (active_cell, ev.data.get("execution_count").and_then(|v| v.as_u64())) {
                    if matches_active {
                        cell.execution_count.try_set(Some(n));
                    }
                }
            }
            "stream" => {
                if let Some(cell) = active_cell {
                    let name = ev.data.get("name").and_then(|v| v.as_str()).unwrap_or("stdout");
                    let text = value_to_source(ev.data.get("text"));
                    cell.outputs.update(|os| {
                        if let Some(last) = os.last_mut() {
                            if last.get("output_type").and_then(|v| v.as_str()) == Some("stream")
                                && last.get("name").and_then(|v| v.as_str()) == Some(name)
                            {
                                let mut combined = value_to_source(last.get("text"));
                                combined.push_str(&text);
                                last.as_object_mut().expect("obj").insert("text".into(), Value::String(combined));
                                return;
                            }
                        }
                        os.push(json!({
                            "output_type": "stream",
                            "name": name,
                            "text": text
                        }));
                    });
                    self.mark_dirty();
                }
            }
            "display_data" => {
                if let Some(cell) = active_cell {
                    let data = ev.data.get("data").cloned().unwrap_or_else(|| json!({}));
                    let metadata = ev.data.get("metadata").cloned().unwrap_or_else(|| json!({}));
                    let transient = ev.data.get("transient").cloned();
                    let mut out = json!({
                        "output_type": "display_data",
                        "data": data,
                        "metadata": metadata,
                    });
                    if let Some(t) = transient {
                        out.as_object_mut().expect("obj").insert("transient".into(), t);
                    }
                    cell.outputs.update(|os| os.push(out));
                    self.mark_dirty();
                }
            }
            "update_display_data" => {
                let target_id = ev.data.pointer("/transient/display_id").and_then(|v| v.as_str());
                let new_data = ev.data.get("data").cloned().unwrap_or_else(|| json!({}));
                let new_meta = ev.data.get("metadata").cloned().unwrap_or_else(|| json!({}));
                if let Some(tid) = target_id {
                    self.cells.with_untracked(|list| {
                        for cell in list {
                            let mut changed = false;
                            cell.outputs.update(|os| {
                                for o in os.iter_mut() {
                                    if o.pointer("/transient/display_id").and_then(|v| v.as_str()) == Some(tid) {
                                        if let Some(m) = o.as_object_mut() {
                                            m.insert("data".into(), new_data.clone());
                                            m.insert("metadata".into(), new_meta.clone());
                                            changed = true;
                                        }
                                    }
                                }
                            });
                            if changed {
                                self.mark_dirty();
                            }
                        }
                    });
                }
            }
            "execute_result" => {
                if let Some(cell) = active_cell {
                    let n = ev.data.get("execution_count").and_then(|v| v.as_u64());
                    if let Some(n) = n {
                        cell.execution_count.try_set(Some(n));
                    }
                    let data = ev.data.get("data").cloned().unwrap_or_else(|| json!({}));
                    let metadata = ev.data.get("metadata").cloned().unwrap_or_else(|| json!({}));
                    cell.outputs.update(|os| {
                        os.push(json!({
                            "output_type": "execute_result",
                            "execution_count": n,
                            "data": data,
                            "metadata": metadata,
                        }));
                    });
                    self.mark_dirty();
                }
            }
            "error" => {
                if let Some(cell) = active_cell {
                    let ename = ev.data.get("ename").and_then(|v| v.as_str()).unwrap_or("Error");
                    let evalue = ev.data.get("evalue").and_then(|v| v.as_str()).unwrap_or("");
                    let traceback = ev.data.get("traceback").cloned().unwrap_or_else(|| json!([]));
                    cell.outputs.update(|os| {
                        os.push(json!({
                            "output_type": "error",
                            "ename": ename,
                            "evalue": evalue,
                            "traceback": traceback,
                        }));
                    });
                    self.mark_dirty();
                }
            }
            "clear_output" => {
                if let Some(cell) = active_cell {
                    cell.outputs.set(vec![]);
                    self.mark_dirty();
                }
            }
            _ => {}
        }
    }

    fn interrupt(self: &Rc<Self>) {
        let Some(kid) = self.kernel_id.borrow().clone() else { return };
        self.queue.borrow_mut().clear();
        self.cells.with_untracked(|list| {
            for c in list {
                if c.running.get_untracked() && self.active_cell.borrow().as_ref() != Some(&c.uid) {
                    c.running.try_set(false);
                }
            }
        });
        spawn_local(async move {
            if let Err(e) = invoke_unit("nb_interrupt", &json!({ "kernelId": kid })).await {
                toast_err(e);
            }
        });
    }

    fn restart(self: &Rc<Self>, run_all_after: bool) {
        let me = self.clone();
        spawn_local(async move {
            me.queue.borrow_mut().clear();
            me.active_cell.borrow_mut().take();
            me.active_msg_id.borrow_mut().take();
            me.executing.set(false);
            me.cells.with_untracked(|list| {
                for c in list {
                    c.running.try_set(false);
                }
            });
            let kid = me.kernel_id.borrow().clone();
            if let Some(id) = kid {
                me.kernel_status.try_set("starting".into());
                match invoke_unit("nb_restart", &json!({ "kernelId": id })).await {
                    Ok(()) => {
                        me.kernel_status.try_set("idle".into());
                        if run_all_after {
                            me.run_all();
                        }
                    }
                    Err(e) => {
                        me.kernel_status.try_set("dead".into());
                        toast_err(e);
                    }
                }
            } else if run_all_after {
                me.run_all();
            }
        });
    }

    fn start_setup(self: &Rc<Self>) {
        self.setup_running.set(true);
        self.setup_error.set(None);
        self.setup_log.set(String::new());
        let me = self.clone();
        spawn_local(async move {
            if let Err(e) = invoke_unit("nb_env_setup", &NoArgs {}).await {
                me.setup_running.try_set(false);
                me.setup_error.try_set(Some(e));
            }
        });
    }

    fn cancel_setup(&self) {
        spawn_local(async move {
            let _ = invoke_unit("nb_env_cancel", &NoArgs {}).await;
        });
    }

    fn destroy(&self) {
        self.destroyed.set(true);
        for s in self.subs.borrow_mut().drain(..) {
            s.remove();
        }
        for tok in self.preview_tokens.borrow_mut().drain(..) {
            drop_preview(&tok);
        }
        if let Some(kid) = self.kernel_id.borrow_mut().take() {
            spawn_local(async move {
                let _ = invoke_unit("nb_shutdown", &json!({ "kernelId": kid })).await;
            });
        }
    }
}

// ------------------------------------------------------------------ Lazy sandboxed iframe

#[component]
fn SandboxedFrame(
    nb: Rc<NbState>,
    html_doc: String,
    frame_class: &'static str,
    initial_height: u32,
) -> impl IntoView {
    let wrap_ref = NodeRef::<html::Div>::new();
    let token = next_token();
    let height = RwSignal::new(initial_height.max(28));
    let visible = RwSignal::new(false);
    let version = Cell::new(0u64);
    let iframe_slot: Rc<RefCell<Option<HtmlIFrameElement>>> = Rc::new(RefCell::new(None));
    let msg_guard: Rc<RefCell<Option<Closure<dyn FnMut(MessageEvent)>>>> = Rc::new(RefCell::new(None));
    let obs_slot: Rc<RefCell<Option<JsValue>>> = Rc::new(RefCell::new(None));
    let obs_cb: Rc<RefCell<Option<Closure<dyn FnMut(JsValue)>>>> = Rc::new(RefCell::new(None));
    // The builders leave the bridge's token empty; give the document this frame's token,
    // or the size messages it posts are never matched. The bridge tag is the last one.
    let mut html_doc = html_doc;
    if let Some(at) = html_doc.rfind(r#"data-nd-token="""#) {
        html_doc.insert_str(at + r#"data-nd-token=""#.len(), &token);
    }
    let doc_rc = Rc::new(html_doc);

    let nb_setup = nb.clone();
    let tok_setup = token.clone();
    let iframe_setup = iframe_slot.clone();
    let msg_setup = msg_guard.clone();
    let obs_setup = obs_slot.clone();
    let obs_cb_setup = obs_cb.clone();
    let doc_setup = doc_rc.clone();

    wrap_ref.on_load(move |el| {
        // Listen for `{nd: true, token, type: "size", height}` from this iframe's window only.
        let tok_m = tok_setup.clone();
        let iframe_m = iframe_setup.clone();
        let (root, path) = (nb_setup.ctx.root, nb_setup.path.borrow().clone());
        let cb = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            let Some(f) = iframe_m.borrow().clone() else { return };
            let (Some(src), Some(win)) = (e.source(), f.content_window()) else { return };
            if JsValue::from(src) != JsValue::from(win) {
                return;
            }
            let d = e.data();
            if !d.is_object() {
                return;
            }
            let get = |k: &str| js_sys::Reflect::get(&d, &JsValue::from_str(k)).ok();
            if get("nd").and_then(|v| v.as_bool()) != Some(true) {
                return;
            }
            if get("token").and_then(|v| v.as_string()).as_deref() != Some(tok_m.as_str()) {
                return;
            }
            if get("type").and_then(|v| v.as_string()).as_deref() == Some("diagram") {
                let num = |k: &str| get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
                if let Some(svg) = get("svg").and_then(|v| v.as_string()) {
                    crate::export::diagram_menu_at(root, &path, Some(&f), svg, num("x"), num("y"));
                }
            }
            if get("type").and_then(|v| v.as_string()).as_deref() == Some("size") {
                if let Some(h) = get("height").and_then(|v| v.as_f64()) {
                    let px = (h.ceil() as u32).clamp(24, 4000);
                    height.try_set(px);
                }
            }
        });
        if let Some(w) = web_sys::window() {
            let _ = w.add_event_listener_with_callback("message", cb.as_ref().unchecked_ref());
        }
        *msg_setup.borrow_mut() = Some(cb);

        // Mount lazily via IntersectionObserver to respect PreviewStore's 24-document cap.
        let mount_or_unmount = Rc::new({
            let nb = nb_setup.clone();
            let tok = tok_setup.clone();
            let iframe_slot = iframe_setup.clone();
            let el = el.clone();
            let doc_rc = doc_setup.clone();
            move |is_in: bool| {
                if nb.destroyed.get() {
                    return;
                }
                if is_in {
                    if iframe_slot.borrow().is_some() {
                        return;
                    }
                    visible.try_set(true);
                    let v = version.get() + 1;
                    version.set(v);
                    let nb2 = nb.clone();
                    let tok2 = tok.clone();
                    let iframe_slot2 = iframe_slot.clone();
                    let el2 = el.clone();
                    let doc2 = doc_rc.clone();
                    nb2.track_token(&tok2);
                    spawn_local(async move {
                        if let Err(e) = set_preview(&tok2, &doc2).await {
                            toast_err(e);
                            return;
                        }
                        if nb2.destroyed.get() || !visible.try_get_untracked().unwrap_or(false) {
                            nb2.release_token(&tok2);
                            return;
                        }
                        if iframe_slot2.borrow().is_some() {
                            return;
                        }
                        let doc_dom = web_sys::window().and_then(|w| w.document()).expect("doc");
                        let f: HtmlIFrameElement = doc_dom.create_element("iframe").expect("iframe").unchecked_into();
                        f.set_class_name(frame_class);
                        let _ = f.set_attribute("sandbox", SANDBOX);
                        let _ = web_sys::HtmlElement::style(&f).set_property("height", &format!("{}px", height.try_get_untracked().unwrap_or(60)));
                        f.set_src(&preview_url(&tok2, v));
                        let _ = el2.append_child(&f);
                        *iframe_slot2.borrow_mut() = Some(f);
                    });
                } else {
                    visible.try_set(false);
                    if let Some(f) = iframe_slot.borrow_mut().take() {
                        f.remove();
                    }
                    nb.release_token(&tok);
                }
            }
        });

        let win = web_sys::window();
        let io_ctor = win
            .as_ref()
            .and_then(|w| js_sys::Reflect::get(w, &JsValue::from_str("IntersectionObserver")).ok())
            .filter(|v| v.is_function());

        if let Some(ctor) = io_ctor {
            let mfn = mount_or_unmount.clone();
            let cb = Closure::<dyn FnMut(JsValue)>::new(move |entries: JsValue| {
                let arr: js_sys::Array = entries.unchecked_into();
                if let Some(first) = arr.get(0).dyn_into::<JsValue>().ok() {
                    let is_in = js_sys::Reflect::get(&first, &JsValue::from_str("isIntersecting"))
                        .ok()
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    mfn(is_in);
                }
            });
            let opts = js_sys::Object::new();
            let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("rootMargin"), &JsValue::from_str("400px 0px"));
            let args = js_sys::Array::of2(cb.as_ref(), &opts);
            let ctor_fn: js_sys::Function = ctor.unchecked_into();
            if let Ok(obs) = js_sys::Reflect::construct(&ctor_fn, &args) {
                if let Ok(obs_fn) = js_sys::Reflect::get(&obs, &JsValue::from_str("observe")) {
                    let _ = obs_fn.unchecked_into::<js_sys::Function>().call1(&obs, &el);
                }
                *obs_setup.borrow_mut() = Some(obs);
                *obs_cb_setup.borrow_mut() = Some(cb);
            } else {
                mount_or_unmount(true);
            }
        } else {
            mount_or_unmount(true);
        }
    });

    // Keep iframe height synchronized reactively.
    {
        let iframe_h = iframe_slot.clone();
        Effect::new(move |_| {
            let h = height.get();
            if let Some(f) = iframe_h.borrow().as_ref() {
                let _ = web_sys::HtmlElement::style(f).set_property("height", &format!("{h}px"));
            }
        });
    }

    let cleanup = Local::new((nb, token, iframe_slot, msg_guard, obs_slot, obs_cb));
    on_cleanup(move || {
        let (nb, token, iframe_slot, msg_guard, obs_slot, obs_cb) = cleanup.take();
        if let Some(obs) = obs_slot.borrow_mut().take() {
            if let Ok(df) = js_sys::Reflect::get(&obs, &JsValue::from_str("disconnect")) {
                let _ = df.unchecked_into::<js_sys::Function>().call0(&obs);
            }
        }
        drop(obs_cb.borrow_mut().take());
        if let Some(cb) = msg_guard.borrow_mut().take() {
            if let Some(w) = web_sys::window() {
                let _ = w.remove_event_listener_with_callback("message", cb.as_ref().unchecked_ref());
            }
        }
        if let Some(f) = iframe_slot.borrow_mut().take() {
            f.remove();
        }
        nb.release_token(&token);
    });

    view! {
        <div
            class="nb-md-frame-wrap"
            node_ref=wrap_ref
            style=move || format!("min-height: {}px;", height.get())
        ></div>
    }
}

// ------------------------------------------------------------------ Output rendering

#[component]
fn TruncatableAnsiOutput(text: String, css_class: &'static str) -> impl IntoView {
    let show_all = RwSignal::new(false);
    let (head, total, truncated) = truncate_lines(&text, STREAM_TRUNC_LINES);
    let head_html = ansi_to_html(&head);
    let full_html = if truncated { ansi_to_html(&text) } else { String::new() };

    view! {
        <div class="nb-output">
            <pre
                class=css_class
                inner_html=move || if show_all.get() && truncated { full_html.clone() } else { head_html.clone() }
            ></pre>
            {truncated.then(|| view! {
                <div class="nb-trunc-bar">
                    <span>{move || if show_all.get() { format!("Showing all {total} lines") } else { format!("Output truncated ({STREAM_TRUNC_LINES} of {total} lines)") }}</span>
                    <button class="nb-btn" on:click=move |_| show_all.update(|v| *v = !*v)>
                        {move || if show_all.get() { "Show less" } else { "Show all" }}
                    </button>
                </div>
            })}
        </div>
    }
}

#[component]
fn OutputView(nb: Rc<NbState>, out: Value) -> impl IntoView {
    let otype = out.get("output_type").and_then(|v| v.as_str()).unwrap_or("");
    let theme = nb.ctx.theme.get_untracked();
    let base = dir_url(nb.ctx.root, &nb.path.borrow());
    let md_css = nb.md_css.borrow().clone();

    match otype {
        "stream" => {
            let name = out.get("name").and_then(|v| v.as_str()).unwrap_or("stdout");
            let text = value_to_source(out.get("text"));
            let cls = if name == "stderr" { "nb-output-stream is-stderr" } else { "nb-output-stream" };
            view! { <TruncatableAnsiOutput text=text css_class=cls/> }.into_any()
        }
        "error" => {
            let tb = out
                .get("traceback")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("\n"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    let ename = out.get("ename").and_then(|v| v.as_str()).unwrap_or("Error");
                    let evalue = out.get("evalue").and_then(|v| v.as_str()).unwrap_or("");
                    format!("{ename}: {evalue}")
                });
            view! { <TruncatableAnsiOutput text=tb css_class="nb-output-error"/> }.into_any()
        }
        "display_data" | "execute_result" => {
            let Some(data) = out.get("data").and_then(|v| v.as_object()) else {
                return view! { <div class="nb-output"></div> }.into_any();
            };
            // Sandboxed-iframe-only MIME types (NEVER in app DOM):
            if let Some(js) = bundle_text(data, "application/javascript") {
                let doc = build_output_js_doc(&js, &theme, &base, "");
                return view! {
                    <div class="nb-output">
                        <SandboxedFrame nb=nb html_doc=doc frame_class="nb-output-frame" initial_height=60/>
                    </div>
                }
                .into_any();
            }
            if let Some(html) = bundle_text(data, "text/html") {
                let doc = build_output_html_doc(&html, &theme, &base, "");
                return view! {
                    <div class="nb-output">
                        <SandboxedFrame nb=nb html_doc=doc frame_class="nb-output-frame" initial_height=80/>
                    </div>
                }
                .into_any();
            }
            if let Some(md) = bundle_text(data, "text/markdown") {
                let doc_sig: RwSignal<Option<String>> = RwSignal::new(None);
                let nb_c = nb.clone();
                spawn_local(async move {
                    let rendered = render_md(&md).await.map(|r| r.html).unwrap_or_else(|_| esc(&md));
                    let doc = build_cell_doc(&rendered, &md_css, &theme, &base, "");
                    doc_sig.try_set(Some(doc));
                });
                let nb_sv: StoredValue<Rc<NbState>, LocalStorage> = StoredValue::new_local(nb_c);
                return view! {
                    <div class="nb-output">
                        {move || doc_sig.get().map(|d| {
                            let nb_i = nb_sv.get_value();
                            view! {
                                <SandboxedFrame nb=nb_i html_doc=d frame_class="nb-output-frame" initial_height=48/>
                            }
                        })}
                    </div>
                }
                .into_any();
            }
            if let Some(tex) = bundle_text(data, "text/latex") {
                let body = format!(r#"<div data-math-style="display">{}</div>"#, esc(&tex));
                let doc = build_cell_doc(&body, &md_css, &theme, &base, "");
                return view! {
                    <div class="nb-output">
                        <SandboxedFrame nb=nb html_doc=doc frame_class="nb-output-frame" initial_height=48/>
                    </div>
                }
                .into_any();
            }
            // Safe images in app DOM:
            if let Some(b64) = bundle_text(data, "image/png") {
                let src = format!("data:image/png;base64,{}", b64.trim());
                return view! { <div class="nb-output"><img class="nb-output-img" src=src alt="plot"/></div> }.into_any();
            }
            if let Some(b64) = bundle_text(data, "image/jpeg") {
                let src = format!("data:image/jpeg;base64,{}", b64.trim());
                return view! { <div class="nb-output"><img class="nb-output-img" src=src alt="image"/></div> }.into_any();
            }
            if let Some(svg) = bundle_text(data, "image/svg+xml") {
                let src = data_url_svg(&svg);
                return view! { <div class="nb-output"><img class="nb-output-img" src=src alt="svg"/></div> }.into_any();
            }
            if let Some(plain) = bundle_text(data, "text/plain") {
                return view! { <TruncatableAnsiOutput text=plain css_class="nb-output-text"/> }.into_any();
            }
            view! { <div class="nb-output"></div> }.into_any()
        }
        _ => view! { <div class="nb-output"></div> }.into_any(),
    }
}

// ------------------------------------------------------------------ Cell view

#[component]
fn CellView(nb: Rc<NbState>, cell: CellState) -> impl IntoView {
    let uid = cell.uid;
    let selected_uid = nb.selected_uid;
    let is_selected = move || selected_uid.get() == Some(uid);
    let is_running = move || cell.running.get();
    let is_code = move || cell.cell_type.get() == "code";
    let is_editing = move || cell.editing.get();

    let ta_ref = NodeRef::<html::Textarea>::new();
    {
        let cell_c = cell.clone();
        Effect::new(move |_| {
            if cell_c.editing.get() {
                if let Some(ta) = ta_ref.get() {
                    auto_grow(&ta);
                    let _ = ta.focus();
                }
            }
        });
    }

    // Trigger highlight when unfocused code cell mounts or theme changes.
    {
        let nb_h = nb.clone();
        let cell_h = cell.clone();
        Effect::new(move |_| {
            let _theme = nb_h.ctx.theme.get();
            let _src = cell_h.source.get();
            let ct = cell_h.cell_type.get();
            let ed = cell_h.editing.get();
            if ct == "code" && !ed {
                nb_h.refresh_highlight(&cell_h);
            }
        });
    }

    // Markdown rendered HTML cache for sandboxed iframe.
    let md_doc: RwSignal<Option<String>> = RwSignal::new(None);
    {
        let nb_m = nb.clone();
        let cell_m = cell.clone();
        Effect::new(move |_| {
            let ct = cell_m.cell_type.get();
            let ed = cell_m.editing.get();
            let src = cell_m.source.get();
            let theme = nb_m.ctx.theme.get();
            if ct != "code" && !ed {
                let nb2 = nb_m.clone();
                let base = dir_url(nb2.ctx.root, &nb2.path.borrow());
                let md_css = nb2.md_css.borrow().clone();
                spawn_local(async move {
                    let rendered = if src.trim().is_empty() {
                        "<p style=\"opacity:0.5;font-style:italic;\">(empty markdown cell — double-click to edit)</p>".to_string()
                    } else {
                        render_md(&src).await.map(|r| r.html).unwrap_or_else(|_| esc(&src))
                    };
                    let doc = build_cell_doc(&rendered, &md_css, &theme, &base, "");
                    md_doc.try_set(Some(doc));
                });
            }
        });
    }

    let on_select = {
        let nb = nb.clone();
        move |_| nb.selected_uid.set(Some(uid))
    };

    let nb_sv: StoredValue<Rc<NbState>, LocalStorage> = StoredValue::new_local(nb.clone());

    let on_keydown = {
        let cell = cell.clone();
        move |ev: web_sys::KeyboardEvent| {
            let k = ev.key();
            if k == "Enter" && ev.shift_key() {
                ev.prevent_default();
                ev.stop_propagation();
                if cell.cell_type.get_untracked() == "code" {
                    nb_sv.with_value(|nb| nb.run_and_advance(uid));
                } else {
                    cell.editing.set(false);
                    nb_sv.with_value(|nb| {
                        if let Some(idx) = nb.cell_index(uid) {
                            if let Some(next) = nb.cells.with_untracked(|l| l.get(idx + 1).map(|c| c.uid)) {
                                nb.selected_uid.set(Some(next));
                            }
                        }
                    });
                }
            } else if k == "Enter" && (ev.ctrl_key() || ev.meta_key()) {
                ev.prevent_default();
                ev.stop_propagation();
                if cell.cell_type.get_untracked() == "code" {
                    nb_sv.with_value(|nb| nb.enqueue_cell(uid));
                } else {
                    cell.editing.set(false);
                }
            } else if k == "Enter" && ev.alt_key() {
                ev.prevent_default();
                ev.stop_propagation();
                if cell.cell_type.get_untracked() == "code" {
                    nb_sv.with_value(|nb| nb.run_and_insert_below(uid));
                } else {
                    cell.editing.set(false);
                    nb_sv.with_value(|nb| {
                        if let Some(idx) = nb.cell_index(uid) {
                            nb.insert_cell(idx + 1, "code");
                        }
                    });
                }
            } else if k == "Escape" {
                cell.editing.set(false);
            }
        }
    };

    let nb_run = nb.clone();
    let nb_up = nb.clone();
    let nb_down = nb.clone();
    let nb_toggle = nb.clone();
    let nb_del = nb.clone();
    let cell_type_sig = cell.cell_type;
    let cell_outputs_sig = cell.outputs;
    let cell_edit_btn = cell.clone();
    let cell_edit_btn2 = cell.clone();
    let cell_dbl = cell.clone();
    let cell_preview_click = cell.clone();
    let cell_input = cell.clone();
    let cell_run_act = cell.clone();

    view! {
        <div
            class="nb-cell"
            class:is-selected=is_selected
            class:is-running=is_running
            tabindex="-1"
            on:mousedown=on_select
            on:keydown=move |ev: web_sys::KeyboardEvent| {
                if ev.key() == "Enter" && !is_editing() && !is_code() {
                    ev.prevent_default();
                    cell_edit_btn.editing.set(true);
                }
            }
        >
            <div class="nb-cell-actions">
                <button title="Run cell (Ctrl+Enter)" on:click=move |_| {
                    if is_code() { nb_run.enqueue_cell(uid); } else { cell_run_act.editing.set(false); }
                }>"▶"</button>
                {move || (!is_code()).then(|| {
                    let c = cell_edit_btn2.clone();
                    view! {
                        <button title="Edit markdown" on:click=move |_| c.editing.update(|v| *v = !*v)>
                            {move || if c.editing.get() { "View" } else { "Edit" }}
                        </button>
                    }
                })}
                <button title="Move up" on:click=move |_| nb_up.move_cell(uid, -1)>{icon_view("chevronUp", "")}</button>
                <button title="Move down" on:click=move |_| nb_down.move_cell(uid, 1)>{icon_view("chevronDown", "")}</button>
                <button title="Toggle code / markdown" on:click=move |_| nb_toggle.toggle_cell_type(uid)>
                    {move || if is_code() { "MD" } else { "Code" }}
                </button>
                <button class="is-danger" title="Delete cell" on:click=move |_| nb_del.delete_cell(uid)>{icon_view("trash", "")}</button>
            </div>

            <div class="nb-cell-row">
                <div class="nb-gutter">
                    {move || is_code().then(|| view! {
                        <span class="nb-exec-count">
                            {move || {
                                if cell.running.get() {
                                    "[*]".to_string()
                                } else if let Some(n) = cell.execution_count.get() {
                                    format!("[{n}]")
                                } else {
                                    "[ ]".to_string()
                                }
                            }}
                        </span>
                        <button
                            class="nb-run-btn"
                            title="Run cell (Shift+Enter)"
                            on:click=move |_| nb_sv.with_value(|nb| nb.enqueue_cell(uid))
                        >"▶"</button>
                    })}
                </div>

                <div class="nb-cell-body">
                    {move || {
                        let ct = cell.cell_type.get();
                        let ed = cell.editing.get();
                        if ed {
                            let c_in = cell_input.clone();
                            let c_blur = cell.clone();
                            let on_kd = on_keydown.clone();
                            view! {
                                <div class="nb-input-box">
                                    <textarea
                                        class="nb-textarea"
                                        node_ref=ta_ref
                                        spellcheck="false"
                                        prop:value=move || c_in.source.get()
                                        on:input=move |ev| {
                                            let ta: HtmlTextAreaElement = event_target(&ev);
                                            c_in.source.set(ta.value());
                                            auto_grow(&ta);
                                            nb_sv.with_value(|nb| nb.mark_dirty());
                                        }
                                        on:blur=move |_| {
                                            if c_blur.cell_type.get_untracked() == "code" {
                                                c_blur.editing.set(false);
                                            }
                                        }
                                        on:keydown=on_kd
                                    ></textarea>
                                </div>
                            }
                            .into_any()
                        } else if ct == "code" {
                            let c_click = cell_preview_click.clone();
                            view! {
                                <div
                                    class="nb-input-box nb-code-preview"
                                    class:is-empty=move || cell.source.with(|s| s.is_empty())
                                    on:click=move |_| c_click.editing.set(true)
                                    inner_html=move || {
                                        if let Some(hl) = cell.highlighted.get() {
                                            hl
                                        } else {
                                            let s = cell.source.get();
                                            if s.is_empty() {
                                                "<span>(empty cell)</span>".to_string()
                                            } else {
                                                format!("<pre>{}</pre>", esc(&s))
                                            }
                                        }
                                    }
                                ></div>
                            }
                            .into_any()
                        } else {
                            let c_dbl = cell_dbl.clone();
                            view! {
                                <div on:dblclick=move |_| c_dbl.editing.set(true)>
                                    {move || md_doc.get().map(|d| {
                                        let nb_f = nb_sv.get_value();
                                        view! {
                                            <SandboxedFrame nb=nb_f html_doc=d frame_class="nb-md-frame" initial_height=36/>
                                        }
                                    })}
                                </div>
                            }
                            .into_any()
                        }
                    }}

                    {move || {
                        let outs = cell_outputs_sig.get();
                        if cell_type_sig.get() != "code" || outs.is_empty() {
                            return None;
                        }
                        let nb_o = nb_sv.get_value();
                        Some(view! {
                            <div class="nb-outputs">
                                {outs.into_iter().map(|o| view! {
                                    <OutputView nb=nb_o.clone() out=o/>
                                }).collect_view()}
                            </div>
                        })
                    }}
                </div>
            </div>
        </div>
    }
}

// ------------------------------------------------------------------ Setup card

#[component]
fn SetupCard(nb: Rc<NbState>) -> impl IntoView {
    let nb_sv: StoredValue<Rc<NbState>, LocalStorage> = StoredValue::new_local(nb);
    let show = move || {
        nb_sv.with_value(|nb| {
            nb.kernels.with(|ks| ks.is_empty()) || nb.setup_running.get() || nb.setup_error.with(|e| e.is_some())
        })
    };
    view! {
        <Show when=show>
            <div class="nb-setup-card">
                <div class="nb-setup-head">
                    <span class="nb-setup-title">"Python kernel required"</span>
                    <div class="nb-setup-actions">
                        {move || {
                            let running = nb_sv.with_value(|nb| nb.setup_running.get());
                            let has_uv = nb_sv.with_value(|nb| {
                                nb.env_status.with(|s| s.as_ref().and_then(|x| x.uv_path.clone()).is_some())
                            });
                            if running {
                                view! {
                                    <button class="nb-btn danger" on:click=move |_| nb_sv.with_value(|nb| nb.cancel_setup())>"Cancel"</button>
                                }
                                .into_any()
                            } else if has_uv {
                                view! {
                                    <button class="nb-btn primary" on:click=move |_| nb_sv.with_value(|nb| nb.start_setup())>"Set up Python (uv)"</button>
                                }
                                .into_any()
                            } else {
                                view! { <span class="muted small">"Install uv first"</span> }.into_any()
                            }
                        }}
                    </div>
                </div>
                {move || {
                    let has_uv = nb_sv.with_value(|nb| {
                        nb.env_status.with(|s| s.as_ref().and_then(|x| x.uv_path.clone()).is_some())
                    });
                    if has_uv {
                        view! {
                            <p class="nb-setup-desc">"No Python kernel with ipykernel was found. NoteDeck can create a managed environment using uv."</p>
                        }
                        .into_any()
                    } else {
                        view! {
                            <p class="nb-setup-desc">
                                "Install uv to run Python notebooks: "
                                <code>"curl -LsSf https://astral.sh/uv/install.sh | sh"</code>
                                " (Linux/macOS) or "
                                <code>"winget install astral-sh.uv"</code>
                                " (Windows)."
                            </p>
                        }
                        .into_any()
                    }
                }}
                {move || nb_sv.with_value(|nb| nb.setup_error.get()).map(|e| view! { <div class="nb-setup-error">{e}</div> })}
                {move || {
                    let log = nb_sv.with_value(|nb| nb.setup_log.get());
                    (!log.is_empty()).then(|| view! { <pre class="nb-setup-log">{log}</pre> })
                }}
            </div>
        </Show>
    }
}

// ------------------------------------------------------------------ Root viewer

/// (label, explanation) of the kernel state shown in the toolbar.
fn kernel_label(status: &str) -> (&'static str, &'static str) {
    match status {
        "starting" => ("Starting\u{2026}", "The kernel is starting"),
        "idle" => ("Ready", "The kernel is running and waiting for code"),
        "busy" => ("Running\u{2026}", "The kernel is running code"),
        "dead" => ("Stopped", "The kernel stopped. Restart it to run code again."),
        _ => ("Not started", "The kernel starts when you run a cell"),
    }
}

#[component]
pub fn NotebookViewer(ctx: ViewerCtx) -> impl IntoView {
    let loaded: RwSignal<Option<Result<(NotebookFile, String), String>>> = RwSignal::new(None);
    {
        let ctx = ctx.clone();
        spawn_local(async move {
            let css = markdown_css().await.unwrap_or_default();
            let nb = invoke::<_, NotebookFile>("nb_read", &json!({ "root": ctx.root, "path": ctx.path })).await;
            loaded.try_set(Some(nb.map(|v| (v, css))));
        });
    }
    let ctx_sv: StoredValue<ViewerCtx, LocalStorage> = StoredValue::new_local(ctx);
    move || match loaded.get() {
        None => view! { <div class="empty-state"><p class="muted">"Loading notebook…"</p></div> }.into_any(),
        Some(Err(e)) => {
            let ctx = ctx_sv.get_value();
            (ctx.register)(ViewerApi::default());
            view! {
                <div class="empty-state">
                    <h2>{base_name(&ctx.path).to_string()}</h2>
                    <p class="muted">{e}</p>
                </div>
            }
            .into_any()
        }
        Some(Ok((file, md_css))) => view! {
            <NotebookBody ctx=ctx_sv.get_value() doc=file.notebook version=file.version md_css=md_css/>
        }
        .into_any(),
    }
}

#[component]
fn NotebookBody(ctx: ViewerCtx, doc: Value, version: String, md_css: String) -> impl IntoView {
    let initial_cells_val = doc.get("cells").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut cell_states = Vec::with_capacity(initial_cells_val.len());
    let mut uid = 0u64;
    for cv in initial_cells_val {
        uid += 1;
        cell_states.push(CellState::from_json(uid, cv));
    }
    let initial_label = doc
        .pointer("/metadata/kernelspec/display_name")
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or_else(|| kernel_lang_name(&doc));

    let nb = Rc::new(NbState {
        path: RefCell::new(ctx.path.clone()),
        disk: Disk::new(ctx.root, version, false),
        doc: RefCell::new(doc),
        cells: RwSignal::new(cell_states),
        next_uid: Cell::new(uid),
        selected_uid: RwSignal::new(None),
        destroyed: Cell::new(false),
        ctx: ctx.clone(),
        kernels: RwSignal::new(vec![]),
        selected_choice_id: RwSignal::new(String::new()),
        kernel_id: RefCell::new(None),
        kernel_status: RwSignal::new("none".into()),
        kernel_label: RwSignal::new(initial_label),
        queue: RefCell::new(VecDeque::new()),
        active_cell: RefCell::new(None),
        active_msg_id: RefCell::new(None),
        executing: Cell::new(false),
        env_status: RwSignal::new(None),
        setup_log: RwSignal::new(String::new()),
        setup_running: RwSignal::new(false),
        setup_error: RwSignal::new(None),
        md_css: RefCell::new(md_css),
        cells_ref: NodeRef::new(),
        preview_tokens: RefCell::new(Vec::new()),
        subs: RefCell::new(Vec::new()),
    });

    // Register ViewerApi
    {
        let cells_ref = nb.cells_ref;
        let finder = DomFinder::new(move || cells_ref.get().map(|e| e.unchecked_into::<Element>()));
        let on_count = ctx.on_find_count.clone();
        let f_find = finder.clone();
        let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> = Rc::new(move |q, fwd, again| {
            let c = f_find.find(&q, fwd, again);
            on_count(c);
            Box::pin(async move { c })
        });
        let f_clear = finder;
        let on_count_c = ctx.on_find_count.clone();
        let clear: Rc<dyn Fn()> = Rc::new(move || {
            let c = f_clear.clear();
            on_count_c(c);
        });
        let nb_save = nb.clone();
        let save: Rc<dyn Fn() -> LocalFuture<Result<bool, String>>> = Rc::new(move || {
            let me = nb_save.clone();
            Box::pin(async move { me.save().await })
        });
        let (nb_path, nb_idle, nb_copy) = (nb.clone(), nb.clone(), nb.clone());
        let set_path: Rc<dyn Fn(String)> = Rc::new(move |p| {
            *nb_path.path.borrow_mut() = p;
        });
        let nb_draft = nb.clone();
        (ctx.register)(ViewerApi {
            can_edit: true,
            find: Some(find),
            clear_find: Some(clear),
            save: Some(save),
            jump_to_heading: None,
            set_path: Some(set_path),
            goto_line: None,
            disk: Some(DiskApi {
                absorb: None,
                disk: nb.disk.clone(),
                mine: None,
                draft: Some(Rc::new(move || Some(DraftContent::Notebook { notebook: nb_draft.serialize_notebook() }))),
                reload: None,
                can_remount: Rc::new(move || nb_idle.kernel_id.borrow().is_none()),
                save_copy: Rc::new(move |to| Box::pin(nb_copy.clone().save_copy(to))),
            }),
        });
    }

    // Load available kernels & env status (does NOT start a kernel!)
    {
        let me = nb.clone();
        spawn_local(async move { me.load_kernels_and_env().await });
    }

    // Subscribe to `nb-event` and `nb-setup`
    {
        let me = nb.clone();
        spawn_local(async move {
            let me_ev = me.clone();
            if let Ok(sub) = subscribe("nb-event", move |payload| {
                if let Ok(ev) = serde_wasm_bindgen::from_value::<NbEvent>(payload) {
                    me_ev.handle_nb_event(ev);
                }
            })
            .await
            {
                if me.destroyed.get() {
                    sub.remove();
                } else {
                    me.subs.borrow_mut().push(sub);
                }
            }
            let me_s = me.clone();
            if let Ok(sub) = subscribe("nb-setup", move |payload| {
                if let Ok(ev) = serde_wasm_bindgen::from_value::<NbSetupEvent>(payload) {
                    if !ev.line.is_empty() {
                        me_s.setup_log.update(|l| {
                            if !l.is_empty() {
                                l.push('\n');
                            }
                            l.push_str(&ev.line);
                        });
                    }
                    if let Some(err) = ev.error {
                        me_s.setup_error.try_set(Some(err));
                    }
                    if ev.done {
                        me_s.setup_running.try_set(false);
                        if ev.ok {
                            let me_r = me_s.clone();
                            spawn_local(async move { me_r.load_kernels_and_env().await });
                        }
                    }
                }
            })
            .await
            {
                if me.destroyed.get() {
                    sub.remove();
                } else {
                    me.subs.borrow_mut().push(sub);
                }
            }
        });
    }

    // Cleanup on unmount: shutdown kernel & drop preview tokens
    let cleanup = Local::new(nb.clone());
    on_cleanup(move || {
        cleanup.take().destroy();
    });

    let kernel_status = nb.kernel_status;
    let selected_choice_id = nb.selected_choice_id;
    let kernels_sig = nb.kernels;
    let cells_sig = nb.cells;
    let cells_ref = nb.cells_ref;
    let nb_sv: StoredValue<Rc<NbState>, LocalStorage> = StoredValue::new_local(nb.clone());

    let nb_run_all = nb.clone();
    let nb_int = nb.clone();
    let nb_rst = nb.clone();
    let nb_rst_run = nb.clone();
    let nb_clear = nb.clone();
    let nb_add_code = nb.clone();
    let nb_add_md = nb.clone();
    let nb_add_code_b = nb.clone();
    let nb_add_md_b = nb.clone();
    let nb_pick = nb.clone();
    let nb_setup = nb.clone();

    view! {
        <div class="nb-viewer">
            <div class="nb-toolbar">
                <div class="nb-toolbar-group">
                    <button class="nb-btn primary" title="Run all code cells" on:click=move |_| nb_run_all.run_all()>
                        "▶ Run all"
                    </button>
                    <button
                        class="nb-btn"
                        title="Interrupt kernel"
                        disabled=move || !matches!(kernel_status.get().as_str(), "busy" | "starting")
                        on:click=move |_| nb_int.interrupt()
                    >"■ Interrupt"</button>
                    <button class="nb-btn" title="Restart kernel" on:click=move |_| nb_rst.restart(false)>
                        {icon_view("refresh", "")}<span>"Restart"</span>
                    </button>
                    <button class="nb-btn" title="Restart kernel and run all cells" on:click=move |_| nb_rst_run.restart(true)>
                        "Restart & run all"
                    </button>
                    <button class="nb-btn" title="Clear all cell outputs" on:click=move |_| nb_clear.clear_outputs()>
                        "Clear outputs"
                    </button>
                </div>

                <span class="nb-toolbar-sep"></span>

                <div class="nb-toolbar-group">
                    <button class="nb-btn" title="Add code cell" on:click=move |_| {
                        let len = nb_add_code.cells.with_untracked(|l| l.len());
                        nb_add_code.insert_cell(len, "code");
                    }>"+ Code"</button>
                    <button class="nb-btn" title="Add markdown cell" on:click=move |_| {
                        let len = nb_add_md.cells.with_untracked(|l| l.len());
                        nb_add_md.insert_cell(len, "markdown");
                    }>"+ Markdown"</button>
                </div>

                <span class="nb-toolbar-spacer"></span>

                <div class="nb-toolbar-group">
                    <select
                        class="nb-kernel-select"
                        title="Select kernel"
                        prop:value=move || selected_choice_id.get()
                        on:change=move |ev| {
                            let sel: HtmlSelectElement = event_target(&ev);
                            nb_pick.user_pick_kernel(sel.value());
                        }
                    >
                        {move || {
                            let list = kernels_sig.get();
                            if list.is_empty() {
                                vec![view! { <option value="">"No kernel"</option> }.into_any()]
                            } else {
                                list.into_iter().map(|k| {
                                    let label = if k.is_default { format!("{} (default)", k.label) } else { k.label };
                                    view! { <option value=k.id>{label}</option> }.into_any()
                                }).collect()
                            }
                        }}
                    </select>
                    <span class=move || format!("nb-status-pill is-{}", kernel_status.get())
                        title=move || kernel_label(&kernel_status.get()).1>
                        {move || kernel_label(&kernel_status.get()).0}
                    </span>
                </div>
            </div>

            <div class="nb-scroll">
                <SetupCard nb=nb_setup/>

                <div class="nb-cells" node_ref=cells_ref>
                    <For
                        each=move || cells_sig.get()
                        key=|c| c.uid
                        children=move |cell| {
                            let nb_c = nb_sv.get_value();
                            view! { <CellView nb=nb_c cell=cell/> }
                        }
                    />
                    {move || cells_sig.with(|l| l.is_empty()).then(|| view! {
                        <div class="nb-empty-cells">"No cells yet. Add a code or markdown cell below."</div>
                    })}
                    <div class="nb-add-bar">
                        <button class="nb-btn" on:click=move |_| {
                            let len = nb_add_code_b.cells.with_untracked(|l| l.len());
                            nb_add_code_b.insert_cell(len, "code");
                        }>"+ Code"</button>
                        <button class="nb-btn" on:click=move |_| {
                            let len = nb_add_md_b.cells.with_untracked(|l| l.len());
                            nb_add_md_b.insert_cell(len, "markdown");
                        }>"+ Markdown"</button>
                    </div>
                </div>
            </div>
        </div>
    }
}
