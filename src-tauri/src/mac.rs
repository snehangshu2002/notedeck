//! The menu bar of macOS.

use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem as Item, Submenu, WINDOW_SUBMENU_ID};
use tauri::{AppHandle, Manager, Wry};

const QUIT: &str = "nd-quit";

/// There is no "Close window": Cmd+W is the UI's "Close the tab". The web view gets Cmd+C, Cmd+V
/// and the like only through the items of the Edit menu.
pub fn menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    // The predefined Quit ends the app at once, so this is an item of our own.
    let quit = MenuItem::with_id(app, QUIT, "Quit NoteDeck", true, Some("Cmd+Q"))?;
    let notedeck = Submenu::with_items(
        app,
        "NoteDeck",
        true,
        &[
            &Item::about(app, None, None)?,
            &Item::separator(app)?,
            &Item::hide(app, None)?,
            &Item::hide_others(app, None)?,
            &Item::show_all(app, None)?,
            &Item::separator(app)?,
            &quit,
        ],
    )?;
    // Undo and Redo reach the editors as `beforeinput` events, which CodeMirror answers with its own.
    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &Item::undo(app, None)?,
            &Item::redo(app, None)?,
            &Item::separator(app)?,
            &Item::cut(app, None)?,
            &Item::copy(app, None)?,
            &Item::paste(app, None)?,
            &Item::select_all(app, None)?,
        ],
    )?;
    let window = Submenu::with_id_and_items(
        app,
        WINDOW_SUBMENU_ID,
        "Window",
        true,
        &[&Item::minimize(app, None)?, &Item::maximize(app, None)?, &Item::fullscreen(app, None)?],
    )?;
    Menu::with_items(app, &[&notedeck, &edit, &window])
}

pub fn menu_event(app: &AppHandle, event: MenuEvent) {
    if event.id().0 == QUIT {
        quit(app);
    }
}

/// Close every window as its red button does: one with unsaved text saves it or asks first, and
/// stays open if the user says so. The app ends with its last window. Quit from the Dock and at
/// logout does not come here: macOS ends the app without asking it.
fn quit(app: &AppHandle) {
    let windows = app.webview_windows();
    if windows.is_empty() {
        app.exit(0);
    }
    let unsaved = app.state::<crate::unsaved::Unsaved>();
    for (label, window) in windows {
        // A question must be seen.
        if unsaved.holds(&label) {
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
        let _ = window.close();
    }
}
