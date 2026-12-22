//! Picture files dropped from the file manager onto an open note. Editors that can take them
//! register their element here; every other drop imports into the library as before.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// (files, x, y): the drop point in CSS pixels of the window.
pub type Take = Rc<dyn Fn(Vec<String>, f64, f64)>;

thread_local! {
    static TARGETS: RefCell<Vec<(u64, web_sys::Element, Take)>> = const { RefCell::new(Vec::new()) };
    static NEXT: Cell<u64> = const { Cell::new(1) };
}

pub fn register(el: web_sys::Element, take: Take) -> u64 {
    let id = NEXT.with(|n| n.replace(n.get() + 1));
    TARGETS.with(|t| t.borrow_mut().push((id, el, take)));
    id
}

pub fn unregister(id: u64) {
    TARGETS.with(|t| t.borrow_mut().retain(|(i, _, _)| *i != id));
}

/// Kinds the app shows as pictures (`library::kind_of`), without icons.
pub fn all_images(paths: &[String]) -> bool {
    !paths.is_empty()
        && paths.iter().all(|p| {
            let ext = p.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
            ext.is_some_and(|e| ["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "avif"].contains(&e.as_str()))
        })
}

/// Tauri reports physical pixels on Windows and logical ones from GTK.
pub fn css_point(x: f64, y: f64) -> (f64, f64) {
    let Some(w) = web_sys::window() else { return (x, y) };
    let windows = w.navigator().user_agent().is_ok_and(|a| a.contains("Windows"));
    let scale = if windows { w.device_pixel_ratio() } else { 1.0 };
    (x / scale, y / scale)
}

/// The editor under the point, if one takes pictures there.
pub fn target_at(x: f64, y: f64) -> Option<Take> {
    let hit = web_sys::window()?.document()?.element_from_point(x as f32, y as f32)?;
    TARGETS.with(|t| t.borrow().iter().find(|(_, el, _)| el.contains(Some(&hit))).map(|(_, _, take)| take.clone()))
}
