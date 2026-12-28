//! The menu bar of macOS.

use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem as Item, Submenu, WINDOW_SUBMENU_ID};
use tauri::{AppHandle, Emitter, Manager, Wry};

const QUIT: &str = "nd-quit";

/// The File menu's items: menu id, label, and what the UI is told.
const FILE: [(&str, &str, &str); 3] = [
    ("nd-new-note", "New File\u{2026}", "new-note"),
    ("nd-open-file", "Open File\u{2026}", "open-file"),
    ("nd-open-folder", "Open Folder\u{2026}", "open-folder"),
];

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
    // No accelerators: the UI has its own shortcuts for these, which would then act twice.
    let item = |i: usize| MenuItem::with_id(app, FILE[i].0, FILE[i].1, true, None::<&str>);
    let file = Submenu::with_items(app, "File", true, &[&item(0)?, &item(1)?, &item(2)?])?;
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
    Menu::with_items(app, &[&notedeck, &file, &edit, &window])
}

pub fn menu_event(app: &AppHandle, event: MenuEvent) {
    if event.id().0 == QUIT {
        quit(app);
    } else if let Some((_, _, command)) = FILE.iter().find(|f| f.0 == event.id().0) {
        // To the window in front only, else each would act.
        let windows = app.webview_windows();
        let label = windows.iter().find(|(_, w)| w.is_focused().unwrap_or(false)).map_or("main", |(l, _)| l.as_str());
        let _ = app.emit_to(label, "menu-command", command);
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
