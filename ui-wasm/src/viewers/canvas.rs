//! Offline drawing / whiteboard canvas viewer & editor (`.canvas`).
//!
//! Uses `canvas_glue.js` (vanilla SVG drawing engine, zero external deps, zero innerHTML with
//! user data). Persists human-readable version-1 JSON with `Disk` version tracking & conflicts.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::Element;

use super::common::show_load_error;
use super::disk::{Disk, DiskApi};
use super::text_util::{Local, NOT_UTF8};
use super::{LocalFuture, ViewerApi, ViewerCtx};
use crate::dialogs::confirm_box;
use crate::util::toast;

#[wasm_bindgen(module = "/src/viewers/canvas_glue.js")]
extern "C" {
    type CanvasCore;

    #[wasm_bindgen(constructor)]
    fn new(host: &Element, cb: &JsValue) -> CanvasCore;
    #[wasm_bindgen(method, js_name = loadJson)]
    fn load_json(this: &CanvasCore, raw: &str);
    #[wasm_bindgen(method, js_name = getJson)]
    fn get_json(this: &CanvasCore) -> String;
    #[wasm_bindgen(method, js_name = setTheme)]
    fn set_theme(this: &CanvasCore, theme: &str);
    #[wasm_bindgen(method, js_name = setTool)]
    fn set_tool(this: &CanvasCore, tool: &str);
    #[wasm_bindgen(method, js_name = setColor)]
    fn set_color(this: &CanvasCore, color: &str);
    #[wasm_bindgen(method, js_name = setStrokeWidth)]
    fn set_stroke_width(this: &CanvasCore, w: f64);
    #[wasm_bindgen(method, js_name = setBackground)]
    fn set_background(this: &CanvasCore, bg: &str);
    #[wasm_bindgen(method, js_name = setFilename)]
    fn set_filename(this: &CanvasCore, name: &str);
    #[wasm_bindgen(method, js_name = setReadOnly)]
    fn set_read_only(this: &CanvasCore, ro: bool);
    #[wasm_bindgen(method)]
    fn undo(this: &CanvasCore);
    #[wasm_bindgen(method)]
    fn redo(this: &CanvasCore);
    #[wasm_bindgen(method, js_name = deleteSelected)]
    fn delete_selected(this: &CanvasCore);
    #[wasm_bindgen(method, js_name = clearCanvas)]
    fn clear_canvas(this: &CanvasCore);
    #[wasm_bindgen(method, js_name = zoomIn)]
    fn zoom_in(this: &CanvasCore);
    #[wasm_bindgen(method, js_name = zoomOut)]
    fn zoom_out(this: &CanvasCore);
    #[wasm_bindgen(method, js_name = resetZoom)]
    fn reset_zoom(this: &CanvasCore);
    #[wasm_bindgen(method, js_name = exportSvg)]
    fn export_svg(this: &CanvasCore) -> String;
    #[wasm_bindgen(method, js_name = copySvg)]
    fn copy_svg(this: &CanvasCore) -> js_sys::Promise;
    #[wasm_bindgen(method, js_name = exportPng)]
    fn export_png(this: &CanvasCore);
    #[wasm_bindgen(method)]
    fn destroy(this: &CanvasCore);
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CanvasState {
    tool: String,
    background: String,
    zoom: f64,
    can_undo: bool,
    can_redo: bool,
    has_selection: bool,
    item_count: usize,
    color: String,
    stroke_width: f64,
    warning: String,
}

const TOOLS: &[(&str, &str, &str)] = &[
    ("select", "Select (V)", "M5 3l14 9-6 1.5L10.5 20 5 3z"),
    ("hand", "Pan (H / Space+drag)", "M12 3v18M3 12h18M7 7l-4 5 4 5M17 7l4 5-4 5"),
    ("pen", "Pen (P)", "M12 19l7-7 3 3-7 7-3-3zM18 13l-1.5-7.5L2 2l3.5 14.5L13 18l5-5z"),
    ("highlighter", "Highlighter (M)", "M9 11l-6 6v3h9l3-3M22 12l-4.6 4.6a2 2 0 0 1-2.8 0l-5.2-5.2a2 2 0 0 1 0-2.8L14 4"),
    ("rect", "Rectangle (R)", "M3 5h18v14H3z"),
    ("ellipse", "Ellipse (O)", "M12 5a9 7 0 1 0 0 14 9 7 0 1 0 0-14z"),
    ("line", "Line (L)", "M4 20L20 4"),
    ("arrow", "Arrow (A)", "M5 19L19 5M10 5h9v9"),
    ("text", "Text (T)", "M5 6h14M12 6v13M9 19h6"),
    ("sticky", "Sticky note (N)", "M4 4h16v12l-4 4H4zM16 16v4"),
    ("eraser", "Eraser (E)", "M7 21h10M5.5 13.5l8-8a2 2 0 0 1 2.8 0l2.2 2.2a2 2 0 0 1 0 2.8L10 19H5v-3.5z"),
];

const PALETTE: &[(&str, &str)] = &[
    ("#1f2328", "Ink"),
    ("#ef4444", "Red"),
    ("#f97316", "Orange"),
    ("#eab308", "Yellow"),
    ("#22c55e", "Green"),
    ("#3b82f6", "Blue"),
    ("#8b5cf6", "Purple"),
    ("#ec4899", "Pink"),
    ("#64748b", "Gray"),
];

const WIDTHS: &[(f64, &str)] = &[(2.0, "S"), (4.0, "M"), (8.0, "L")];

#[component]
fn ToolIcon(d: &'static str) -> impl IntoView {
    view! {
        <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"
            stroke-linecap="round" stroke-linejoin="round">
            <path d=d></path>
        </svg>
    }
}

#[component]
pub fn CanvasView(ctx: ViewerCtx) -> impl IntoView {
    let stage_ref = NodeRef::<html::Div>::new();
    let destroyed = Rc::new(Cell::new(false));
    let path = Rc::new(RefCell::new(ctx.path.clone()));
    let original = Rc::new(RefCell::new(String::new()));
    let disk = Disk::new(ctx.root, String::new(), ctx.remote);
    let core_slot: Rc<RefCell<Option<CanvasCore>>> = Rc::new(RefCell::new(None));
    let keep_cbs: Rc<RefCell<Vec<Box<dyn Any>>>> = Rc::new(RefCell::new(Vec::new()));

    let tool = RwSignal::new("select".to_string());
    let bg = RwSignal::new("dots".to_string());
    let zoom = RwSignal::new(1.0_f64);
    let can_undo = RwSignal::new(false);
    let can_redo = RwSignal::new(false);
    let has_sel = RwSignal::new(false);
    let item_count = RwSignal::new(0_usize);
    let color = RwSignal::new(if ctx.theme.get_untracked() == "dark" {
        "#e6e8eb".to_string()
    } else {
        "#1f2328".to_string()
    });
    let stroke_w = RwSignal::new(2.0_f64);

    let with_core = {
        let slot = core_slot.clone();
        Rc::new(move |f: &dyn Fn(&CanvasCore)| {
            if let Some(c) = slot.borrow().as_ref() {
                f(c);
            }
        })
    };

    // React to light/dark theme changes.
    {
        let slot = core_slot.clone();
        Effect::new(move |_| {
            let t = ctx.theme.get();
            if let Some(c) = slot.borrow().as_ref() {
                c.set_theme(&t);
            }
        });
    }

    // Mount drawing engine and load file.
    {
        let (destroyed, path, original, disk, core_slot, keep_cbs, ctx) = (
            destroyed.clone(),
            path.clone(),
            original.clone(),
            disk.clone(),
            core_slot.clone(),
            keep_cbs.clone(),
            ctx.clone(),
        );
        stage_ref.on_load(move |el| {
            let el: Element = el.unchecked_into();
            spawn_local(async move {
                let p = path.borrow().clone();
                let raw = match disk.read_text(&p).await {
                    Ok(t) => t,
                    Err(e) => {
                        show_load_error(&el, &e);
                        return;
                    }
                };
                if destroyed.get() {
                    return;
                }

                // Build callback object for JS engine.
                let cb_obj = js_sys::Object::new();

                let orig_ch = original.clone();
                let dirty_cb = ctx.on_dirty.clone();
                let on_change = Closure::<dyn FnMut(String)>::new(move |json: String| {
                    let dirty = json != *orig_ch.borrow();
                    dirty_cb(dirty);
                });
                let _ = js_sys::Reflect::set(&cb_obj, &"onChange".into(), on_change.as_ref());

                let status_cb = ctx.set_status.clone();
                let on_state = Closure::<dyn FnMut(String)>::new(move |raw_state: String| {
                    if let Ok(st) = serde_json::from_str::<CanvasState>(&raw_state) {
                        tool.set(st.tool);
                        bg.set(st.background);
                        zoom.set(st.zoom);
                        can_undo.set(st.can_undo);
                        can_redo.set(st.can_redo);
                        has_sel.set(st.has_selection);
                        item_count.set(st.item_count);
                        color.set(st.color);
                        stroke_w.set(st.stroke_width);
                        if !st.warning.is_empty() {
                            status_cb(st.warning);
                        }
                    }
                });
                let _ = js_sys::Reflect::set(&cb_obj, &"onState".into(), on_state.as_ref());

                let req_save = ctx.request_save.clone();
                let on_save = Closure::<dyn FnMut()>::new(move || {
                    req_save();
                });
                let _ = js_sys::Reflect::set(&cb_obj, &"onSave".into(), on_save.as_ref());

                keep_cbs.borrow_mut().push(Box::new(on_change));
                keep_cbs.borrow_mut().push(Box::new(on_state));
                keep_cbs.borrow_mut().push(Box::new(on_save));

                let core = CanvasCore::new(&el, cb_obj.as_ref());
                core.set_theme(&ctx.theme.get_untracked());
                core.set_filename(&p);
                core.set_read_only(!disk.editable());
                core.load_json(&raw);

                // Canonical saved baseline: empty/new files start clean until the user draws.
                let canonical = core.get_json();
                *original.borrow_mut() = if raw.trim().is_empty() {
                    canonical
                } else {
                    raw
                };
                if !disk.editable() {
                    (ctx.set_status)(NOT_UTF8.into());
                }

                *core_slot.borrow_mut() = Some(core);

                let do_save = {
                    let (orig_s, path_s, ctx_s, slot_s, disk_s) = (
                        original.clone(),
                        path.clone(),
                        ctx.clone(),
                        core_slot.clone(),
                        disk.clone(),
                    );
                    Rc::new(move || -> LocalFuture<Result<bool, String>> {
                        let (orig, path, ctx, slot, disk) = (
                            orig_s.clone(),
                            path_s.clone(),
                            ctx_s.clone(),
                            slot_s.clone(),
                            disk_s.clone(),
                        );
                        Box::pin(async move {
                            if !disk.editable() {
                                return Ok(false);
                            }
                            let _turn = disk.turn().await;
                            let content = match slot.borrow().as_ref() {
                                Some(c) => c.get_json(),
                                None => return Ok(false),
                            };
                            let p = path.borrow().clone();
                            disk.write_text(&p, &content).await?;
                            *orig.borrow_mut() = content.clone();
                            let still_dirty = slot
                                .borrow()
                                .as_ref()
                                .is_some_and(|c| c.get_json() != *orig.borrow());
                            (ctx.on_dirty)(still_dirty);
                            Ok(true)
                        })
                    })
                };

                let disk_api = {
                    let slot_get = core_slot.clone();
                    let slot_set = core_slot.clone();
                    let orig_set = original.clone();
                    let dirty_set = ctx.on_dirty.clone();
                    let path_get = path.clone();
                    DiskApi::text(
                        ctx.root,
                        disk.clone(),
                        Rc::new(move || path_get.borrow().clone()),
                        Rc::new(move || {
                            slot_get
                                .borrow()
                                .as_ref()
                                .map(|c| c.get_json())
                                .unwrap_or_default()
                        }),
                        Rc::new(move |text| {
                            if let Some(c) = slot_set.borrow().as_ref() {
                                c.load_json(&text);
                                *orig_set.borrow_mut() = c.get_json();
                            } else {
                                *orig_set.borrow_mut() = text;
                            }
                            dirty_set(false);
                        }),
                    )
                };

                let path_set = path.clone();
                let slot_path = core_slot.clone();
                let set_path: Rc<dyn Fn(String)> = Rc::new(move |np| {
                    *path_set.borrow_mut() = np.clone();
                    if let Some(c) = slot_path.borrow().as_ref() {
                        c.set_filename(&np);
                    }
                });

                (ctx.register)(ViewerApi {
                    can_edit: false,
                    find: None,
                    clear_find: None,
                    focus_find: None,
                    save: Some(do_save),
                    jump_to_heading: None,
                    set_path: Some(set_path),
                    goto_line: None,
                    disk: Some(disk_api),
                });
            });
        });
    }

    {
        let cleanup = Local::new((destroyed, core_slot, keep_cbs));
        on_cleanup(move || {
            let (d, slot, cbs) = cleanup.take();
            d.set(true);
            if let Some(core) = slot.borrow_mut().take() {
                core.destroy();
            }
            cbs.borrow_mut().clear();
        });
    }

    let wc_tool = with_core.clone();
    let wc_color = with_core.clone();
    let wc_w = with_core.clone();
    let wc_bg = with_core.clone();
    let wc_undo = with_core.clone();
    let wc_redo = with_core.clone();
    let wc_del = with_core.clone();
    let wc_clear = with_core.clone();
    let wc_zout = with_core.clone();
    let wc_zreset = with_core.clone();
    let wc_zin = with_core.clone();
    let wc_svg = with_core.clone();
    let wc_copy = with_core.clone();
    let wc_png = with_core.clone();

    view! {
        <div class="nd-cv-wrap">
            <div class="nd-cv-toolbar" role="toolbar" aria-label="Canvas tools">
                <div class="nd-cv-group">
                    {TOOLS.iter().map(|&(id, label, d)| {
                        let wc = wc_tool.clone();
                        view! {
                            <button
                                class="nd-cv-btn"
                                class:active=move || tool.get() == id
                                title=label
                                aria-label=label
                                aria-pressed=move || if tool.get() == id { "true" } else { "false" }
                                on:click=move |_| wc(&|c| c.set_tool(id))
                            >
                                <ToolIcon d=d/>
                            </button>
                        }
                    }).collect_view()}
                </div>

                <span class="nd-cv-sep"></span>

                <div class="nd-cv-group nd-cv-swatches" role="group" aria-label="Color">
                    {PALETTE.iter().map(|&(hex, label)| {
                        let wc = wc_color.clone();
                        let display_hex = move || {
                            if hex == "#1f2328" && ctx.theme.get() == "dark" {
                                "#e6e8eb"
                            } else {
                                hex
                            }
                        };
                        let is_active = move || {
                            let cur = color.get().to_lowercase();
                            cur == hex || (hex == "#1f2328" && cur == "#e6e8eb")
                        };
                        view! {
                            <button
                                class="nd-cv-swatch"
                                class:active=is_active
                                style:background=display_hex
                                title=label
                                aria-label=label
                                on:click=move |_| {
                                    let chosen = if hex == "#1f2328" && ctx.theme.get_untracked() == "dark" {
                                        "#e6e8eb"
                                    } else {
                                        hex
                                    };
                                    wc(&|c| c.set_color(chosen));
                                }
                            ></button>
                        }
                    }).collect_view()}
                </div>

                <div class="nd-cv-group" role="group" aria-label="Stroke width">
                    {WIDTHS.iter().map(|&(w, label)| {
                        let wc = wc_w.clone();
                        view! {
                            <button
                                class="nd-cv-btn nd-cv-text-btn"
                                class:active=move || (stroke_w.get() - w).abs() < 0.1
                                title=format!("Stroke {label}")
                                on:click=move |_| wc(&|c| c.set_stroke_width(w))
                            >{label}</button>
                        }
                    }).collect_view()}
                </div>

                <span class="nd-cv-sep"></span>

                <div class="nd-cv-group" role="group" aria-label="Background">
                    {[("dots", "Dots"), ("grid", "Grid"), ("plain", "Plain")].iter().map(|&(id, label)| {
                        let wc = wc_bg.clone();
                        view! {
                            <button
                                class="nd-cv-btn nd-cv-text-btn"
                                class:active=move || bg.get() == id
                                title=format!("{label} background")
                                on:click=move |_| wc(&|c| c.set_background(id))
                            >{label}</button>
                        }
                    }).collect_view()}
                </div>

                <span class="nd-cv-sep"></span>

                <div class="nd-cv-group">
                    <button
                        class="nd-cv-btn"
                        disabled=move || !can_undo.get()
                        title="Undo (Ctrl+Z)"
                        aria-label="Undo"
                        on:click=move |_| wc_undo(&|c| c.undo())
                    >
                        <ToolIcon d="M9 14L4 9l5-5M4 9h11a5 5 0 0 1 0 10h-4"/>
                    </button>
                    <button
                        class="nd-cv-btn"
                        disabled=move || !can_redo.get()
                        title="Redo (Ctrl+Shift+Z)"
                        aria-label="Redo"
                        on:click=move |_| wc_redo(&|c| c.redo())
                    >
                        <ToolIcon d="M15 14l5-5-5-5M20 9H9a5 5 0 0 0 0 10h4"/>
                    </button>
                    <button
                        class="nd-cv-btn"
                        disabled=move || !has_sel.get()
                        title="Delete selected (Delete)"
                        aria-label="Delete selected"
                        on:click=move |_| wc_del(&|c| c.delete_selected())
                    >
                        <ToolIcon d="M3 6h18M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>
                    </button>
                    <button
                        class="nd-cv-btn nd-cv-text-btn"
                        disabled=move || item_count.get() == 0
                        title="Clear canvas"
                        on:click=move |_| {
                            let wc = wc_clear.clone();
                            spawn_local(async move {
                                if confirm_box("Clear canvas", "Remove all items from this canvas?", "Clear", true).await {
                                    wc(&|c| c.clear_canvas());
                                }
                            });
                        }
                    >"Clear"</button>
                </div>

                <span class="nd-cv-sep"></span>

                <div class="nd-cv-group">
                    <button class="nd-cv-btn nd-cv-text-btn" title="Zoom out (Ctrl+-)" on:click=move |_| wc_zout(&|c| c.zoom_out())>"-"</button>
                    <button class="nd-cv-btn nd-cv-text-btn nd-cv-zoom" title="Reset zoom (Ctrl+0)" on:click=move |_| wc_zreset(&|c| c.reset_zoom())>
                        {move || format!("{}%", (zoom.get() * 100.0).round() as i32)}
                    </button>
                    <button class="nd-cv-btn nd-cv-text-btn" title="Zoom in (Ctrl++)" on:click=move |_| wc_zin(&|c| c.zoom_in())>"+"</button>
                </div>

                <span class="nd-cv-sep"></span>

                <div class="nd-cv-group">
                    <button class="nd-cv-btn nd-cv-text-btn" title="Download SVG" on:click=move |_| {
                        wc_svg(&|c| {
                            let _ = c.export_svg();
                        });
                        toast("Exported SVG", "info");
                    }>"SVG"</button>
                    <button class="nd-cv-btn nd-cv-text-btn" title="Copy SVG to clipboard" on:click=move |_| {
                        let wc = wc_copy.clone();
                        spawn_local(async move {
                            let promise = RefCell::new(None);
                            wc(&|c| *promise.borrow_mut() = Some(c.copy_svg()));
                            if let Some(p) = promise.into_inner() {
                                match JsFuture::from(p).await {
                                    Ok(v) if v.as_bool() == Some(true) => toast("SVG copied to clipboard", "info"),
                                    _ => toast("Could not copy SVG", "error"),
                                }
                            }
                        });
                    }>"Copy SVG"</button>
                    <button class="nd-cv-btn nd-cv-text-btn" title="Download PNG" on:click=move |_| {
                        wc_png(&|c| c.export_png());
                        toast("Exported PNG", "info");
                    }>"PNG"</button>
                </div>
            </div>

            <div class="nd-cv-stage" node_ref=stage_ref></div>
        </div>
    }
}
