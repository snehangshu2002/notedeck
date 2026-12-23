//! Pinching on a touchpad (Linux). WebKitGTK magnifies the whole window with it and tells the page
//! nothing, while WebView2 on Windows sends the page Ctrl+wheel. Do the same here: the view under the
//! pointer (a PDF, a picture, the graph) zooms, and nothing else does.

use std::cell::Cell;

use gtk::prelude::*;
use gtk::{gdk, glib};
use webkit2gtk::WebViewExt;

/// Wheel pixels for a zoom by `ratio`: the inverse of `exp(-px * 0.002)` in the viewers, so that the
/// content follows the fingers.
fn wheel_px(ratio: f64) -> f64 {
    -ratio.ln() / 0.002
}

/// `x`, `y` in GTK pixels of the webview, `scale` its device pixels per GTK pixel. Text scaling makes
/// a CSS pixel something else.
fn wheel_script(x: f64, y: f64, scale: i32, px: f64) -> String {
    format!(
        "(()=>{{const k={scale}/devicePixelRatio,x={x:.2}*k,y={y:.2}*k;\
         document.elementFromPoint(x,y)?.dispatchEvent(new WheelEvent('wheel',\
         {{bubbles:true,cancelable:true,composed:true,ctrlKey:true,clientX:x,clientY:y,deltaY:{px:.3}}}))}})()"
    )
}

pub fn install(webview: &webkit2gtk::WebView) {
    // The scale of the gesture so far, which GTK counts from its start.
    let last = Cell::new(1.0);
    webview.connect_event(move |view, event| {
        if event.event_type() != gdk::EventType::TouchpadPinch {
            return glib::Propagation::Proceed;
        }
        let Some(pinch) = event.downcast_ref::<gdk::EventTouchpadPinch>() else { return glib::Propagation::Stop };
        let begins = !pinch.is_phase(); // GDK_TOUCHPAD_GESTURE_PHASE_BEGIN is 0
        let before = if begins { 1.0 } else { last.get() };
        let now = pinch.scale();
        if now.is_finite() && now > 0.0 {
            last.set(now);
            if (now / before - 1.0).abs() > 1e-4 {
                let (x, y) = pinch.position();
                let script = wheel_script(x, y, view.scale_factor(), wheel_px(now / before));
                view.evaluate_javascript(&script, None, None, None::<&gtk::gio::Cancellable>, |_| {});
            }
        }
        glib::Propagation::Stop
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_zooms_by_the_ratio_of_the_fingers() {
        for ratio in [0.8, 0.99, 1.02, 1.2] {
            assert!(((-wheel_px(ratio) * 0.002).exp() - ratio).abs() < 1e-9);
        }
        assert!(wheel_px(1.1) < 0.0, "spreading the fingers zooms in, like scrolling up");
    }
}
