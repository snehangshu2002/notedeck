//! NoteDeck UI in Leptos (CSR).

mod actions;
mod ai_access;
mod ai_panel;
mod app;
mod applock;
mod audio_recorder;
mod bulk;
mod calendar;
mod clipboard;
mod clipper_settings;
mod comments;
#[cfg(debug_assertions)]
mod debug;
mod conflict;
mod daily;
mod dialogs;
mod event_form;
mod export;
mod files;
mod findbar;
mod flashcards;
mod folder;
mod folder_board;
mod folder_chart;
mod folder_groups;
mod folder_relations;
mod folder_timeline;
mod folder_views;
mod git_panel;
mod google;
mod google_tasks;
mod graph;
mod image_drop;
mod keys;
mod minimap;
mod nav;
mod notes;
mod ocr;
mod presence;
mod recovery;
mod search;
mod settings;
mod share;
mod shortcuts_page;
mod sidebar;
mod ssh_panel;
mod state;
mod table_formulas;
mod tabs;
mod tasks;
mod tauri;
mod theme;
mod typeahead;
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
