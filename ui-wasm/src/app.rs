//! Shell layout and viewer mounting. Element ids and classes match `ui/index.html` so
//! `ui/app.css` applies as is.

use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::dialogs::Overlays;
use crate::findbar::{FindBar, OutlinePopover};
use crate::folder::{FolderView, Home, Missing, TagView};
use crate::graph::GraphView;
use crate::calendar::CalendarView;
use crate::tasks::TasksView;
use crate::notes::NotesDrawer;
use crate::search::SearchOverlay;
use crate::sidebar::{ActivityRail, DropOverlay, Sidebar};
use crate::state::{use_store, Current, MainView, Store};
use crate::toolbar::{DocHead, DocMeta, StatusPath, TopBar};
use crate::util::{body_class, locale_num, sleep, spawn};
use crate::viewers::{Viewer, ViewerApi, ViewerCtx, EDITABLE};

#[component]
pub fn App() -> impl IntoView {
    let store = Store::new();
    provide_context(store);
    crate::export::watch_print(store);
    #[cfg(debug_assertions)]
    crate::debug::install(store);
    crate::keys::install(store);
    crate::clipboard::install(store);
    crate::viewstate::install(store);
    crate::comments::install(store);
    crate::ai_panel::install(store);
    crate::updates::install(store);
    crate::applock::install();

    Effect::new(move |_| body_class("dirty", store.dirty.get()));
    // Bulk changes and task edits leave a file with unsaved text in any window alone.
    Effect::new(move |_| {
        let (dirty, current) = (store.dirty.get(), store.current.get());
        spawn(crate::bulk::report_unsaved(dirty, current));
    });
    Effect::new(move |_| body_class("sidebar-collapsed", store.sidebar_collapsed.get()));
    Effect::new(move |_| body_class("zen", store.zen.get()));
    Effect::new(move |_| body_class("editing", store.edit.get()));
    Effect::new(move |_| {
        let _rev = store.index_rev.get();
        let roots: Vec<u32> = store.config.with(|c| c.roots.iter().map(|r| r.id).collect());
        for root in roots {
            spawn(crate::state::refresh_page_icons(store, root));
        }
    });
    spawn_local(store.init());

    let words = move || {
        store.words.get().map(|s| {
            let mins = if s.reading_mins > 0 { s.reading_mins } else { (s.words.div_ceil(200)).max(1) };
            format!("{} word{} \u{b7} {} min read", locale_num(s.words), if s.words == 1 { "" } else { "s" }, mins)
        })
    };
    let compact = crate::toolbar::compact_head(store);

    view! {
        <div id="app">
            <TopBar/>
            <div id="workspace">
                <ActivityRail/>
                <Sidebar/>
                <main id="main">
                    <DocHead/>
                    <DocMeta/>
                    <div id="viewer-wrap">
                        <div id="viewer" class=move || store.viewer_class.get()><Main/></div>
                        <FindBar/>
                        <OutlinePopover/>
                    </div>
                </main>
                <NotesDrawer/>
                <crate::comments::CommentsPanel/>
                <crate::ai_panel::AiPanel/>
            </div>
            <footer id="statusbar">
                <span class="status-left"><StatusPath/></span>
                <span class="status-right">
                    <QuickTools/>
                    // For most open files this text is in the row above the document.
                    <span class="status-text" title=move || store.status.get()
                        hidden=move || matches!(store.main.get(), MainView::File(_)) && !compact.get()>{move || store.status.get()}</span>
                    <span id="status-words" class="status-words">{words}</span>
                    <SaveState/>
                </span>
            </footer>
        </div>
        <SearchOverlay/>
        <crate::bulk::BulkPanel/>
        <DropOverlay/>
        <crate::keys::ShortcutsHelp/>
        <datalist id="tag-options">
            {move || store.overview.with(|o| o.tags.clone()).into_iter().map(|(t, _)| view! { <option value=t></option> }).collect_view()}
        </datalist>
        <crate::updates::NewsPanel/>
        <crate::flashcards::FlashcardsModal/>
        <crate::audio_recorder::AudioRecorderModal/>
        <Overlays/>
        <crate::applock::AppLockOverlay/>
    }
}

/// Create a blank `.canvas` whiteboard in the current folder and open it.
fn new_canvas_here(store: Store) {
    match store.drop_target() {
        Some((root, parent)) => spawn(async move {
            store.need_tree(root).await;
            let name = crate::actions::free_name("Untitled", &store.names_in(root, &parent));
            let args = serde_json::json!({"root": root, "parent": parent, "name": name, "kind": "canvas"});
            match crate::tauri::invoke::<_, String>("create_note", &args).await {
                Ok(path) => {
                    store.load_tree(root).await;
                    store.reveal_in_tree(root, &path);
                    store.pin_tab(root, &path);
                    store.open_entry(root, &path, Some(true)).await;
                }
                Err(e) => crate::util::toast_err(e),
            }
        }),
        None => spawn(async move { store.need_folder().await }),
    }
}

/// Compact quick triggers in the status bar for new features.
#[component]
fn QuickTools() -> impl IntoView {
    let store = use_store();
    let lock_enabled = move || crate::applock::status_signal().with(|s| s.enabled);
    view! {
        <span class="status-tools">
            <button type="button" class="status-tool" title="New whiteboard canvas"
                on:click=move |_| new_canvas_here(store)>
                {crate::util::icon_view("palette", "")}
                <span>"Canvas"</span>
            </button>
            <button type="button" class="status-tool" title="Review due flashcards"
                on:click=move |_| crate::flashcards::open_flashcards()>
                {crate::util::icon_view("book", "")}
                <span>"Cards"</span>
            </button>
            <button type="button" class="status-tool" title="Record audio note"
                on:click=move |_| crate::audio_recorder::open_audio_recorder()>
                <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/>
                    <path d="M19 10v2a7 7 0 0 1-14 0v-2"/>
                    <line x1="12" x2="12" y1="19" y2="22"/>
                </svg>
                <span>"Record"</span>
            </button>
            {move || lock_enabled().then(|| view! {
                <button type="button" class="status-tool" title=format!("Lock NoteDeck ({})", crate::keys::shown("Ctrl+Alt+L"))
                    on:click=move |_| crate::applock::lock_now()>
                    <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                        <rect width="18" height="11" x="3" y="11" rx="2" ry="2"/>
                        <path d="M7 11V7a5 5 0 0 1 10 0v4"/>
                    </svg>
                    <span>"Lock"</span>
                </button>
            })}
        </span>
    }
}

/// Whether what is on screen is on disk, in words. Only for files that can be edited.
#[component]
fn SaveState() -> impl IntoView {
    let store = use_store();
    move || {
        store.main.track();
        let editable = store.current.with(|c| matches!(c, Some(Current::Entry { kind, .. }) if EDITABLE.contains(&kind.as_str())));
        if !editable && !store.dirty.get() || !matches!(store.main.get(), MainView::File(_)) {
            return ().into_any();
        }
        let autosave = store.config.with(|c| c.autosave);
        let at = store.saved_at.get();
        let (class, text, title) = match (store.dirty.get(), store.save_failed.get()) {
            (true, true) => ("status-save failed", "Not saved".to_string(), match store.key_of("save") {
                Some(k) => format!("The last save failed. Press {k} to try again."),
                None => "The last save failed. Use the Save button to try again.".to_string(),
            }),
            (true, false) if autosave => ("status-save", "Saving\u{2026}".into(), "Changes are saved automatically".into()),
            (true, false) => ("status-save unsaved", "Unsaved changes".into(), match store.key_of("save") {
                Some(k) => format!("Press {k} to save. Autosave can be turned on in the settings."),
                None => "Use the Save button to save. Autosave can be turned on in the settings.".to_string(),
            }),
            _ if at.is_empty() => ("status-save saved", "Saved".into(), "The file on disk is up to date".into()),
            _ => ("status-save saved", format!("Saved at {at}"), "The file on disk is up to date".to_string()),
        };
        view! { <span id="status-save" class=class title=title role="status">{text}</span> }.into_any()
    }
}

/// Build what a mounted viewer gets from the shell. Every callback is guarded by the mount's
/// epoch, so a viewer that was replaced cannot touch the shell.
fn viewer_ctx(store: Store, epoch: u64, root: u32, path: String, kind: String) -> ViewerCtx {
    let live = move || store.epoch_live(epoch);
    let edit = store.edit.get_untracked();
    let saved_view = crate::viewstate::begin(root, &path, edit);
    let shell_state = saved_view.clone();
    let restoring = std::cell::Cell::new(true);
    ViewerCtx {
        root,
        path,
        kind,
        edit,
        theme: store.theme.into(),
        preview_vars: store.preview_vars.into(),
        has_libreoffice: store.has_libreoffice.get_untracked(),
        remote: store.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root && r.is_ssh())),
        saved_view,
        keep_view: Rc::new(move |f| {
            if live() {
                crate::viewstate::set_getter(f);
            }
        }),
        register: Rc::new(move |mut api: ViewerApi| {
            if !live() {
                return;
            }
            // Being sent to a line or heading wins over restoring the last position.
            if let Some(f) = api.goto_line.take() {
                api.goto_line = Some(Rc::new(move |l| {
                    crate::viewstate::cancel_restore();
                    f(l);
                }));
            }
            if let Some(f) = api.jump_to_heading.take() {
                api.jump_to_heading = Some(Rc::new(move |i| {
                    crate::viewstate::cancel_restore();
                    f(i);
                }));
            }
            store.viewer.set_value(Some(api));
            crate::recovery::new_viewer();
            if restoring.replace(false) {
                store.restore_dom(Some(epoch), shell_state.clone());
            }
        }),
        on_dirty: Rc::new(move |d| {
            if !live() {
                return;
            }
            if d {
                store.set_dirty(true);
                store.draft_changed();
            } else {
                store.mark_saved();
                leptos::task::spawn_local(store.draft_clear());
            }
        }),
        request_save: Rc::new(move || {
            if live() {
                leptos::task::spawn_local(async move {
                    store.save(false).await;
                });
            }
        }),
        on_stats: Rc::new(move |s| {
            if live() {
                store.words.set(Some(s));
            }
        }),
        on_outline: Rc::new(move |items| {
            if live() {
                store.outline_items.set(items);
            }
        }),
        on_find_count: Rc::new(move |c| {
            if live() {
                store.update_find_count(Some(c));
            }
        }),
        set_status: Rc::new(move |t| {
            if live() {
                store.status.set(t);
            }
        }),
        // Open another file of this library in the editor and jump to a line (LaTeX problems, SyncTeX).
        open_file: Rc::new(move |p: String, line: Option<u32>| {
            if !live() {
                return;
            }
            // A single file is the only one that can be shown.
            if store.is_loose(root) && !store.current.with_untracked(|c| matches!(c, Some(Current::Entry { path, .. }) if *path == p)) {
                crate::util::toast(crate::files::ONLY_THIS_FILE, "info");
                return;
            }
            spawn(async move {
                let cur = store.current.get_untracked();
                let same = matches!(&cur, Some(Current::Entry { path, .. }) if *path == p);
                if !same || !store.edit.get_untracked() {
                    store.open_entry(root, &p, Some(true)).await;
                }
                if let Some(l) = line {
                    for _ in 0..100 {
                        if let Some(f) = store.viewer.get_value().and_then(|a| a.goto_line) {
                            f(l);
                            break;
                        }
                        sleep(50).await;
                    }
                }
            });
        }),
    }
}

#[component]
fn Main() -> impl IntoView {
    let store = use_store();
    move || {
        let main = store.main.get();
        untrack(|| match main {
            MainView::Home => view! { <Home/> }.into_any(),
            MainView::Folder => view! { <FolderView/> }.into_any(),
            MainView::Tag(t) => view! { <TagView tag=t/> }.into_any(),
            MainView::Graph => view! { <GraphView/> }.into_any(),
            MainView::Tasks => view! { <TasksView/> }.into_any(),
            MainView::Calendar => view! { <CalendarView/> }.into_any(),
            MainView::Missing(_) => view! { <Missing/> }.into_any(),
            MainView::File(epoch) => match store.current.get_untracked() {
                Some(Current::Entry { root, path, kind, .. }) => {
                    store.viewer.set_value(None);
                    store.words.set(None);
                    if let Some(v) = crate::util::by_id("viewer") {
                        v.set_scroll_top(0); // the element is shared by all views
                    }
                    let ctx = viewer_ctx(store, epoch, root, path, kind);
                    view! { <Viewer ctx=ctx/> }.into_any()
                }
                _ => view! { <Home/> }.into_any(),
            },
        })
    }
}
