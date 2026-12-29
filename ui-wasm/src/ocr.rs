//! "Recognize text" for scanned PDFs: the bar above the PDF viewer. pdf.js draws each page, the
//! backend reads it (`src-tauri/src/ocr.rs`), and the words go back under the page for selecting
//! and finding. Nothing is recognized without a click.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::ocr::{OcrPage, OcrStatus};
use wasm_bindgen::prelude::*;

use crate::viewers::pdf::PdfHandle;

/// Pages looked at for missing text when a PDF opens; the others when they are read.
const FIRST_LOOK: u32 = 20;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["__TAURI__", "core"], js_name = invoke, catch)]
    async fn invoke_body(cmd: &str, body: &js_sys::Uint8Array, options: &JsValue) -> Result<JsValue, JsValue>;
}

async fn status(root: u32, path: &str, start: bool) -> Result<OcrStatus, String> {
    crate::tauri::invoke("ocr_status", &serde_json::json!({ "root": root, "path": path, "start": start })).await
}

async fn send_page(root: u32, path: &str, page: u32, lang: &str, version: &str, png: &js_sys::Uint8Array) -> Result<OcrPage, String> {
    let encode = |s: &str| String::from(js_sys::encode_uri_component(s));
    let headers = serde_json::json!({
        "root": root.to_string(), "path": encode(path), "page": page.to_string(), "lang": encode(lang), "version": version,
    });
    let opts = serde::Serialize::serialize(&serde_json::json!({ "headers": headers }), &serde_wasm_bindgen::Serializer::json_compatible())
        .map_err(|e| e.to_string())?;
    let v = invoke_body("ocr_page", png, &opts).await.map_err(|e| e.as_string().unwrap_or_else(|| format!("{e:?}")))?;
    serde_wasm_bindgen::from_value(v).map_err(|e| e.to_string())
}

#[derive(Clone, Copy)]
struct Bar {
    /// A page without text was seen.
    needed: RwSignal<bool>,
    /// Engine, languages and what is done, once a page needs them.
    info: RwSignal<OcrStatus>,
    language: RwSignal<String>,
    /// (page, pages) while recognizing.
    running: RwSignal<Option<(u32, u32)>>,
    /// The outcome of the last run.
    message: RwSignal<String>,
}

#[component]
pub fn OcrBar(handle: PdfHandle, root: u32, path: String) -> impl IntoView {
    let bar = Bar {
        needed: RwSignal::new(false),
        info: RwSignal::new(OcrStatus::default()),
        language: RwSignal::new(String::new()),
        running: RwSignal::new(None),
        message: RwSignal::new(String::new()),
    };
    // Goes up when the document changes or closes, or on Stop: older work then ends.
    let turn = Arc::new(AtomicU32::new(0));
    // Pages that have text of their own or have been recognized.
    let done: StoredValue<HashSet<u32>, LocalStorage> = StoredValue::new_local(HashSet::new());
    let handle: StoredValue<PdfHandle, LocalStorage> = StoredValue::new_local(handle);
    let path: StoredValue<String> = StoredValue::new(path);
    let (pages, page) = handle.with_value(|h| h.place());

    // Ask for the engine and its languages the first time a page turns out to need them.
    let need = move || {
        if bar.needed.try_get_untracked() != Some(false) {
            return;
        }
        bar.needed.set(true);
        spawn_local(async move {
            let Some(p) = path.try_get_value() else { return };
            match status(root, &p, true).await {
                Ok(s) => {
                    bar.language.try_set(s.language.clone());
                    bar.info.try_set(s);
                }
                Err(e) => {
                    bar.message.try_set(e);
                }
            }
        });
    };
    // Look at one page for text, unless that is already known.
    let look = move |n: u32, turn: Arc<AtomicU32>, now: u32| async move {
        if done.try_with_value(|d| d.contains(&n)) != Some(false) {
            return;
        }
        let Some(h) = handle.try_get_value() else { return };
        match h.ocr_has_text(n).await {
            Ok(_) if turn.load(Relaxed) != now => {}
            Ok(true) => {
                done.try_update_value(|d| d.insert(n));
            }
            Ok(false) => need(),
            Err(_) => {}
        }
    };

    // A document opened: show what was recognized before, then look for pages without text.
    let loaded = handle.with_value(|h| h.loaded());
    let t = turn.clone();
    Effect::new(move |_| {
        if loaded.get() == 0 {
            return;
        }
        let turn = t.clone();
        let now = turn.fetch_add(1, Relaxed) + 1;
        done.update_value(HashSet::clear);
        bar.needed.set(false);
        bar.info.set(OcrStatus::default());
        bar.running.set(None);
        bar.message.set(String::new());
        spawn_local(async move {
            let Some(p) = path.try_get_value() else { return };
            // An error here means this PDF has no place for recognized text (a single file).
            let Ok(before) = status(root, &p, false).await else { return };
            if turn.load(Relaxed) != now {
                return;
            }
            let Some(h) = handle.try_get_value() else { return };
            h.ocr_set(&before.pages);
            done.try_update_value(|d| d.extend(before.pages.iter().map(|p| p.page)));
            for n in 1..=pages.try_get_untracked().unwrap_or(0).min(FIRST_LOOK) {
                if turn.load(Relaxed) != now || bar.needed.try_get_untracked() != Some(false) {
                    return;
                }
                look(n, turn.clone(), now).await;
            }
        });
    });
    let t = turn.clone();
    Effect::new(move |_| {
        let Ok(n) = page.get().parse::<u32>() else { return };
        // Only pages past the first look: that one covers the others, after it asked what is stored.
        if n > FIRST_LOOK && loaded.get_untracked() > 0 {
            spawn_local(look(n, t.clone(), t.load(Relaxed)));
        }
    });
    let t = turn.clone();
    on_cleanup(move || {
        t.fetch_add(1, Relaxed);
    });

    let start = {
        let turn = turn.clone();
        move |_| {
            let turn = turn.clone();
            let now = turn.fetch_add(1, Relaxed) + 1;
            let total = pages.get_untracked();
            bar.message.set(String::new());
            bar.running.set(Some((1, total)));
            spawn_local(async move {
                let Some(p) = path.try_get_value() else { return };
                let outcome = recognize(bar, handle, done, root, &p, total, &turn, now).await;
                // Also after Stop or closing: what was read so far is to be found by search.
                if let Err(e) = crate::tauri::invoke_unit("ocr_finish", &serde_json::json!({ "root": root, "path": p })).await {
                    crate::util::toast_err(format!("Could not add the recognized text to search: {e}"));
                }
                if turn.load(Relaxed) != now {
                    return;
                }
                bar.running.try_set(None);
                match outcome {
                    Ok(words) => {
                        bar.needed.try_set(false);
                        let text = if words { "Text recognized. You can now select and search it." } else { "No text was found on these pages." };
                        bar.message.try_set(text.into());
                    }
                    Err(e) => {
                        bar.message.try_set(e);
                    }
                }
            });
        }
    };
    let start = StoredValue::new_local(start);
    let stop = StoredValue::new_local(move || {
        turn.fetch_add(1, Relaxed);
        bar.running.set(None);
        spawn_local(async move {
            let Some(p) = path.try_get_value() else { return };
            let _ = crate::tauri::invoke_unit("ocr_finish", &serde_json::json!({ "root": root, "path": p })).await;
        });
    });

    let shown = move || bar.needed.get() || bar.running.get().is_some() || !bar.message.get().is_empty();
    view! {
        <Show when=shown>
            <div class="ocr-bar" role="status">
                {move || match bar.running.get() {
                    Some((n, total)) => view! {
                        <span class="ocr-text">{format!("Page {n} of {total}")}</span>
                        <button class="btn" on:click=move |_| stop.with_value(|f| f())>"Stop"</button>
                    }.into_any(),
                    None => {
                        let info = bar.info.get();
                        let message = Some(bar.message.get()).filter(|m| !m.is_empty()).or(info.problem);
                        let ready = bar.needed.get() && info.engine.is_some();
                        let many = info.languages.len() > 1;
                        let languages = info.languages.clone();
                        view! {
                            <span class="ocr-text">{message.unwrap_or_else(|| "Some pages are pictures without searchable text.".into())}</span>
                            {(ready && many).then(|| view! {
                                <select aria-label="Language of the text" on:change=move |ev| bar.language.set(event_target_value(&ev))>
                                    {languages.into_iter().map(|l| {
                                        let chosen = l == bar.language.get_untracked();
                                        view! { <option value=l.clone() selected=chosen>{l.clone()}</option> }
                                    }).collect_view()}
                                </select>
                            })}
                            {ready.then(|| view! {
                                <button class="btn" on:click=move |e| start.with_value(|f| f(e))>"Recognize text"</button>
                            })}
                            <button class="icon-btn small" title="Hide" aria-label="Hide" on:click=move |_| {
                                bar.needed.set(false);
                                bar.message.set(String::new());
                            }>"×"</button>
                        }.into_any()
                    }
                }}
            </div>
        </Show>
    }
}

/// Every page without text, one at a time. True when any words were found.
#[allow(clippy::too_many_arguments)]
async fn recognize(
    bar: Bar,
    handle: StoredValue<PdfHandle, LocalStorage>,
    done: StoredValue<HashSet<u32>, LocalStorage>,
    root: u32,
    path: &str,
    total: u32,
    turn: &AtomicU32,
    now: u32,
) -> Result<bool, String> {
    // Again, for the version of the file as it is now and what is already stored.
    let info = status(root, path, true).await?;
    if let Some(problem) = info.problem {
        return Err(problem);
    }
    let chosen = bar.language.try_get_untracked().unwrap_or_default();
    let language = if info.languages.contains(&chosen) { chosen } else { info.language };
    let mut words = info.pages.iter().any(|p| !p.lines.is_empty());
    // Also what was stored just as an earlier run was stopped.
    if let Some(h) = handle.try_get_value().filter(|_| turn.load(Relaxed) == now) {
        h.ocr_set(&info.pages);
    }
    done.try_update_value(|d| d.extend(info.pages.iter().map(|p| p.page)));
    for n in 1..=total {
        if turn.load(Relaxed) != now {
            break;
        }
        if done.try_with_value(|d| d.contains(&n)) != Some(false) {
            continue;
        }
        bar.running.try_set(Some((n, total)));
        let Some(h) = handle.try_get_value() else { break };
        if !h.ocr_has_text(n).await? {
            let png = h.ocr_render(n).await?;
            if turn.load(Relaxed) != now {
                break;
            }
            let page = send_page(root, path, n, &language, &info.version, &png).await?;
            words |= !page.lines.is_empty();
            if turn.load(Relaxed) != now {
                break;
            }
            h.ocr_set(std::slice::from_ref(&page));
        }
        done.try_update_value(|d| d.insert(n));
    }
    Ok(words)
}
