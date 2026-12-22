//! Pasting a picture on Linux. WebKitGTK gives the page an empty paste event when the clipboard
//! holds a picture, so the backend reads it, and the paste is sent again with the picture in it.
//! The editors then handle it like any other pasted picture.

use wasm_bindgen::{JsCast, JsValue};

use crate::state::{Current, Store};
use crate::tauri::{invoke_bytes, NoArgs};
use crate::util::{spawn, toast_err};
use leptos::prelude::GetUntracked;

/// The field that takes pictures, if `target` is in one: a Markdown editor or the companion note.
fn picture_field(store: Store, target: &web_sys::Element) -> Option<web_sys::Element> {
    if let Some(note) = target.closest("#notes-editor").ok().flatten() {
        return Some(note);
    }
    let markdown = matches!(store.current.get_untracked(), Some(Current::Entry { kind, .. }) if kind == "markdown");
    target.closest(".cm-content").ok().flatten().filter(|_| markdown)
}

fn is_empty(data: &web_sys::DataTransfer) -> bool {
    let no_text = |kind: &str| data.get_data(kind).map_or(true, |t| t.is_empty());
    data.files().is_none_or(|f| f.length() == 0) && no_text("text/plain") && no_text("text/uri-list")
}

/// A paste event with `png` as a file in it.
fn paste_event(png: &js_sys::Uint8Array) -> Result<web_sys::ClipboardEvent, JsValue> {
    let options = web_sys::FilePropertyBag::new();
    options.set_type("image/png");
    let parts = js_sys::Array::of1(png);
    let file = web_sys::File::new_with_u8_array_sequence_and_options(&parts, "image.png", &options)?;
    let data = web_sys::DataTransfer::new()?;
    data.items().add_with_file(&file)?;
    let init = web_sys::ClipboardEventInit::new();
    init.set_bubbles(true);
    init.set_cancelable(true);
    init.set_clipboard_data(Some(&data));
    web_sys::ClipboardEvent::new_with_event_init_dict("paste", &init)
}

/// Call once per window.
pub fn install(store: Store) {
    let on_paste = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::ClipboardEvent)>::new(move |e: web_sys::ClipboardEvent| {
        // The event sent below is not trusted, so it does not come back here.
        if !e.is_trusted() || !e.clipboard_data().is_some_and(|d| is_empty(&d)) {
            return;
        }
        let target = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
        let Some(field) = target.and_then(|t| picture_field(store, &t)) else { return };
        e.prevent_default();
        e.stop_propagation();
        spawn(async move {
            match invoke_bytes("clipboard_image", &NoArgs {}).await {
                Ok(png) if png.length() > 0 => match paste_event(&png) {
                    Ok(event) => {
                        let _ = field.dispatch_event(&event);
                    }
                    Err(_) => toast_err("Cannot paste the picture"),
                },
                Ok(_) => {}
                Err(e) => toast_err(format!("Cannot read the picture from the clipboard: {e}")),
            }
        });
    });
    if let Some(w) = web_sys::window() {
        let _ = w.add_event_listener_with_callback_and_bool("paste", on_paste.as_ref().unchecked_ref(), true);
    }
    on_paste.forget();
}
