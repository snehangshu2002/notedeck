//! Port of `ui/util.js`: notefile URLs, escaping, small path helpers and the icon set.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use leptos::leptos_dom::helpers::{set_timeout_with_handle, TimeoutHandle};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, JsValue};

#[allow(unused_imports)]
pub use crate::dialogs::{
    close_menu, confirm_box, context_menu, modal, prompt_text, toast, Btn, CtxItem, Field, FieldKind, ModalResult,
    ModalSpec,
};

/// Lucide-style icon paths (MIT), generated from `ui/util.js` so both UIs draw the same icons.
pub fn icon_paths(name: &str) -> &'static str {
    match name {
        "folder" => r##"<path d="M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.7-.9L9.6 3.9A2 2 0 0 0 7.9 3H4a2 2 0 0 0-2 2v13c0 1.1.9 2 2 2Z"/>"##,
        "folderOpen" => r##"<path d="m6 14 1.5-2.9A2 2 0 0 1 9.2 10H20a2 2 0 0 1 1.9 2.5l-1.5 6a2 2 0 0 1-1.9 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.7.9l.8 1.2a2 2 0 0 0 1.7.9H18a2 2 0 0 1 2 2v2"/>"##,
        "file" => r##"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/>"##,
        "text" => r##"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M16 13H8M16 17H8M10 9H8"/>"##,
        "code" => r##"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m10 13-2 2 2 2M14 17l2-2-2-2"/>"##,
        "tex" => r##"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M8 12h3M9.5 12v5M12.5 14.5l3 3M15.5 14.5l-3 3"/>"##,
        "md" => r##"<rect x="2" y="5" width="20" height="14" rx="2"/><path d="M6 15V9l2.5 3L11 9v6M15 9v6m0 0-2-2m2 2 2-2"/>"##,
        "pdf" => r##"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M8 17v-4h1.2a1.2 1.2 0 0 1 0 2.4H8M13 13v4h.8a2 2 0 0 0 0-4Z"/>"##,
        "sheet" => r##"<rect x="3" y="3" width="18" height="18" rx="2"/><path d="M3 9h18M3 15h18M9 3v18M15 3v18"/>"##,
        "notebook" => r##"<rect x="4" y="3" width="16" height="18" rx="2"/><path d="M8 7h8M8 11h5M8 15h8M4 8H2M4 12H2M4 16H2"/>"##,
        "slides" => r##"<rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8M12 17v4"/>"##,
        "doc" => r##"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m8 12 1.2 5 1.8-4 1.8 4 1.2-5"/>"##,
        "image" => r##"<rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.1-3.1a2 2 0 0 0-2.8 0L6 21"/>"##,
        "star" => r##"<path d="M12 2l3.1 6.3 6.9 1-5 4.9 1.2 6.8L12 17.8 5.8 21l1.2-6.8-5-4.9 6.9-1Z"/>"##,
        "search" => r##"<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>"##,
        "filePlus" => r##"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4M9 15h6M12 12v6"/>"##,
        "folderPlus" => r##"<path d="M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.7-.9L9.6 3.9A2 2 0 0 0 7.9 3H4a2 2 0 0 0-2 2v13c0 1.1.9 2 2 2ZM12 10v6M9 13h6"/>"##,
        "home" => r##"<path d="m3 9 9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/><path d="M9 22V12h6v10"/>"##,
        "plus" => r##"<path d="M12 5v14M5 12h14"/>"##,
        "settings" => r##"<path d="M12.2 2h-.4a2 2 0 0 0-2 2v.2a2 2 0 0 1-1 1.7l-.4.3a2 2 0 0 1-2 0l-.2-.1a2 2 0 0 0-2.7.7l-.2.4a2 2 0 0 0 .7 2.7l.2.1a2 2 0 0 1 1 1.7v.5a2 2 0 0 1-1 1.8l-.2.1a2 2 0 0 0-.7 2.7l.2.4a2 2 0 0 0 2.7.7l.2-.1a2 2 0 0 1 2 0l.4.3a2 2 0 0 1 1 1.7v.2a2 2 0 0 0 2 2h.4a2 2 0 0 0 2-2v-.2a2 2 0 0 1 1-1.7l.4-.3a2 2 0 0 1 2 0l.2.1a2 2 0 0 0 2.7-.7l.2-.4a2 2 0 0 0-.7-2.7l-.2-.1a2 2 0 0 1-1-1.8v-.4a2 2 0 0 1 1-1.8l.2-.1a2 2 0 0 0 .7-2.7l-.2-.4a2 2 0 0 0-2.7-.7l-.2.1a2 2 0 0 1-2 0l-.4-.3a2 2 0 0 1-1-1.7V4a2 2 0 0 0-2-2Z"/><circle cx="12" cy="12" r="3"/>"##,
        "edit" => r##"<path d="M12 20h9"/><path d="M16.4 3.6a2.1 2.1 0 1 1 3 3L7 19l-4 1 1-4Z"/>"##,
        "eye" => r##"<path d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12Z"/><circle cx="12" cy="12" r="3"/>"##,
        "save" => r##"<path d="M19 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11l5 5v11a2 2 0 0 1-2 2Z"/><path d="M17 21v-8H7v8M7 3v5h8"/>"##,
        "external" => r##"<path d="M15 3h6v6M10 14 21 3M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>"##,
        "more" => r##"<circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/><circle cx="5" cy="12" r="1"/>"##,
        "chevron" => r##"<path d="m9 18 6-6-6-6"/>"##,
        "tag" => r##"<path d="M12.6 2.6A2 2 0 0 0 11.2 2H4a2 2 0 0 0-2 2v7.2a2 2 0 0 0 .6 1.4l8.7 8.7a2.4 2.4 0 0 0 3.4 0l6.6-6.6a2.4 2.4 0 0 0 0-3.4Z"/><circle cx="7.5" cy="7.5" r=".5"/>"##,
        "trash" => r##"<path d="M3 6h18M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>"##,
        "x" => r##"<path d="M18 6 6 18M6 6l12 12"/>"##,
        "refresh" => r##"<path d="M3 12a9 9 0 0 1 9-9 9.8 9.8 0 0 1 6.7 2.7L21 8M21 3v5h-5M21 12a9 9 0 0 1-9 9 9.8 9.8 0 0 1-6.7-2.7L3 16M8 16H3v5"/>"##,
        "import" => r##"<path d="M12 3v12M8 11l4 4 4-4"/><path d="M8 5H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2h-4"/>"##,
        "library" => r##"<path d="m16 6 4 14M12 6v14M8 8v12M4 4v16"/>"##,
        "calendar" => r##"<rect x="3" y="4" width="18" height="18" rx="2"/><path d="M16 2v4M8 2v4M3 10h18"/>"##,
        "comment" => r##"<path d="M21 15a2 2 0 0 1-2 2H8l-5 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2Z"/>"##,
        "clock" => r##"<circle cx="12" cy="12" r="10"/><path d="M12 6v6l4 2"/>"##,
        "zoomIn" => r##"<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3M11 8v6M8 11h6"/>"##,
        "zoomOut" => r##"<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3M8 11h6"/>"##,
        "expand" => r##"<path d="M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7"/>"##,
        "bold" => r##"<path d="M6 12h9a4 4 0 0 1 0 8H6V4h8a4 4 0 0 1 0 8"/>"##,
        "italic" => r##"<path d="M19 4h-9M14 20H5M15 4 9 20"/>"##,
        "heading" => r##"<path d="M6 12h12M6 20V4M18 20V4"/>"##,
        "link" => r##"<path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7"/><path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7"/>"##,
        "list" => r##"<path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/>"##,
        "check" => r##"<rect x="3" y="3" width="18" height="18" rx="2"/><path d="m9 12 2 2 4-4"/>"##,
        "tick" => r##"<path d="M20 6 9 17l-5-5"/>"##,
        "quote" => r##"<path d="M3 21c3 0 7-1 7-8V5c0-1.3-.8-2-2-2H4c-1.3 0-2 .8-2 2v6c0 1.2.8 2 2 2h3c0 4-3 6-4 6Zm12 0c3 0 7-1 7-8V5c0-1.3-.8-2-2-2h-4c-1.3 0-2 .8-2 2v6c0 1.2.8 2 2 2h3c0 4-3 6-4 6Z"/>"##,
        "split" => r##"<rect x="3" y="3" width="18" height="18" rx="2"/><path d="M12 3v18"/>"##,
        "arrowLeft" => r##"<path d="m12 19-7-7 7-7"/><path d="M19 12H5"/>"##,
        "arrowRight" => r##"<path d="M5 12h14"/><path d="m12 5 7 7-7 7"/>"##,
        "gitBranch" => r##"<circle cx="6" cy="5" r="2.2"/><circle cx="6" cy="19" r="2.2"/><circle cx="18" cy="7" r="2.2"/><path d="M6 7.2v9.6M18 9.2v1.3a3 3 0 0 1-3 3H9a3 3 0 0 0-3 3"/>"##,
        "sliders" => r##"<path d="M4 6h10M18 6h2M4 12h4M12 12h8M4 18h12M20 18h0"/><circle cx="16" cy="6" r="2"/><circle cx="10" cy="12" r="2"/><circle cx="18" cy="18" r="2"/>"##,
        "server" => r##"<rect x="2" y="3" width="20" height="8" rx="2"/><rect x="2" y="13" width="20" height="8" rx="2"/><path d="M6 7h.01M6 17h.01"/>"##,
        "git" => r##"<circle cx="6" cy="6" r="2.5"/><circle cx="6" cy="18" r="2.5"/><circle cx="18" cy="9" r="2.5"/><path d="M6 8.5v7M18 11.5c0 3-3 4-9.5 5"/>"##,
        "panelLeft" => r##"<rect x="3" y="3" width="18" height="18" rx="2"/><path d="M9 3v18"/>"##,
        "panelRight" => r##"<rect x="3" y="3" width="18" height="18" rx="2"/><path d="M15 3v18"/>"##,
        "note" => r##"<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8Z"/><path d="M14 2v6h6"/><path d="M8 13h8M8 17h5"/>"##,
        "outline" => r##"<path d="M3 6h18M7 12h14M7 18h10"/>"##,
        "chevronUp" => r##"<path d="m18 15-6-6-6 6"/>"##,
        "chevronDown" => r##"<path d="m6 9 6 6 6-6"/>"##,
        "sync" => r##"<path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16"/><path d="M16 16h5v5"/>"##,
        "sortAsc" => r##"<path d="m18 15-6-6-6 6"/>"##,
        "sortDesc" => r##"<path d="m6 9 6 6 6-6"/>"##,
        "download" => r##"<path d="M12 3v12M7 10l5 5 5-5"/><path d="M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"/>"##,
        "sparkle" => r##"<path d="m12 3 2.2 6.8L21 12l-6.8 2.2L12 21l-2.2-6.8L3 12l6.8-2.2Z"/>"##,
        "plug" => r##"<path d="M12 22v-5M9 8V2M15 8V2M18 8v5a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V8Z"/>"##,
        // sidebar, dialogs and git panel
        "palette" => r##"<path d="M12 2a10 10 0 0 0 0 20 1.7 1.7 0 0 0 1.7-1.7c0-.4-.2-.8-.4-1.1a1.7 1.7 0 0 1 1.3-2.8h2A5.4 5.4 0 0 0 22 11c0-5-4.5-9-10-9Z"/><circle cx="13.5" cy="6.5" r=".5"/><circle cx="17.5" cy="10.5" r=".5"/><circle cx="8.5" cy="7.5" r=".5"/><circle cx="6.5" cy="12.5" r=".5"/>"##,
        "keyboard" => r##"<rect x="2" y="5" width="20" height="14" rx="2"/><path d="M6 9h.01M10 9h.01M14 9h.01M18 9h.01M6 12.5h.01M10 12.5h.01M14 12.5h.01M18 12.5h.01M8 16h8"/>"##,
        "history" => r##"<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5M12 7v5l4 2"/>"##,
        "book" => r##"<path d="M12 7v14"/><path d="M3 18a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h5a4 4 0 0 1 4 4 4 4 0 0 1 4-4h5a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1h-6a3 3 0 0 0-3 3 3 3 0 0 0-3-3Z"/>"##,
        "users" => r##"<path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M22 21v-2a4 4 0 0 0-3-3.87M16 3.13a4 4 0 0 1 0 7.75"/>"##,
        "info" => r##"<circle cx="12" cy="12" r="10"/><path d="M12 16v-4M12 8h.01"/>"##,
        "minus" => r##"<path d="M5 12h14"/>"##,
        "filter" => r##"<path d="M3 6h18M7 12h10M10 18h4"/>"##,
        "collapseAll" => r##"<path d="m7 20 5-5 5 5M7 4l5 5 5-5"/>"##,
        "undo" => r##"<path d="M9 14 4 9l5-5"/><path d="M4 9h11a5 5 0 0 1 0 10h-4"/>"##,
        "copy" => r##"<rect x="9" y="9" width="12" height="12" rx="2"/><path d="M5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1"/>"##,
        "width" => r##"<path d="M3 12h18M7 8l-4 4 4 4M17 8l4 4-4 4"/>"##,
        "alert" => r##"<path d="m21.7 18-8-14a2 2 0 0 0-3.4 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.7-3Z"/><path d="M12 9v4M12 17h.01"/>"##,
        "gear" => r##"<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1Z"/>"##,
        "moon" => r##"<path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79Z"/>"##,
        "sun" => r##"<circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41"/>"##,
        _ => icon_paths("file"),
    }
}

/// `<svg class="ic …">` markup for an icon, as `util.js::icon` builds it.
pub fn icon(name: &str, cls: &str) -> String {
    format!(
        r#"<svg class="ic {cls}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{}</svg>"#,
        icon_paths(name)
    )
}

/// Icon for a file kind (`library::kind_of`, or "folder").
pub fn kind_icon(kind: &str, open: bool) -> String {
    let name = match kind {
        "folder" if open => "folderOpen",
        "folder" => "folder",
        "html" => "code",
        "markdown" => "md",
        "pdf" => "pdf",
        "latex" => "tex",
        "docx" | "office" => "doc",
        "sheet" => "sheet",
        "notebook" => "notebook",
        "canvas" => "palette",
        "pptx" => "slides",
        "image" => "image",
        "text" => "text",
        _ => "file",
    };
    icon(name, &format!("k-{kind}"))
}

fn is_windows() -> bool {
    web_sys::window()
        .and_then(|w| w.navigator().user_agent().ok())
        .is_some_and(|ua| ua.contains("Windows"))
}

pub fn is_mac() -> bool {
    web_sys::window()
        .and_then(|w| w.navigator().user_agent().ok())
        .is_some_and(|ua| ua.contains("Macintosh"))
}

/// Base URL of the notefile protocol (same rule as `util.js` and `protocol::NOTEFILE_BASE`).
pub fn notefile_base() -> &'static str {
    if is_windows() { "http://notefile.localhost/" } else { "notefile://localhost/" }
}

/// URL of a library file served by the notefile protocol.
pub fn file_url(root: u32, path: &str, query: &str) -> String {
    let enc: Vec<String> = path.split('/').map(|s| String::from(js_sys::encode_uri_component(s))).collect();
    let q = if query.is_empty() { String::new() } else { format!("?{query}") };
    format!("{}{root}/{}{q}", notefile_base(), enc.join("/"))
}

/// HTML-escape like `util.js::esc`.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

/// A path as it is shown. Windows gives canonical paths a `\\?\` prefix (same rules as
/// `without_verbatim` in the backend). Only for showing: the backend gets the path as it is.
pub fn shown_path(path: &str) -> String {
    let Some(rest) = path.strip_prefix(r"\\?\") else { return path.to_string() };
    match rest.strip_prefix(r"UNC\") {
        Some(share) => format!(r"\\{share}"),
        None if rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
        None => path.to_string(),
    }
}

pub fn base_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// Split a file name into `(stem, ext_with_dot)` when it ends with `.md` or `.markdown`
/// (case-insensitive) and has a non-empty stem (so a file literally named `.md` keeps its name).
pub fn split_md_ext(name: &str) -> Option<(&str, &str)> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown") {
        Some((stem, &name[stem.len()..]))
    } else {
        None
    }
}

/// Strip a trailing `.md` or `.markdown` extension (case-insensitive) from a file name or
/// path's leaf segment for display ONLY. Keeps all other extensions (`.pdf`, `.tex`, `.xlsx`,
/// `.ipynb`, `.html`, `.txt`, …), bare `.md`/`.markdown` names, and parent folders intact.
pub fn display_name(name_or_path: &str) -> &str {
    let leaf = base_name(name_or_path);
    split_md_ext(leaf).map_or(leaf, |(stem, _)| stem)
}

/// Like `display_name`, but never strips `.md`/`.markdown` from folder names.
pub fn entry_display_name(name_or_path: &str, is_dir: bool) -> &str {
    if is_dir { base_name(name_or_path) } else { display_name(name_or_path) }
}

pub fn parent_path(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(d, _)| d)
}

pub fn ext_of(p: &str) -> String {
    base_name(p).rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// `localStorage` get/set (shared keys with the JS UI, e.g. "expanded").
pub fn storage_get(k: &str) -> Option<String> {
    web_sys::window()?.local_storage().ok()??.get_item(k).ok()?
}

pub fn storage_set(k: &str, v: &str) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(k, v);
    }
}

// ---------------------------------------------------------------- DOM + JS helpers

pub fn document() -> web_sys::Document {
    web_sys::window().and_then(|w| w.document()).expect("document")
}

pub fn by_id(id: &str) -> Option<web_sys::Element> {
    document().get_element_by_id(id)
}

/// `selector` against the whole document.
pub fn query(selector: &str) -> Option<web_sys::Element> {
    document().query_selector(selector).ok().flatten()
}

/// Call `obj[method](...args)` through Reflect (for JS APIs web-sys has no binding for).
pub fn js_call(obj: &JsValue, method: &str, args: &[JsValue]) -> Option<JsValue> {
    let f = js_sys::Reflect::get(obj, &JsValue::from_str(method)).ok()?;
    let f: js_sys::Function = f.dyn_into().ok()?;
    let arr = js_sys::Array::new();
    for a in args {
        arr.push(a);
    }
    f.apply(obj, &arr).ok()
}

pub fn js_obj(pairs: &[(&str, &str)]) -> JsValue {
    let o = js_sys::Object::new();
    for (k, v) in pairs {
        let _ = js_sys::Reflect::set(&o, &JsValue::from_str(k), &JsValue::from_str(v));
    }
    o.into()
}

/// `Date#toLocaleTimeString([], {hour:"2-digit", minute:"2-digit"})`.
pub fn time_hm() -> String {
    let d = js_sys::Date::new_0();
    js_call(&d, "toLocaleTimeString", &[js_sys::Array::new().into(), js_obj(&[("hour", "2-digit"), ("minute", "2-digit")])])
        .and_then(|v| v.as_string())
        .unwrap_or_default()
}

/// `n.toLocaleString()`.
pub fn locale_num(n: usize) -> String {
    js_call(&JsValue::from_f64(n as f64), "toLocaleString", &[]).and_then(|v| v.as_string()).unwrap_or_else(|| n.to_string())
}

/// Sizes as `util.js::fmtSize`.
pub fn fmt_size(n: u64) -> String {
    if n == 0 {
        return "\u{2014}".into();
    }
    let u = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < u.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{} {}", v as u64, u[i]) } else { format!("{v:.1} {}", u[i]) }
}

/// Dates as `util.js::fmtDate`: today shows the time, other days the date.
pub fn fmt_date(secs: i64) -> String {
    if secs == 0 {
        return "\u{2014}".into();
    }
    let d = js_sys::Date::new(&JsValue::from_f64(secs as f64 * 1000.0));
    let today = js_sys::Date::new_0();
    let ds = |x: &js_sys::Date| js_call(x, "toDateString", &[]).and_then(|v| v.as_string()).unwrap_or_default();
    if ds(&d) == ds(&today) {
        js_call(&d, "toLocaleTimeString", &[js_sys::Array::new().into(), js_obj(&[("hour", "2-digit"), ("minute", "2-digit")])])
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    } else {
        js_call(
            &d,
            "toLocaleDateString",
            &[js_sys::Array::new().into(), js_obj(&[("year", "numeric"), ("month", "short"), ("day", "numeric")])],
        )
        .and_then(|v| v.as_string())
        .unwrap_or_default()
    }
}

/// A date in a sentence, always with its day: "today at 06:47", "yesterday at 18:02", "3 Dec 2026".
pub fn fmt_when(secs: i64) -> String {
    let day = |x: &js_sys::Date| js_call(x, "toDateString", &[]).and_then(|v| v.as_string()).unwrap_or_default();
    let d = js_sys::Date::new(&JsValue::from_f64(secs as f64 * 1000.0));
    let yesterday = js_sys::Date::new_0();
    yesterday.set_date(yesterday.get_date().wrapping_sub(1));
    let word = if day(&d) == day(&js_sys::Date::new_0()) {
        "today"
    } else if day(&d) == day(&yesterday) {
        "yesterday"
    } else {
        return fmt_date(secs);
    };
    let time = js_call(&d, "toLocaleTimeString", &[js_sys::Array::new().into(), js_obj(&[("hour", "2-digit"), ("minute", "2-digit")])])
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    format!("{word} at {time}")
}

/// Display name of a file kind (`KIND_LABEL` in app.js).
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "folder" => "Folder",
        "html" => "HTML",
        "markdown" => "Markdown",
        "latex" => "LaTeX",
        "pdf" => "PDF",
        "docx" => "Word",
        "sheet" => "Spreadsheet",
        "notebook" => "Notebook",
        "canvas" => "Canvas",
        "pptx" => "PowerPoint",
        "office" => "Document",
        "image" => "Image",
        "text" => "Text",
        _ => "File",
    }
}

/// `a.localeCompare(b, undefined, {numeric: true, sensitivity: "base"})`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let opts = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&opts, &"numeric".into(), &JsValue::TRUE);
    let _ = js_sys::Reflect::set(&opts, &"sensitivity".into(), &"base".into());
    let r = js_sys::JsString::from(a).locale_compare(b, &js_sys::Array::new(), &opts);
    r.cmp(&0)
}

/// Copy to the clipboard. False when that isn't possible.
pub async fn write_clipboard(text: &str) -> bool {
    let write = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w.navigator(), &"clipboard".into()).ok())
        .and_then(|cb| js_call(&cb, "writeText", &[text.into()]))
        .and_then(|p| p.dyn_into::<js_sys::Promise>().ok());
    match write {
        Some(p) => wasm_bindgen_futures::JsFuture::from(p).await.is_ok(),
        None => false,
    }
}

/// Copy to the clipboard and tell the user how it went.
pub fn copy_text(text: impl Into<String>, done: impl Into<String>) {
    let (text, done) = (text.into(), done.into());
    spawn(async move {
        if write_clipboard(&text).await {
            toast(done, "info");
        } else {
            toast("The clipboard is not available", "error");
        }
    });
}

/// `setTimeout` with a cancel handle.
pub fn timeout(ms: u64, f: impl FnOnce() + 'static) -> Option<TimeoutHandle> {
    set_timeout_with_handle(f, Duration::from_millis(ms)).ok()
}

/// Restartable single timer (`clearTimeout` + `setTimeout`), stored in a signal-free cell.
#[derive(Clone, Default)]
pub struct Timer(Rc<RefCell<Option<TimeoutHandle>>>);

impl Timer {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn clear(&self) {
        if let Some(h) = self.0.borrow_mut().take() {
            h.clear();
        }
    }
    pub fn set(&self, ms: u64, f: impl FnOnce() + 'static) {
        self.clear();
        let slot = self.0.clone();
        *self.0.borrow_mut() = timeout(ms, move || {
            slot.borrow_mut().take();
            f();
        });
    }
}

/// A one-shot channel for awaiting UI results (modal dialogs) without extra crates.
pub struct Sender<T>(Rc<RefCell<OneShot<T>>>);
pub struct Receiver<T>(Rc<RefCell<OneShot<T>>>);
struct OneShot<T> {
    value: Option<T>,
    waker: Option<Waker>,
}

pub fn oneshot<T>() -> (Sender<T>, Receiver<T>) {
    let s = Rc::new(RefCell::new(OneShot { value: None, waker: None }));
    (Sender(s.clone()), Receiver(s))
}

impl<T> Sender<T> {
    pub fn send(self, v: T) {
        let w = {
            let mut s = self.0.borrow_mut();
            s.value = Some(v);
            s.waker.take()
        };
        if let Some(w) = w {
            w.wake();
        }
    }
}

impl<T> Future for Receiver<T> {
    type Output = T;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let mut s = self.0.borrow_mut();
        match s.value.take() {
            Some(v) => Poll::Ready(v),
            None => {
                s.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

// ---------------------------------------------------------------- icon views

/// An `<svg class="ic …">` element (same markup as `util.js::icon`), as a real SVG node.
pub fn icon_view(name: &str, cls: &str) -> impl IntoView {
    view! {
        <svg class=format!("ic {cls}") viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" inner_html=icon_paths(name)></svg>
    }
}

/// `kindIcon(kind, open)` as a view; `open` is read reactively for folders.
pub fn kind_icon_view(kind: String, open: impl Fn() -> bool + Send + Sync + 'static) -> impl IntoView {
    move || {
        let k = kind.clone();
        let name = icon_name_for_kind(&k, open());
        icon_view(name, &format!("k-{k}"))
    }
}

fn icon_name_for_kind(kind: &str, open: bool) -> &'static str {
    match kind {
        "folder" if open => "folderOpen",
        "folder" => "folder",
        "html" => "code",
        "markdown" => "md",
        "pdf" => "pdf",
        "latex" => "tex",
        "docx" | "office" => "doc",
        "sheet" => "sheet",
        "notebook" => "notebook",
        "canvas" => "palette",
        "pptx" => "slides",
        "image" => "image",
        "text" => "text",
        _ => "file",
    }
}

pub fn kind_icon_static(kind: &str) -> impl IntoView {
    icon_view(icon_name_for_kind(kind, false), &format!("k-{kind}"))
}

pub fn request_frame(f: impl FnOnce() + 'static) {
    leptos::leptos_dom::helpers::request_animation_frame(f);
}

/// Wait `ms` milliseconds.
pub async fn sleep(ms: u64) {
    let (tx, rx) = oneshot::<()>();
    if timeout(ms, move || tx.send(())).is_none() {
        return;
    }
    rx.await
}

/// Run a future on the page's event loop.
pub fn spawn(f: impl Future<Output = ()> + 'static) {
    leptos::task::spawn_local(f);
}

/// Show an error from a backend call as a toast.
pub fn toast_err(e: impl std::fmt::Display) {
    toast(e.to_string(), "error");
}

// ---------------------------------------------------------------- events

/// A DOM listener that can be removed again (the closure is dropped after removal).
pub struct Listener {
    target: web_sys::EventTarget,
    name: &'static str,
    cb: Closure<dyn FnMut(web_sys::Event)>,
}

pub fn add_listener(target: &web_sys::EventTarget, name: &'static str, f: impl FnMut(web_sys::Event) + 'static) -> Listener {
    let cb = Closure::<dyn FnMut(web_sys::Event)>::new(f);
    let _ = target.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
    Listener { target: target.clone(), name, cb }
}

impl Listener {
    pub fn remove(self) {
        let _ = self.target.remove_event_listener_with_callback(self.name, self.cb.as_ref().unchecked_ref());
        // Dropping a closure while it runs is an error: do it on the next tick.
        timeout(0, move || drop(self.cb));
    }
}

/// `matchMedia("(prefers-color-scheme: dark)")` change listener (lives for the whole session).
pub fn on_media_change(f: impl Fn() + 'static) {
    if let Some(m) = web_sys::window().and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten()) {
        let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| f());
        let _ = m.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

/// Set a CSS custom property on `<html>`.
pub fn set_root_var(name: &str, value: &str) {
    if let Some(el) = document().document_element().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = el.style().set_property(name, value);
    }
}

pub fn body_class(name: &str, on: bool) {
    if let Some(b) = document().body() {
        let _ = if on { b.class_list().add_1(name) } else { b.class_list().remove_1(name) };
    }
}

/// The nearest ancestor (or self) of an event's target matching `selector`.
pub fn closest(ev: &web_sys::Event, selector: &str) -> Option<web_sys::Element> {
    ev.target()?.dyn_into::<web_sys::Element>().ok()?.closest(selector).ok().flatten()
}

pub fn attr(el: &web_sys::Element, name: &str) -> String {
    el.get_attribute(name).unwrap_or_default()
}

pub fn scroll_nearest(el: &web_sys::Element) {
    let o = web_sys::ScrollIntoViewOptions::new();
    o.set_block(web_sys::ScrollLogicalPosition::Nearest);
    o.set_inline(web_sys::ScrollLogicalPosition::Nearest);
    el.scroll_into_view_with_scroll_into_view_options(&o);
}

#[cfg(test)]
mod tests {
    use super::{display_name, entry_display_name, split_md_ext};

    #[test]
    fn display_name_strips_only_trailing_md_or_markdown() {
        assert_eq!(display_name("note.md"), "note");
        assert_eq!(display_name("note.MD"), "note");
        assert_eq!(display_name("note.Md"), "note");
        assert_eq!(display_name("note.markdown"), "note");
        assert_eq!(display_name("note.MARKDOWN"), "note");
        assert_eq!(display_name("folder/sub/note.md"), "note");
        assert_eq!(display_name("docs.md/note.md"), "note");
        assert_eq!(display_name("docs.md/readme.txt"), "readme.txt");
        assert_eq!(display_name("docs.md/sub"), "sub");
        assert_eq!(display_name("v1.2.md"), "v1.2");
        assert_eq!(display_name("notes.txt.md"), "notes.txt");
        assert_eq!(display_name("notes.md.txt"), "notes.md.txt");
        assert_eq!(display_name(".md"), ".md");
        assert_eq!(display_name(".markdown"), ".markdown");
        assert_eq!(display_name("folder/.md"), ".md");
        assert_eq!(display_name(""), "");
        for other in ["paper.pdf", "main.tex", "sheet.xlsx", "nb.ipynb", "page.html", "plain.txt", "Makefile"] {
            assert_eq!(display_name(other), other);
        }
    }

    #[test]
    fn entry_display_name_preserves_folder_names() {
        assert_eq!(entry_display_name("docs.md", true), "docs.md");
        assert_eq!(entry_display_name("a/docs.md", true), "docs.md");
        assert_eq!(entry_display_name("docs.md", false), "docs");
        assert_eq!(entry_display_name("a/docs.markdown", false), "docs");
    }

    #[test]
    fn split_md_ext_preserves_original_casing() {
        assert_eq!(split_md_ext("Notes.MD"), Some(("Notes", ".MD")));
        assert_eq!(split_md_ext("Notes.Markdown"), Some(("Notes", ".Markdown")));
        assert_eq!(split_md_ext(".md"), None);
        assert_eq!(split_md_ext("paper.pdf"), None);
    }
}
