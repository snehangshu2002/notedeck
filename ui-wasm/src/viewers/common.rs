//! Helpers shared by viewers (OWNER: coordinator; viewer agents use, don't edit).
//! Ports of viewers.js `frame`, `createDomFinder`, `createTextareaFinder`, preview URLs.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde::Serialize;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlIFrameElement, Node};

use super::FindCount;
use crate::tauri::invoke_bytes;
use crate::util::notefile_base;

/// Sandbox of note preview frames: scripts yes, same-origin no (notes can't reach Tauri IPC).
pub const SANDBOX: &str = "allow-scripts allow-popups allow-forms allow-modals allow-downloads";

/// Find-highlight CSS injected into preview documents.
pub const IFRAME_BRIDGE_STYLE: &str = "\nmark.nd-find-hit { background: rgba(250, 204, 21, 0.38); color: inherit; border-radius: 2px; padding: 0 1px; }\nmark.nd-find-hit.nd-find-active { background: #f59e0b; color: #111; }\n";

thread_local! {
    static FRAME_SEQ: Cell<u64> = const { Cell::new(0) };
}

/// Fresh preview token, unique across windows: the backend keeps one store for all of them.
pub fn next_token() -> String {
    FRAME_SEQ.with(|s| {
        s.set(s.get() + 1);
        match crate::tauri::window_target() {
            Some(w) => format!("nd-{}-{}", w.label, s.get()),
            None => format!("nd-{}", s.get()),
        }
    })
}

/// URL of HTML staged with `set_preview` (protocol.rs `/__preview/<token>`).
pub fn preview_url(token: &str, version: u64) -> String {
    format!("{}__preview/{}?v={version}", notefile_base(), String::from(js_sys::encode_uri_component(token)))
}

/// Frame bridge as served by the notefile protocol (for documents staged in Rust).
pub fn note_bridge_url() -> String {
    format!("{}__nd/frame-bridge.js", notefile_base())
}

/// URL of the folder holding `path`, with a trailing slash (for `<base href>`).
pub fn dir_url(root: u32, path: &str) -> String {
    let dir = crate::util::parent_path(path);
    let u = crate::util::file_url(root, dir, "");
    if u.ends_with('/') { u } else { format!("{u}/") }
}

/// A sandboxed preview `<iframe class="note-frame">` (viewers.js `frame`).
pub fn frame(src: Option<&str>, srcdoc: Option<&str>) -> HtmlIFrameElement {
    let doc = web_sys::window().and_then(|w| w.document()).expect("document");
    let f: HtmlIFrameElement = doc.create_element("iframe").expect("iframe").unchecked_into();
    f.set_class_name("note-frame");
    let _ = f.set_attribute("sandbox", SANDBOX);
    match (srcdoc, src) {
        (Some(d), _) => f.set_srcdoc(d),
        (None, Some(s)) => f.set_src(s),
        _ => {}
    }
    f
}

/// Replace the contents of a viewer with a short message: an empty file or a failure.
pub fn show_message(host: &Element, icon_name: &str, title: &str, text: &str) {
    use crate::util::{esc, icon};
    let role = if icon_name == "alert" { "alert" } else { "status" };
    host.set_inner_html(&format!(
        r#"<div class="empty-state viewer-msg" role="{role}"><div class="big-icon">{}</div><h2>{}</h2><p class="muted">{}</p></div>"#,
        icon(icon_name, ""),
        esc(title),
        esc(text)
    ));
}

/// The file could not be opened.
pub fn show_load_error(host: &Element, error: &str) {
    show_message(host, "alert", "This file could not be opened", error);
}

#[derive(Serialize)]
struct PathArgs<'a> {
    root: u32,
    path: &'a str,
}

/// `read_bytes` (raw file contents).
pub async fn read_bytes(root: u32, path: &str) -> Result<js_sys::Uint8Array, String> {
    invoke_bytes("read_bytes", &PathArgs { root, path }).await
}

// ------------------------------------------------------------------ DOM finder

/// Find-in-page over a DOM subtree by wrapping matches in `<mark class="nd-find-hit">`
/// (viewers.js `createDomFinder`). Skips SCRIPT/STYLE/INPUT/TEXTAREA text.
#[derive(Clone)]
pub struct DomFinder {
    root: Rc<dyn Fn() -> Option<Element>>,
    inner: Rc<RefCell<FinderState>>,
}

#[derive(Default)]
struct FinderState {
    last: String,
    hits: Vec<Element>,
    active: Option<usize>,
}

impl DomFinder {
    pub fn new(root: impl Fn() -> Option<Element> + 'static) -> Self {
        DomFinder { root: Rc::new(root), inner: Rc::new(RefCell::new(FinderState::default())) }
    }

    fn count(&self) -> FindCount {
        let s = self.inner.borrow();
        FindCount { current: if s.hits.is_empty() { 0 } else { s.active.map_or(0, |a| a + 1) }, total: s.hits.len() }
    }

    pub fn clear(&self) -> FindCount {
        {
            let mut s = self.inner.borrow_mut();
            s.last.clear();
            let doc = web_sys::window().and_then(|w| w.document());
            for m in s.hits.drain(..) {
                if let (Some(parent), Some(doc)) = (m.parent_node(), doc.as_ref()) {
                    let t = doc.create_text_node(&m.text_content().unwrap_or_default());
                    let _ = parent.replace_child(&t, &m);
                }
            }
            s.active = None;
        }
        if let Some(r) = (self.root)() {
            r.normalize();
        }
        self.count()
    }

    fn set_active(&self, idx: isize) {
        let mut s = self.inner.borrow_mut();
        let n = s.hits.len() as isize;
        if n == 0 {
            s.active = None;
            return;
        }
        if let Some(a) = s.active {
            let _ = s.hits[a].class_list().remove_1("nd-find-active");
        }
        let i = ((idx % n) + n) % n;
        s.active = Some(i as usize);
        let el = &s.hits[i as usize];
        let _ = el.class_list().add_1("nd-find-active");
        let opts = web_sys::ScrollIntoViewOptions::new();
        opts.set_behavior(web_sys::ScrollBehavior::Smooth);
        opts.set_block(web_sys::ScrollLogicalPosition::Center);
        el.scroll_into_view_with_scroll_into_view_options(&opts);
    }

    pub fn find(&self, query: &str, forward: bool, again: bool) -> FindCount {
        if query.is_empty() {
            return self.clear();
        }
        let repeat = {
            let s = self.inner.borrow();
            again && s.last == query && !s.hits.is_empty()
        };
        if repeat {
            let a = self.inner.borrow().active.map_or(0, |a| a as isize);
            self.set_active(a + if forward { 1 } else { -1 });
            return self.count();
        }
        self.clear();
        self.inner.borrow_mut().last = query.to_string();
        let Some(root) = (self.root)() else { return self.count() };
        let ql = query.to_lowercase();
        let mut texts = Vec::new();
        collect_text_nodes(&root, &ql, &mut texts);
        let doc = web_sys::window().and_then(|w| w.document()).expect("document");
        let mut hits = Vec::new();
        for tn in texts {
            let txt = tn.node_value().unwrap_or_default();
            let low = txt.to_lowercase();
            // Lower-casing can change byte lengths; fall back to char-safe indices only when equal.
            if low.len() != txt.len() {
                continue;
            }
            let frag = doc.create_document_fragment();
            let mut last = 0;
            let mut from = 0;
            while let Some(pos) = low[from..].find(&ql).map(|p| p + from) {
                if pos > last {
                    let _ = frag.append_child(&doc.create_text_node(&txt[last..pos]));
                }
                let mk = doc.create_element("mark").expect("mark");
                mk.set_class_name("nd-find-hit");
                mk.set_text_content(Some(&txt[pos..pos + ql.len()]));
                let _ = frag.append_child(&mk);
                hits.push(mk);
                last = pos + ql.len();
                from = last;
            }
            if last == 0 {
                continue;
            }
            if last < txt.len() {
                let _ = frag.append_child(&doc.create_text_node(&txt[last..]));
            }
            if let Some(p) = tn.parent_node() {
                let _ = p.replace_child(&frag, &tn);
            }
        }
        let n = hits.len();
        self.inner.borrow_mut().hits = hits;
        if n > 0 {
            self.set_active(if forward { 0 } else { n as isize - 1 });
        }
        self.count()
    }
}

fn collect_text_nodes(node: &Node, ql: &str, out: &mut Vec<Node>) {
    let kids = node.child_nodes();
    for i in 0..kids.length() {
        let Some(k) = kids.item(i) else { continue };
        match k.node_type() {
            Node::TEXT_NODE => {
                if k.node_value().is_some_and(|v| v.to_lowercase().contains(ql)) {
                    out.push(k);
                }
            }
            Node::ELEMENT_NODE => {
                let tag = k.unchecked_ref::<Element>().tag_name();
                if !matches!(tag.as_str(), "SCRIPT" | "STYLE" | "INPUT" | "TEXTAREA") {
                    collect_text_nodes(&k, ql, out);
                }
            }
            _ => {}
        }
    }
}
