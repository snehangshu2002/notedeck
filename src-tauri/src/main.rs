// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod clipboard;
mod bulk;
mod commands;
mod confine;
mod convert;
mod daily;
mod db;
mod drafts;
mod desktop;
mod embeds;
mod finder;
mod export;
mod fsutil;
mod images;
mod indexer;
mod keep;
mod kernel;
mod latex;
mod library;
mod links;
mod markdown;
mod mdlinks;
mod meeting;
mod mcp;
mod mem;
mod meta_sync;
mod nbrun;
mod notebook;
mod office_write;
mod open;
mod pdfpages;
mod pdftext;
#[cfg(target_os = "linux")]
mod pinch;
mod protocol;
mod pyenv;
mod query;
mod reminders;
mod remote;
mod saved;
mod sftp;
mod collab;
mod git;
mod google;
mod history;
mod docx;
mod pptx;
mod share;
mod sheets;
mod spool;
mod synctex;
mod tags;
mod textmatch;
mod tasks;
mod texroot;
mod theme;
mod unsaved;
mod updates;
mod state;
mod views;
mod watcher;

use tauri::Manager;

/// When ssh needs a password it runs `SSH_ASKPASS` (this binary, see `sftp::SshTarget`),
/// which prints the password NoteDeck put in ssh's environment and exits at once.
fn askpass_main() {
    if std::env::var_os(sftp::ASKPASS_FLAG).is_none() {
        return;
    }
    match std::env::var(sftp::ASKPASS_SECRET) {
        Ok(pw) => {
            println!("{pw}");
            std::process::exit(0)
        }
        Err(_) => std::process::exit(1),
    }
}

fn main() {
    askpass_main();
    pdftext::helper_main();
    mcp::server::main_hook();
    let show_capture = capture::main_hook();
    let paths = if show_capture { Vec::new() } else { open::main_hook() };
    #[cfg(target_os = "linux")]
    soften_realtime_limit();
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .register_asynchronous_uri_scheme_protocol("notefile", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            std::thread::spawn(move || responder.respond(protocol::handle(&app, &request)));
        })
        .setup(move |app| {
            let st = state::AppState::load(app.handle())?;
            let roots = st.roots();
            st.history.prune_in_background(db::now(), st.history_limits(), None);
            app.manage(st);
            app.manage(protocol::PreviewStore::default());
            app.manage(protocol::DocMediaStore::default());
            app.manage(std::sync::Arc::new(sheets::SheetCache::default()));
            app.manage(std::sync::Arc::new(latex::LatexJobs::default()));
            app.manage(kernel::KernelManager::default());
            app.manage(pyenv::PyEnvState::default());
            app.manage(collab::Collab::default());
            app.manage(unsaved::Unsaved::default());
            app.manage(open::Opening::default());
            app.state::<open::Opening>().add(paths);
            app.manage(git::GitSync::default());
            app.manage(bulk::BulkState::default());
            app.manage(google::init(app.handle())?);
            app.manage(google::engine::Engine::default());
            git::start_auto_sync(app.handle().clone());
            desktop::start(app.handle(), show_capture)?;
            desktop::tray(app.handle());
            // After `desktop::start`, which takes the app lock it asks about.
            google::commands::start(app.handle().clone());
            reminders::start(app.handle().clone());
            updates::start(app.handle());
            // Watching starts now; the full indexes wait until the window shows its content.
            indexer::hold_until_ui_is_up();
            for root in roots {
                if remote::is_remote(&root.path) || std::path::Path::new(&root.path).is_dir() {
                    commands::activate_root(app.handle(), &root);
                } else {
                    app.state::<google::engine::Engine>().mark_absent(root.id);
                }
            }
            #[cfg(target_os = "linux")]
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.with_webview(|webview| tune_webkit(&webview.inner()));
            }
            #[cfg(debug_assertions)]
            debug_eval_hook(app.handle().clone());
            Ok(())
        });

    #[cfg(debug_assertions)]
    let builder = builder.invoke_handler(tauri::generate_handler![
        commands::get_config,
        commands::set_settings,
        commands::pick_folder,
        commands::pick_file,
        commands::import_theme,
        commands::remove_theme,
        commands::pick_files,
        commands::add_root,
        commands::open_file_path,
        commands::remove_root,
        commands::rename_root,
        commands::list_tree,
        commands::read_text,
        commands::write_text,
        commands::history_list,
        commands::history_usage,
        commands::history_preview,
        commands::history_restore,
        commands::history_save_copy,
        tasks::tasks_list,
        tasks::tasks_calendar,
        tasks::task_edit,
        commands::history_keep_disk,
        drafts::draft_write,
        drafts::draft_clear,
        drafts::draft_moved,
        drafts::draft_detach,
        drafts::draft_list,
        drafts::draft_diff,
        drafts::draft_restore,
        drafts::draft_remove,
        commands::file_version,
        commands::diff_with_disk,
        commands::copy_name,
        commands::startup_notice,
        commands::read_bytes,
        clipboard::clipboard_image,
        images::add_image,
        images::add_image_files,
        commands::create_folder,
        commands::create_note,
        commands::rename_entry,
        commands::move_entry,
        commands::trash_entry,
        commands::import_files,
        commands::open_external,
        commands::reveal,
        commands::render_markdown,
        commands::render_markdown_full,
        export::export_body,
        export::export_clean,
        export::export_document,
        export::export_html,
        export::export_pandoc,
        export::export_docx,
        export::export_png,
        export::save_theme_example,
        commands::word_stats,
        commands::markdown_css,
        commands::set_preview,
        commands::drop_preview,
        commands::render_docx,
        commands::render_pptx,
        commands::highlight_code,
        commands::sheet_info,
        commands::read_sheet_window,
        commands::search_sheet,
        commands::write_sheet,
        commands::convert_to_pdf,
        commands::has_libreoffice,
        commands::latex_compile,
        commands::latex_project,
        commands::latex_set_main,
        commands::latex_outline,
        commands::latex_target,
        commands::latex_add_include,
        commands::latex_pdf,
        commands::latex_cancel,
        commands::latex_aux_files,
        commands::latex_purge,
        commands::latex_engines,
        commands::latex_first_run,
        commands::latex_export,
        commands::latex_forward,
        commands::latex_inverse,
        commands::search,
        saved::saved_searches,
        saved::save_search,
        saved::delete_search,
        unsaved::set_unsaved,
        bulk::bulk_preview,
        bulk::bulk_apply,
        bulk::bulk_undo_label,
        bulk::bulk_undo,
        commands::locate_match,
        commands::get_meta,
        commands::get_file_note,
        commands::save_file_note,
        commands::set_tags,
        commands::toggle_favorite,
        commands::touch_recent,
        commands::overview,
        commands::files_with_tag,
        commands::list_link_targets,
        commands::get_backlinks,
        commands::resolve_link,
        commands::get_graph_data,
        commands::query_folder_view,
        commands::update_note_property,
        commands::resolve_embed,
        commands::list_pdf_annotations,
        commands::add_pdf_annotation,
        commands::update_pdf_annotation,
        commands::delete_pdf_annotation,
        commands::sheet_range_to_latex,
        commands::refresh_latex_tables,
        commands::nb_read,
        commands::nb_write,
        commands::nb_kernels,
        commands::nb_start,
        commands::open_tab_window,
        commands::nb_execute,
        commands::nb_interrupt,
        commands::nb_restart,
        commands::nb_shutdown,
        commands::nb_env_status,
        commands::nb_env_setup,
        commands::nb_env_cancel,
        commands::nb_install,
        commands::add_remote_root,
        commands::remote_status,
        commands::remote_set_password,
        collab::collab_identity,
        collab::collab_join,
        collab::collab_send,
        collab::collab_leave,
        share::share_check,
        share::share_folder,
        share::join_folder,
        git::git_status,
        git::git_diff,
        git::git_stage,
        git::git_unstage,
        git::git_discard,
        git::git_commit,
        git::git_pull,
        git::git_push,
        git::git_init,
        git::git_set_auto,
        git::shared::git_question,
        git::shared::git_answer,
        git::git_repos,
        git::git_fetch,
        git::git_log,
        git::git_commit_info,
        git::git_commit_diff,
        desktop::daily_today,
        desktop::daily_templates,
        desktop::daily_expand,
        desktop::daily_create,
        desktop::set_daily_setting,
        desktop::capture_open,
        desktop::capture_submit,
        desktop::capture_status,
        google::google_status,
        google::google_connect,
        google::google_cancel_connect,
        google::google_disconnect,
        google::google_save_client,
        google::google_remove_client,
        google::commands::google_sync_status,
        google::commands::google_sync_now,
        google::commands::google_lists,
        google::commands::google_set_lists,
        google::commands::google_send_tasks,
        google::commands::google_unlink,
        google::commands::google_only_tasks,
        google::commands::google_calendar_tasks,
        google::commands::google_task_edit,
        google::commands::google_add_to_note,
        google::commands::google_questions,
        google::commands::google_answer,
        google::cal_commands::google_calendars,
        google::cal_commands::google_set_calendars,
        google::cal_commands::google_events,
        google::cal_commands::google_event,
        google::cal_commands::google_open_event,
        google::cal_commands::google_event_form,
        google::cal_commands::google_event_save,
        google::cal_commands::google_event_delete,
        google::cal_commands::google_meeting_note,
        google::cal_commands::google_meeting_note_create,
        reminders::test_reminder,
        open::take_open_paths,
        open::open_path,
        updates::update_status,
        updates::update_check,
        updates::update_set_automatic,
        updates::update_news_seen,
        updates::update_relaunch,
        updates::update_settled,
        updates::update_page,
        mcp::mcp_setup,
        mcp::set_mcp,
        mcp::activity::mcp_activity,
        mcp::activity::mcp_activity_clear,
        commands::reindex,
        commands::ui_ready,
        debug_log,
    ]);

    #[cfg(not(debug_assertions))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        commands::get_config,
        commands::set_settings,
        commands::pick_folder,
        commands::pick_file,
        commands::import_theme,
        commands::remove_theme,
        commands::pick_files,
        commands::add_root,
        commands::open_file_path,
        commands::remove_root,
        commands::rename_root,
        commands::list_tree,
        commands::read_text,
        commands::write_text,
        commands::history_list,
        commands::history_usage,
        commands::history_preview,
        commands::history_restore,
        commands::history_save_copy,
        tasks::tasks_list,
        tasks::tasks_calendar,
        tasks::task_edit,
        commands::history_keep_disk,
        drafts::draft_write,
        drafts::draft_clear,
        drafts::draft_moved,
        drafts::draft_detach,
        drafts::draft_list,
        drafts::draft_diff,
        drafts::draft_restore,
        drafts::draft_remove,
        commands::file_version,
        commands::diff_with_disk,
        commands::copy_name,
        commands::startup_notice,
        commands::read_bytes,
        clipboard::clipboard_image,
        images::add_image,
        images::add_image_files,
        commands::create_folder,
        commands::create_note,
        commands::rename_entry,
        commands::move_entry,
        commands::trash_entry,
        commands::import_files,
        commands::open_external,
        commands::reveal,
        commands::render_markdown,
        commands::render_markdown_full,
        export::export_body,
        export::export_clean,
        export::export_document,
        export::export_html,
        export::export_pandoc,
        export::export_docx,
        export::export_png,
        export::save_theme_example,
        commands::word_stats,
        commands::markdown_css,
        commands::set_preview,
        commands::drop_preview,
        commands::render_docx,
        commands::render_pptx,
        commands::highlight_code,
        commands::sheet_info,
        commands::read_sheet_window,
        commands::search_sheet,
        commands::write_sheet,
        commands::convert_to_pdf,
        commands::has_libreoffice,
        commands::latex_compile,
        commands::latex_project,
        commands::latex_set_main,
        commands::latex_outline,
        commands::latex_target,
        commands::latex_add_include,
        commands::latex_pdf,
        commands::latex_cancel,
        commands::latex_aux_files,
        commands::latex_purge,
        commands::latex_engines,
        commands::latex_first_run,
        commands::latex_export,
        commands::latex_forward,
        commands::latex_inverse,
        commands::search,
        saved::saved_searches,
        saved::save_search,
        saved::delete_search,
        unsaved::set_unsaved,
        bulk::bulk_preview,
        bulk::bulk_apply,
        bulk::bulk_undo_label,
        bulk::bulk_undo,
        commands::locate_match,
        commands::get_meta,
        commands::get_file_note,
        commands::save_file_note,
        commands::set_tags,
        commands::toggle_favorite,
        commands::touch_recent,
        commands::overview,
        commands::files_with_tag,
        commands::list_link_targets,
        commands::get_backlinks,
        commands::resolve_link,
        commands::get_graph_data,
        commands::query_folder_view,
        commands::update_note_property,
        commands::resolve_embed,
        commands::list_pdf_annotations,
        commands::add_pdf_annotation,
        commands::update_pdf_annotation,
        commands::delete_pdf_annotation,
        commands::sheet_range_to_latex,
        commands::refresh_latex_tables,
        commands::nb_read,
        commands::nb_write,
        commands::nb_kernels,
        commands::nb_start,
        commands::open_tab_window,
        commands::nb_execute,
        commands::nb_interrupt,
        commands::nb_restart,
        commands::nb_shutdown,
        commands::nb_env_status,
        commands::nb_env_setup,
        commands::nb_env_cancel,
        commands::nb_install,
        commands::add_remote_root,
        commands::remote_status,
        commands::remote_set_password,
        collab::collab_identity,
        collab::collab_join,
        collab::collab_send,
        collab::collab_leave,
        share::share_check,
        share::share_folder,
        share::join_folder,
        git::git_status,
        git::git_diff,
        git::git_stage,
        git::git_unstage,
        git::git_discard,
        git::git_commit,
        git::git_pull,
        git::git_push,
        git::git_init,
        git::git_set_auto,
        git::shared::git_question,
        git::shared::git_answer,
        git::git_repos,
        git::git_fetch,
        git::git_log,
        git::git_commit_info,
        git::git_commit_diff,
        desktop::daily_today,
        desktop::daily_templates,
        desktop::daily_expand,
        desktop::daily_create,
        desktop::set_daily_setting,
        desktop::capture_open,
        desktop::capture_submit,
        desktop::capture_status,
        google::google_status,
        google::google_connect,
        google::google_cancel_connect,
        google::google_disconnect,
        google::google_save_client,
        google::google_remove_client,
        google::commands::google_sync_status,
        google::commands::google_sync_now,
        google::commands::google_lists,
        google::commands::google_set_lists,
        google::commands::google_send_tasks,
        google::commands::google_unlink,
        google::commands::google_only_tasks,
        google::commands::google_calendar_tasks,
        google::commands::google_task_edit,
        google::commands::google_add_to_note,
        google::commands::google_questions,
        google::commands::google_answer,
        google::cal_commands::google_calendars,
        google::cal_commands::google_set_calendars,
        google::cal_commands::google_events,
        google::cal_commands::google_event,
        google::cal_commands::google_open_event,
        google::cal_commands::google_event_form,
        google::cal_commands::google_event_save,
        google::cal_commands::google_event_delete,
        google::cal_commands::google_meeting_note,
        google::cal_commands::google_meeting_note_create,
        reminders::test_reminder,
        open::take_open_paths,
        open::open_path,
        updates::update_status,
        updates::update_check,
        updates::update_set_automatic,
        updates::update_news_seen,
        updates::update_relaunch,
        updates::update_settled,
        updates::update_page,
        mcp::mcp_setup,
        mcp::set_mcp,
        mcp::activity::mcp_activity,
        mcp::activity::mcp_activity_clear,
        commands::reindex,
        commands::ui_ready,
    ]);

    let app = builder
        .build(tauri::generate_context!())
        .expect("error while building NoteDeck");
    app.run(|handle, event| {
        match event {
            tauri::RunEvent::Exit => end_children(handle),
            // Also after the computer slept, which stops timers.
            tauri::RunEvent::WindowEvent { event: tauri::WindowEvent::Focused(true), .. } => updates::wake(handle),
            tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::Destroyed, .. } => {
                handle.state::<kernel::KernelManager>().shutdown_window(&label);
                handle.state::<unsaved::Unsaved>().set(&label, None);
            }
            _ => {}
        }
    });
}

/// Stop what must not outlive the app.
fn end_children(app: &tauri::AppHandle) {
    app.state::<kernel::KernelManager>().shutdown_all();
    app.state::<collab::Collab>().shutdown();
}

/// WebKit gives some of its threads realtime priority. Linux then allows them 0.2 s of work without
/// a pause and kills the whole app (signal 9) when one needs longer, which happens while a window
/// opens on a busy computer. With a lower soft limit WebKit gets a signal first, and its own handler
/// takes the priority back. The kernel raises the soft limit when it sends that signal, so this is
/// called again for every window.
#[cfg(target_os = "linux")]
fn soften_realtime_limit() {
    const SOFT: libc::rlim_t = 100_000; // microseconds
    const HARD: libc::rlim_t = 200_000; // the most that rtkit accepts
    // SAFETY: plain system calls on a local struct.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_RTTIME, &mut limit) == 0 && limit.rlim_max >= SOFT {
            limit.rlim_max = limit.rlim_max.min(HARD);
            limit.rlim_cur = SOFT;
            libc::setrlimit(libc::RLIMIT_RTTIME, &limit);
        }
    }
}

/// The UI is one local page, so WebKit's browsing caches (page and resource caches sized for the
/// web, back/forward snapshots) only cost memory.
#[cfg(target_os = "linux")]
fn tune_webkit(webview: &webkit2gtk::WebView) {
    use webkit2gtk::{CacheModel, SettingsExt, WebContextExt, WebViewExt};
    soften_realtime_limit();
    if let Some(context) = webview.context() {
        context.set_cache_model(CacheModel::DocumentViewer);
    }
    // `set_enable_offline_web_application_cache` is not called: WebKitGTK dropped that cache in 2.44
    // and the setter now only prints a warning.
    if let Some(settings) = WebViewExt::settings(webview) {
        settings.set_enable_page_cache(false);
    }
    pinch::install(webview);
}

/// Prints a message from the UI to stdout (used by the dev test hook).
#[cfg(debug_assertions)]
#[tauri::command]
fn debug_log(msg: String) {
    println!("[ui] {msg}");
}

/// Development only: when NOTEDECK_EVAL_FILE is set, run its contents in the
/// every open window each time the file changes. Compiled out of release builds.
#[cfg(debug_assertions)]
fn debug_eval_hook(app: tauri::AppHandle) {
    let Ok(path) = std::env::var("NOTEDECK_EVAL_FILE") else { return };
    std::thread::spawn(move || {
        let mut last = None;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(400));
            let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            if modified.is_none() || modified == last {
                continue;
            }
            last = modified;
            if let Ok(js) = std::fs::read_to_string(&path) {
                for w in app.webview_windows().values() {
                    let _ = w.eval(&js);
                }
            }
        }
    });
}
