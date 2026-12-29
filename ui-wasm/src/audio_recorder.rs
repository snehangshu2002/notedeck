//! Built-in offline audio recorder modal.
//! Captures microphone audio via `audio_glue.js`, previews it with `<audio controls>`, saves it
//! through the `save_audio_recording` Tauri command, and inserts it into the active note (or
//! copies the snippet to the clipboard if no writable editor is active).

use std::cell::Cell;
use std::time::Duration;

use leptos::leptos_dom::helpers::{set_interval_with_handle, window_event_listener, IntervalHandle};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::state::{use_store, Current};
use crate::tauri::invoke;
use crate::util::{display_name, spawn, toast};

#[wasm_bindgen(module = "/src/audio_glue.js")]
extern "C" {
    #[wasm_bindgen(js_name = isRecordingSupported)]
    fn is_recording_supported() -> bool;
    #[wasm_bindgen(js_name = startRecording, catch)]
    async fn start_recording_js(
        on_level: &Closure<dyn FnMut(f64)>,
        on_ended: &Closure<dyn FnMut()>,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = pauseRecording)]
    fn pause_recording_js() -> bool;
    #[wasm_bindgen(js_name = resumeRecording)]
    fn resume_recording_js() -> bool;
    #[wasm_bindgen(js_name = stopRecording, catch)]
    async fn stop_recording_js() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = cancelRecording)]
    fn cancel_recording_js();
    #[wasm_bindgen(js_name = discardPreview)]
    fn discard_preview_js();
    #[wasm_bindgen(js_name = getPreviewBase64, catch)]
    async fn get_preview_base64_js() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = attachPreviewAudio)]
    fn attach_preview_audio_js(el: &web_sys::Element, url: &str);
    #[wasm_bindgen(js_name = clearPreviewAudio)]
    fn clear_preview_audio_js(el: &web_sys::Element);
    #[wasm_bindgen(js_name = insertIntoActiveNote)]
    fn insert_into_active_note_js(text: &str) -> bool;
    #[wasm_bindgen(js_name = copyText)]
    async fn copy_text_js(text: &str) -> JsValue;
}

thread_local! {
    static OPEN: Cell<Option<RwSignal<bool>>> = const { Cell::new(None) };
}

fn open_signal() -> RwSignal<bool> {
    OPEN.with(|c| {
        if let Some(sig) = c.get() {
            sig
        } else {
            let sig = RwSignal::new(false);
            c.set(Some(sig));
            sig
        }
    })
}

/// Open the audio recorder modal.
pub fn open_audio_recorder() {
    open_signal().set(true);
}

/// Close the audio recorder modal (triggers mic track & preview URL cleanup).
pub fn close_audio_recorder() {
    open_signal().set(false);
}

#[derive(Clone, Debug, PartialEq)]
enum RecState {
    Idle,
    Starting,
    Recording,
    Paused,
    Stopping,
    Preview {
        url: String,
        ext: String,
        size: u64,
    },
    Saving {
        url: String,
        ext: String,
        size: u64,
    },
    Error(String),
}

#[derive(Deserialize)]
struct StopPayload {
    url: String,
    ext: String,
    size: f64,
}

#[derive(Deserialize)]
struct Base64Payload {
    ext: String,
    base64: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SaveAudioArgs<'a> {
    root: u32,
    note_path: &'a str,
    ext: &'a str,
    data_base64: &'a str,
}

#[derive(Deserialize)]
struct SavedAudio {
    rel_path: String,
    link: String,
}

fn js_err(v: JsValue) -> String {
    v.as_string()
        .or_else(|| {
            js_sys::Reflect::get(&v, &JsValue::from_str("message"))
                .ok()
                .and_then(|m| m.as_string())
        })
        .unwrap_or_else(|| "Unexpected audio error".into())
}

fn format_timer(secs: u64) -> String {
    let m = secs / 60;
    let s = secs % 60;
    format!("{m:02}:{s:02}")
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Prefer NoteDeck's native `![[...]]` embed for audio containers that `embeds.rs` classifies as
/// `"audio"` (`ogg`, `wav`, `m4a`, `mp3`), so playback works inline in both Live Preview and
/// Reading View. For `webm` (which `embeds.rs` currently treats as `"video"`) or paths containing
/// wikilink delimiters, insert an explicit `<audio controls src="...">` element.
fn format_insert_snippet(saved: &SavedAudio, ext: &str) -> String {
    let is_native_audio_embed = matches!(ext, "ogg" | "wav" | "m4a" | "mp3");
    let wikilink_safe = !saved.rel_path.contains(['#', '|', '[', ']']);
    if is_native_audio_embed && wikilink_safe {
        format!("![[{}]]", saved.rel_path)
    } else {
        let escaped_link = saved
            .link
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        format!(r#"<audio controls src="{escaped_link}"></audio>"#)
    }
}

fn active_note(store: crate::state::Store) -> Option<(u32, String)> {
    match store.current.get() {
        Some(Current::Entry {
            root,
            path,
            is_dir: false,
            ..
        }) if !path.is_empty() && !store.is_loose(root) && !store.is_remote_root(root) => {
            Some((root, path))
        }
        _ => None,
    }
}

fn active_note_untracked(store: crate::state::Store) -> Option<(u32, String)> {
    match store.current.get_untracked() {
        Some(Current::Entry {
            root,
            path,
            is_dir: false,
            ..
        }) if !path.is_empty() && !store.is_loose(root) && !store.is_remote_root(root) => {
            Some((root, path))
        }
        _ => None,
    }
}

trait StoreExt {
    fn is_remote_root(&self, root: u32) -> bool;
}

impl StoreExt for crate::state::Store {
    fn is_remote_root(&self, root: u32) -> bool {
        self.config.with_untracked(|c| {
            c.roots
                .iter()
                .find(|r| r.id == root)
                .is_some_and(|r| r.path.starts_with("ssh://") || r.path.starts_with("sftp://"))
        })
    }
}

#[derive(Clone, Default)]
struct MeterCallbacks {
    level: StoredValue<Option<Closure<dyn FnMut(f64)>>, LocalStorage>,
    ended: StoredValue<Option<Closure<dyn FnMut()>>, LocalStorage>,
    timer: StoredValue<Option<IntervalHandle>, LocalStorage>,
}

impl MeterCallbacks {
    fn new() -> Self {
        Self {
            level: StoredValue::new_local(None),
            ended: StoredValue::new_local(None),
            timer: StoredValue::new_local(None),
        }
    }

    fn stop_timer(&self) {
        if let Some(h) = self.timer.try_update_value(|slot| slot.take()).flatten() {
            h.clear();
        }
    }

    fn drop_closures(&self) {
        let _ = self.level.try_update_value(|slot| slot.take());
        let _ = self.ended.try_update_value(|slot| slot.take());
    }

    fn stop_all(&self) {
        self.stop_timer();
        cancel_recording_js();
        self.drop_closures();
    }
}

#[component]
pub fn AudioRecorderModal() -> impl IntoView {
    let store = use_store();
    let open = open_signal();
    let state = RwSignal::new(RecState::Idle);
    let elapsed = RwSignal::new(0u64);
    let level = RwSignal::new(0.0f64);
    let audio_host_ref = NodeRef::<leptos::html::Div>::new();
    let cbs = MeterCallbacks::new();

    let cleanup_media = {
        let cbs = cbs.clone();
        move || {
            if let Some(el) = audio_host_ref.get_untracked() {
                let dom: &web_sys::Element = el.as_ref();
                clear_preview_audio_js(dom);
            }
            cbs.stop_all();
            level.set(0.0);
        }
    };

    // Always release mic tracks & preview ObjectURL whenever the modal closes.
    Effect::new({
        let cleanup_media = cleanup_media.clone();
        move |prev: Option<bool>| {
            let now = open.get();
            if prev == Some(true) && !now {
                cleanup_media();
                elapsed.set(0);
                state.set(RecState::Idle);
            }
            now
        }
    });

    // Attach/detach `<audio controls>` element cleanly via JS glue (no extra web-sys feature).
    Effect::new(move |_| {
        let cur = state.get();
        let Some(el) = audio_host_ref.get() else {
            return;
        };
        let dom: &web_sys::Element = el.as_ref();
        match cur {
            RecState::Preview { url, .. } | RecState::Saving { url, .. } => {
                attach_preview_audio_js(dom, &url);
            }
            _ => {
                clear_preview_audio_js(dom);
            }
        }
    });

    // Escape closes the modal and releases any active microphone session.
    let key_handle = window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
        if open.get_untracked() && ev.key() == "Escape" {
            ev.prevent_default();
            ev.stop_propagation();
            close_audio_recorder();
        }
    });

    on_cleanup({
        let cleanup_media = cleanup_media.clone();
        move || {
            key_handle.remove();
            cleanup_media();
        }
    });

    let start_timer = {
        let cbs = cbs.clone();
        move || {
            cbs.stop_timer();
            if let Ok(handle) = set_interval_with_handle(
                move || {
                    if matches!(state.get_untracked(), RecState::Recording) {
                        elapsed.update(|s| *s = s.saturating_add(1));
                    }
                },
                Duration::from_secs(1),
            ) {
                cbs.timer.set_value(Some(handle));
            }
        }
    };

    let do_stop = {
        let cbs = cbs.clone();
        move || {
            if !matches!(state.get_untracked(), RecState::Recording | RecState::Paused) {
                return;
            }
            cbs.stop_timer();
            state.set(RecState::Stopping);
            level.set(0.0);
            let cbs = cbs.clone();
            spawn(async move {
                let res = stop_recording_js().await;
                cbs.drop_closures();
                if !open.get_untracked() {
                    discard_preview_js();
                    return;
                }
                match res {
                    Ok(v) if !v.is_null() && !v.is_undefined() => {
                        match serde_wasm_bindgen::from_value::<StopPayload>(v) {
                            Ok(payload) if payload.size > 0.0 => {
                                state.set(RecState::Preview {
                                    url: payload.url,
                                    ext: payload.ext,
                                    size: payload.size as u64,
                                });
                            }
                            _ => {
                                discard_preview_js();
                                state.set(RecState::Error(
                                    "The recording was empty. Check your microphone and try again."
                                        .into(),
                                ));
                            }
                        }
                    }
                    Ok(_) => {
                        state.set(RecState::Error(
                            "No audio was captured. Check your microphone and try again.".into(),
                        ));
                    }
                    Err(err) => {
                        state.set(RecState::Error(js_err(err)));
                    }
                }
            });
        }
    };

    let do_start = {
        let cbs = cbs.clone();
        let cleanup_media = cleanup_media.clone();
        let start_timer = start_timer.clone();
        let do_stop = do_stop.clone();
        move || {
            if !is_recording_supported() {
                state.set(RecState::Error(
                    "Audio recording is not supported in this webview.".into(),
                ));
                return;
            }
            cleanup_media();
            elapsed.set(0);
            level.set(0.0);
            state.set(RecState::Starting);

            let on_level = Closure::<dyn FnMut(f64)>::new(move |val: f64| {
                let clamped = if val.is_finite() {
                    val.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                level.set(clamped);
            });
            let do_stop_ended = do_stop.clone();
            let on_ended = Closure::<dyn FnMut()>::new(move || {
                do_stop_ended();
            });

            let cbs_inner = cbs.clone();
            let start_timer_inner = start_timer.clone();
            spawn(async move {
                let res = start_recording_js(&on_level, &on_ended).await;
                if !open.get_untracked() {
                    cancel_recording_js();
                    return;
                }
                match res {
                    Ok(_) => {
                        cbs_inner.level.set_value(Some(on_level));
                        cbs_inner.ended.set_value(Some(on_ended));
                        state.set(RecState::Recording);
                        start_timer_inner();
                    }
                    Err(err) => {
                        drop(on_level);
                        drop(on_ended);
                        state.set(RecState::Error(js_err(err)));
                    }
                }
            });
        }
    };

    let do_pause = move || {
        if matches!(state.get_untracked(), RecState::Recording) && pause_recording_js() {
            level.set(0.0);
            state.set(RecState::Paused);
        }
    };

    let do_resume = move || {
        if matches!(state.get_untracked(), RecState::Paused) && resume_recording_js() {
            state.set(RecState::Recording);
        }
    };

    let do_discard = {
        let cleanup_media = cleanup_media.clone();
        move || {
            cleanup_media();
            elapsed.set(0);
            state.set(RecState::Idle);
        }
    };

    let do_save = move || {
        let (url, ext_hint, size) = match state.get_untracked() {
            RecState::Preview { url, ext, size } => (url, ext, size),
            _ => return,
        };
        let Some((root, note_path)) = active_note_untracked(store) else {
            state.set(RecState::Error(
                "Open a note inside a local library folder before saving the recording.".into(),
            ));
            return;
        };
        state.set(RecState::Saving {
            url: url.clone(),
            ext: ext_hint.clone(),
            size,
        });
        spawn(async move {
            let b64 = match get_preview_base64_js().await {
                Ok(v) => match serde_wasm_bindgen::from_value::<Base64Payload>(v) {
                    Ok(p) => p,
                    Err(_) => {
                        state.set(RecState::Error("Could not read recorded audio.".into()));
                        return;
                    }
                },
                Err(err) => {
                    state.set(RecState::Error(js_err(err)));
                    return;
                }
            };
            let ext = if b64.ext.is_empty() {
                ext_hint
            } else {
                b64.ext
            };
            let saved: SavedAudio = match invoke(
                "save_audio_recording",
                &SaveAudioArgs {
                    root,
                    note_path: &note_path,
                    ext: &ext,
                    data_base64: &b64.base64,
                },
            )
            .await
            {
                Ok(s) => s,
                Err(err) => {
                    state.set(RecState::Preview {
                        url,
                        ext,
                        size,
                    });
                    toast(format!("Could not save recording: {err}"), "error");
                    return;
                }
            };

            let snippet = format_insert_snippet(&saved, &ext);
            let inserted = insert_into_active_note_js(&snippet);
            close_audio_recorder();
            if inserted {
                toast("Recording saved and inserted into note", "info");
            } else {
                let copied = copy_text_js(&snippet).await.as_bool().unwrap_or(false);
                if copied {
                    toast(
                        format!(
                            "Saved to {} \u{2014} snippet copied to clipboard",
                            saved.rel_path
                        ),
                        "info",
                    );
                } else {
                    toast(format!("Saved recording to {}", saved.rel_path), "info");
                }
            }
        });
    };

    let on_backdrop = move |ev: web_sys::MouseEvent| {
        if ev.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).is_some_and(|el| {
            el.class_list().contains("nd-audio-backdrop")
        }) {
            close_audio_recorder();
        }
    };

    let bar_heights = [0.42f64, 0.72, 1.0, 0.82, 0.56, 0.92, 0.68, 0.45, 0.78, 0.52, 0.86, 0.6];

    let do_start_sv: StoredValue<std::rc::Rc<dyn Fn()>, LocalStorage> =
        StoredValue::new_local(std::rc::Rc::new(do_start));
    let do_stop_sv: StoredValue<std::rc::Rc<dyn Fn()>, LocalStorage> =
        StoredValue::new_local(std::rc::Rc::new(do_stop));
    let do_discard_sv: StoredValue<std::rc::Rc<dyn Fn()>, LocalStorage> =
        StoredValue::new_local(std::rc::Rc::new(do_discard));

    view! {
        <Show when=move || open.get()>
            <div class="modal-backdrop nd-audio-backdrop" on:click=on_backdrop>
                <div
                    class="modal nd-audio-modal"
                    role="dialog"
                    aria-modal="true"
                    aria-labelledby="audio-rec-title"
                >
                    <header class="nd-audio-head">
                        <div class="nd-audio-title-row">
                            <span class="nd-audio-head-icon" aria-hidden="true">
                                <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                                    <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/>
                                    <path d="M19 10v2a7 7 0 0 1-14 0v-2"/>
                                    <line x1="12" x2="12" y1="19" y2="22"/>
                                </svg>
                            </span>
                            <h2 id="audio-rec-title">"Record Audio"</h2>
                        </div>
                        <button
                            class="icon-btn nd-audio-close"
                            title="Close (Esc)"
                            aria-label="Close"
                            on:click=move |_| close_audio_recorder()
                        >
                            <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                                <path d="M18 6 6 18M6 6l12 12"/>
                            </svg>
                        </button>
                    </header>

                    <div class="nd-audio-body">
                        {move || {
                            match active_note(store) {
                                Some((_, path)) => {
                                    let label = display_name(&path).to_string();
                                    let beside = store.config.with(|c| c.images_beside_note);
                                    let where_text = if beside { "beside" } else { "in assets/ next to" };
                                    view! {
                                        <p class="nd-audio-target">
                                            "Saves offline " {where_text} " " <strong>{label}</strong>
                                        </p>
                                    }.into_any()
                                }
                                None => view! {
                                    <p class="nd-audio-target warn">
                                        "No local note is open. Open a note in a library folder to save and insert."
                                    </p>
                                }.into_any(),
                            }
                        }}

                        <div class="nd-audio-stage">
                            <div class=move || match state.get() {
                                RecState::Recording => "nd-audio-status is-recording",
                                RecState::Paused => "nd-audio-status is-paused",
                                RecState::Preview { .. } | RecState::Saving { .. } => "nd-audio-status is-preview",
                                RecState::Error(_) => "nd-audio-status is-error",
                                _ => "nd-audio-status",
                            }>
                                <span class="nd-audio-dot" aria-hidden="true"></span>
                                <span>{move || match state.get() {
                                    RecState::Idle => "Ready to record",
                                    RecState::Starting => "Requesting microphone\u{2026}",
                                    RecState::Recording => "Recording",
                                    RecState::Paused => "Paused",
                                    RecState::Stopping => "Finalizing\u{2026}",
                                    RecState::Preview { .. } => "Preview",
                                    RecState::Saving { .. } => "Saving\u{2026}",
                                    RecState::Error(_) => "Error",
                                }}</span>
                            </div>

                            <div class="nd-audio-timer" aria-live="off">
                                {move || format_timer(elapsed.get())}
                            </div>

                            <Show when=move || matches!(state.get(), RecState::Idle | RecState::Starting | RecState::Recording | RecState::Paused | RecState::Stopping)>
                                <div class="nd-audio-meter" aria-label="Input level">
                                    {bar_heights.into_iter().map(|weight| {
                                        view! {
                                            <span
                                                class="nd-audio-bar"
                                                style=move || {
                                                    let active = matches!(state.get(), RecState::Recording);
                                                    let pct = if active {
                                                        (12.0 + level.get() * weight * 88.0).clamp(12.0, 100.0)
                                                    } else {
                                                        12.0
                                                    };
                                                    format!("height: {pct:.0}%")
                                                }
                                            ></span>
                                        }
                                    }).collect_view()}
                                </div>
                            </Show>

                            <Show when=move || matches!(state.get(), RecState::Preview { .. } | RecState::Saving { .. })>
                                <div class="nd-audio-preview">
                                    <div node_ref=audio_host_ref class="nd-audio-player-host"></div>
                                    <div class="nd-audio-meta">
                                        {move || match state.get() {
                                            RecState::Preview { ext, size, .. }
                                            | RecState::Saving { ext, size, .. } => {
                                                format!("{} \u{b7} {}", ext.to_ascii_uppercase(), format_size(size))
                                            }
                                            _ => String::new(),
                                        }}
                                    </div>
                                </div>
                            </Show>

                            {move || match state.get() {
                                RecState::Error(msg) => view! {
                                    <div class="nd-audio-error" role="alert">{msg}</div>
                                }.into_any(),
                                _ => ().into_any(),
                            }}
                        </div>
                    </div>

                    <footer class="modal-actions nd-audio-actions">
                        {move || match state.get() {
                            RecState::Idle => view! {
                                <button class="btn" on:click=move |_| close_audio_recorder()>"Cancel"</button>
                                <button class="btn primary nd-audio-rec-btn" on:click=move |_| {
                                    do_start_sv.with_value(|f| f());
                                }>"Record"</button>
                            }.into_any(),
                            RecState::Starting | RecState::Stopping => view! {
                                <button class="btn" on:click=move |_| close_audio_recorder()>"Cancel"</button>
                                <button class="btn primary" disabled=true>
                                    {if matches!(state.get(), RecState::Starting) { "Starting\u{2026}" } else { "Stopping\u{2026}" }}
                                </button>
                            }.into_any(),
                            RecState::Recording => view! {
                                <button class="btn" on:click=move |_| close_audio_recorder()>"Cancel"</button>
                                <button class="btn" on:click=move |_| do_pause()>"Pause"</button>
                                <button class="btn primary danger" on:click=move |_| {
                                    do_stop_sv.with_value(|f| f());
                                }>"Stop"</button>
                            }.into_any(),
                            RecState::Paused => view! {
                                <button class="btn" on:click=move |_| close_audio_recorder()>"Cancel"</button>
                                <button class="btn" on:click=move |_| do_resume()>"Resume"</button>
                                <button class="btn primary danger" on:click=move |_| {
                                    do_stop_sv.with_value(|f| f());
                                }>"Stop"</button>
                            }.into_any(),
                            RecState::Preview { .. } => {
                                let can_save = active_note(store).is_some();
                                view! {
                                    <button class="btn" on:click=move |_| {
                                        do_discard_sv.with_value(|f| f());
                                    }>"Discard"</button>
                                    <button class="btn" on:click=move |_| {
                                        do_start_sv.with_value(|f| f());
                                    }>"Record again"</button>
                                    <button
                                        class="btn primary"
                                        disabled=!can_save
                                        title=if can_save { "Save into note assets and insert link" } else { "Open a local note first" }
                                        on:click=move |_| do_save()
                                    >"Save & Insert into note"</button>
                                }.into_any()
                            }
                            RecState::Saving { .. } => view! {
                                <button class="btn" disabled=true>"Discard"</button>
                                <button class="btn primary" disabled=true>"Saving\u{2026}"</button>
                            }.into_any(),
                            RecState::Error(_) => view! {
                                <button class="btn" on:click=move |_| {
                                    do_discard_sv.with_value(|f| f());
                                }>"Back"</button>
                                <button class="btn" on:click=move |_| close_audio_recorder()>"Close"</button>
                                <button class="btn primary" on:click=move |_| {
                                    do_start_sv.with_value(|f| f());
                                }>"Try again"</button>
                            }.into_any(),
                        }}
                    </footer>
                </div>
            </div>
        </Show>
    }
}
