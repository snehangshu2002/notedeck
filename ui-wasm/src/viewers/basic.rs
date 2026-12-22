//! Image viewer and the "can't preview" fallback. OWNER: text-viewers agent.

use leptos::leptos_dom::helpers::window_event_listener;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos::{ev, html};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use super::{ViewerApi, ViewerCtx};
use crate::tauri::invoke_unit;
use crate::util::{base_name, file_url, icon};

/// Room left around a picture that is fitted to the pane.
const FIT_MARGIN: f64 = 16.0;
const MIN_ZOOM: f64 = 0.02;
/// Longest side a zoomed picture may get.
const MAX_SIDE: f64 = 30_000.0;

#[derive(Clone, Copy)]
struct Zoom {
    /// `None` follows the pane ("Fit").
    fixed: RwSignal<Option<f64>>,
    /// Natural size, once loaded.
    size: RwSignal<Option<(f64, f64)>>,
    pane: RwSignal<(f64, f64)>,
    area: NodeRef<html::Div>,
    img: NodeRef<html::Img>,
}

impl Zoom {
    fn fit(self) -> f64 {
        let ((w, h), (pw, ph)) = (self.size.get().unwrap_or((1.0, 1.0)), self.pane.get());
        // Small pictures stay at their own size: blowing them up only blurs them.
        ((pw - 2.0 * FIT_MARGIN) / w).min((ph - 2.0 * FIT_MARGIN) / h).clamp(MIN_ZOOM, 1.0)
    }

    fn scale(self) -> f64 {
        self.fixed.get().unwrap_or_else(|| self.fit())
    }

    /// Change the zoom keeping the point of the picture at `at` (client coordinates; the middle
    /// of the pane when `None`) where it is.
    fn set(self, to: Option<f64>, at: Option<(f64, f64)>) {
        let (Some(area), Some(img), Some((w, h))) = (self.area.get_untracked(), self.img.get_untracked(), self.size.get_untracked()) else {
            return;
        };
        let pane = area.get_bounding_client_rect();
        let (x, y) = at.unwrap_or((pane.left() + pane.width() / 2.0, pane.top() + pane.height() / 2.0));
        let before = img.get_bounding_client_rect();
        let part = |v: f64, len: f64| if len > 0.0 { (v / len).clamp(0.0, 1.0) } else { 0.5 };
        let (fx, fy) = (part(x - before.left(), before.width()), part(y - before.top(), before.height()));
        let max = (MAX_SIDE / w.max(h)).clamp(1.0, 32.0);
        self.fixed.set(to.map(|z| z.clamp(MIN_ZOOM.min(untrack(|| self.fit())), max)));
        // Size the picture now, so that the scroll position can be corrected in the same frame.
        size_image(&img, w, h, untrack(|| self.scale()));
        let after = img.get_bounding_client_rect();
        area.set_scroll_left(area.scroll_left() + (after.left() + fx * after.width() - x).round() as i32);
        area.set_scroll_top(area.scroll_top() + (after.top() + fy * after.height() - y).round() as i32);
    }

    fn by(self, factor: f64, at: Option<(f64, f64)>) {
        self.set(Some(untrack(|| self.scale()) * factor), at);
    }

    /// Between "Fit" and actual size.
    fn toggle(self, at: Option<(f64, f64)>) {
        let to = if self.fixed.get_untracked().is_none() { Some(1.0) } else { None };
        self.set(to, at);
    }
}

fn size_image(img: &web_sys::HtmlImageElement, w: f64, h: f64, z: f64) {
    let style = web_sys::HtmlElement::style(img);
    let _ = style.set_property("width", &format!("{:.2}px", w * z));
    let _ = style.set_property("height", &format!("{:.2}px", h * z));
    // Show the pixels themselves once they are big enough to be seen one by one.
    let _ = style.set_property("image-rendering", if z >= 4.0 { "pixelated" } else { "auto" });
}

/// A picture, fitted to the pane. Ctrl+wheel and the toolbar zoom, dragging moves it, a click
/// switches between "Fit" and actual size.
#[component]
pub fn ImageView(ctx: ViewerCtx) -> impl IntoView {
    let path = StoredValue::new_local(ctx.path.clone());
    let set_path: std::rc::Rc<dyn Fn(String)> = std::rc::Rc::new(move |p| path.set_value(p));
    (ctx.register)(ViewerApi { can_edit: false, set_path: Some(set_path), ..ViewerApi::default() });

    let z = Zoom {
        fixed: RwSignal::new(None),
        size: RwSignal::new(None),
        pane: RwSignal::new((0.0, 0.0)),
        area: NodeRef::new(),
        img: NodeRef::new(),
    };
    let failed = RwSignal::new(false);
    let src = file_url(ctx.root, &ctx.path, &format!("t={}", js_sys::Date::now() as u64));
    let set_status = ctx.set_status.clone();

    let measure = move || {
        if let Some(a) = z.area.get_untracked() {
            // Without scrollbars, which are gone again once the picture fits.
            let now = (f64::from(a.offset_width()), f64::from(a.offset_height()));
            if z.pane.get_untracked() != now {
                z.pane.set(now);
            }
        }
    };
    type Observer = (web_sys::ResizeObserver, Closure<dyn FnMut()>);
    let observer: StoredValue<Option<Observer>, LocalStorage> = StoredValue::new_local(None);
    z.area.on_load(move |a| {
        measure();
        let cb = Closure::<dyn FnMut()>::new(measure);
        if let Ok(ro) = web_sys::ResizeObserver::new(cb.as_ref().unchecked_ref()) {
            ro.observe(&a);
            observer.set_value(Some((ro, cb)));
        }
    });
    on_cleanup(move || {
        observer.update_value(|o| {
            if let Some((ro, _cb)) = o.take() {
                ro.disconnect();
            }
        });
    });
    Effect::new(move |_| {
        if let (Some(img), Some((w, h))) = (z.img.get(), z.size.get()) {
            size_image(&img, w, h, z.scale());
        }
    });

    let keys = window_event_listener(ev::keydown, move |e: web_sys::KeyboardEvent| {
        if crate::dialogs::modal_open() || !(e.ctrl_key() || e.meta_key()) || e.alt_key() {
            return;
        }
        match e.key().as_str() {
            "+" | "=" => z.by(1.25, None),
            "-" | "_" => z.by(0.8, None),
            "0" => z.set(None, None),
            _ => return,
        }
        e.prevent_default();
    });
    on_cleanup(move || keys.remove());

    let on_wheel = move |e: web_sys::WheelEvent| {
        if e.ctrl_key() || e.meta_key() {
            e.prevent_default();
            z.by(wheel_factor(&e), Some((f64::from(e.client_x()), f64::from(e.client_y()))));
        }
    };
    // Pointer position and scroll offsets when the drag began, and whether it moved.
    let drag: StoredValue<Option<(i32, i32, i32, i32, bool)>> = StoredValue::new(None);
    let dragging = RwSignal::new(false);
    let on_down = move |e: web_sys::PointerEvent| {
        let Some(a) = z.area.get_untracked() else { return };
        let r = a.get_bounding_client_rect();
        let on_scrollbar = f64::from(e.client_x()) - r.left() >= f64::from(a.client_width()) || f64::from(e.client_y()) - r.top() >= f64::from(a.client_height());
        if on_scrollbar || (e.button() != 0 && e.button() != 1) {
            return;
        }
        e.prevent_default(); // no picture dragging, no middle-button autoscroll
        let _ = a.focus();
        let _ = a.set_pointer_capture(e.pointer_id());
        drag.set_value(Some((e.client_x(), e.client_y(), a.scroll_left(), a.scroll_top(), false)));
    };
    let on_move = move |e: web_sys::PointerEvent| {
        let (Some((x, y, left, top, moved)), Some(a)) = (drag.get_value(), z.area.get_untracked()) else { return };
        let (dx, dy) = (e.client_x() - x, e.client_y() - y);
        if !moved && dx.abs().max(dy.abs()) < 4 {
            return;
        }
        if !moved {
            drag.set_value(Some((x, y, left, top, true)));
            dragging.set(true);
        }
        a.set_scroll_left(left - dx);
        a.set_scroll_top(top - dy);
    };
    let on_up = move |e: web_sys::PointerEvent| {
        dragging.set(false);
        let Some((.., moved)) = drag.try_update_value(Option::take).flatten() else { return };
        let on_picture = z.img.get_untracked().is_some_and(|i| {
            let (r, x, y) = (i.get_bounding_client_rect(), f64::from(e.client_x()), f64::from(e.client_y()));
            x >= r.left() && x <= r.right() && y >= r.top() && y <= r.bottom()
        });
        if !moved && e.button() == 0 && on_picture {
            z.toggle(Some((f64::from(e.client_x()), f64::from(e.client_y()))));
        }
    };
    let on_cancel = move |_| {
        drag.set_value(None);
        dragging.set(false);
    };

    let on_load = move |e: web_sys::Event| {
        let Some(img) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlImageElement>().ok()) else { return };
        let (w, h) = (img.natural_width(), img.natural_height());
        if w == 0 || h == 0 {
            // An SVG that names no size.
            z.size.set(Some((300.0, 150.0)));
            return;
        }
        z.size.set(Some((f64::from(w), f64::from(h))));
        set_status(format!("{w} \u{d7} {h} px"));
    };

    view! {
        <div class="pdf-wrap">
            <div class="sub-toolbar">
                <button class="icon-btn" title="Zoom out (Ctrl -)" inner_html=icon("zoomOut", "") on:click=move |_| z.by(0.8, None)></button>
                <button class="btn small image-zoom" title="Actual size" on:click=move |_| z.set(Some(1.0), None)>
                    {move || format!("{}%", (z.scale() * 100.0).round().max(1.0))}
                </button>
                <button class="icon-btn" title="Zoom in (Ctrl +)" inner_html=icon("zoomIn", "") on:click=move |_| z.by(1.25, None)></button>
                <button class="btn small" class:active=move || z.fixed.get().is_none() title="Fit to the window (Ctrl 0)" on:click=move |_| z.set(None, None)>"Fit"</button>
            </div>
            <div class="pdf-area">
                <div class="image-view" class:dragging=move || dragging.get() tabindex="0" node_ref=z.area
                    on:wheel=on_wheel
                    on:pointerdown=on_down
                    on:pointermove=on_move
                    on:pointerup=on_up
                    on:pointercancel=on_cancel>
                    <img alt="" src=src draggable="false" node_ref=z.img
                        class:pending=move || z.size.get().is_none()
                        class:fit=move || z.fixed.get().is_none()
                        hidden=move || failed.get()
                        on:load=on_load
                        on:error=move |_| failed.set(true)/>
                    <p class="muted image-failed" hidden=move || !failed.get()>"This picture can't be shown."</p>
                </div>
            </div>
        </div>
    }
}

/// Zoom factor of one wheel event: a notch of a mouse wheel is a clear step, a touchpad smooth.
fn wheel_factor(e: &web_sys::WheelEvent) -> f64 {
    let px = match e.delta_mode() {
        web_sys::WheelEvent::DOM_DELTA_PIXEL => e.delta_y(),
        _ => e.delta_y() * 40.0,
    };
    (-px * 0.002).clamp(-0.22, 0.22).exp()
}

#[derive(Serialize)]
struct OpenArgs<'a> {
    root: u32,
    path: &'a str,
}

/// viewers.js `otherView(ctx, message)`.
#[component]
pub fn OtherView(ctx: ViewerCtx, #[prop(optional)] message: String) -> impl IntoView {
    let path = RwSignal::new(ctx.path.clone());
    let set_path: std::rc::Rc<dyn Fn(String)> = std::rc::Rc::new(move |p| path.set(p));
    (ctx.register)(ViewerApi { can_edit: false, set_path: Some(set_path), ..ViewerApi::default() });

    let msg = if message.is_empty() { "NoteDeck can't preview this file type.".to_string() } else { message };
    let (root, set_status) = (ctx.root, ctx.set_status.clone());
    let open = move |_| {
        let p = path.get_untracked();
        let set_status = set_status.clone();
        spawn_local(async move {
            if let Err(e) = invoke_unit("open_external", &OpenArgs { root, path: &p }).await {
                set_status(e);
            }
        });
    };
    view! {
        <div class="empty-state">
            <div class="big-icon" inner_html=icon("file", "")></div>
            <h2>{move || base_name(&path.get()).to_string()}</h2>
            <p class="muted">{msg}</p>
            <button class="btn primary" on:click=open>
                <span inner_html=icon("external", "")></span>" Open with default app"
            </button>
        </div>
    }
}
