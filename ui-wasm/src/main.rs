//! NoteDeck UI in Leptos (CSR).

// Contracts (state, IPC, viewer API) are written ahead of the stages that use them.
#![allow(dead_code)]

mod actions;
mod ai_access;
mod app;
mod bulk;
mod calendar;
mod clipboard;
#[cfg(debug_assertions)]
mod debug;
mod conflict;
mod daily;
mod dialogs;
mod event_form;
mod export;
mod findbar;
mod folder;
mod folder_views;
mod git_panel;
mod google;
mod google_tasks;
mod graph;
mod image_drop;
mod keys;
mod nav;
mod notes;
mod presence;
mod recovery;
mod search;
mod settings;
mod share;
mod shortcuts_page;
mod sidebar;
mod ssh_panel;
mod state;
mod tabs;
mod tasks;
mod tauri;
mod theme;
mod toolbar;
mod updates;
mod util;
mod versions;
mod viewers;
mod viewstate;

use leptos::prelude::*;

fn main() {
    #[cfg(debug_assertions)]
    debug::install_error_hooks();
    #[cfg(not(debug_assertions))]
    console_error_panic_hook::set_once();
    dialogs::init();
    if daily::is_capture_window() {
        mount_to_body(daily::CaptureApp);
    } else {
        mount_to_body(app::App);
        // After mounting, which sets up what `spawn` needs.
        export::detect_pandoc();
    }
}
