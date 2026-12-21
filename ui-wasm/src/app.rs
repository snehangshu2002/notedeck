//! Shell layout and viewer mounting. Element ids and classes match `ui/index.html` so
//! `ui/app.css` applies as is.

use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::dialogs::Overlays;
use crate::findbar::{FindBar, OutlinePopover};
use crate::folder::{FolderView, Home, Missing, TagView};
use crate::graph::GraphView;
use crate::notes::NotesDrawer;
use crate::search::SearchOverlay;
use crate::sidebar::{ActivityRail, DropOverlay, Sidebar};
use crate::state::{use_store, Current, MainView, Store};
use crate::tabs::TabBar;
use crate::toolbar::Toolbar;
use crate::util::{body_class, locale_num, sleep, spawn};
use crate::viewers::{Viewer, ViewerCtx};

#[component]
pub fn App() -> impl IntoView {
    let store = Store::new();
    provide_context(store);
    #[cfg(debug_assertions)]
    crate::debug::install(store);
    crate::keys::install(store);

    Effect::new(move |_| body_class("dirty", store.dirty.get()));
    Effect::new(move |_| body_class("sidebar-collapsed", store.sidebar_collapsed.get()));
    spawn_local(store.init());

    let words = move || {
        store.words.get().map(|s| {
            let mins = if s.reading_mins > 0 { s.reading_mins } else { (s.words.div_ceil(200)).max(1) };
            format!("{} word{} \u{b7} {} min read", locale_num(s.words), if s.words == 1 { "" } else { "s" }, mins)
        })
    };
    view! {
        <div id="app">
            <ActivityRail/>
            <Sidebar/>
            <main id="main">
                <TabBar/>
                <Toolbar/>
                <div id="viewer-wrap">
                    <div id="viewer" class=move || store.viewer_class.get()><Main/></div>
                    <FindBar/>
                    <OutlinePopover/>
                </div>
                <footer id="statusbar">
                    <span class="status-left">
                        <span class="status-text">{move || store.status.get()}</span>
                        <span id="status-words" class="status-words">{words}</span>
                    </span>
                    <span class="status-right">
                        <span id="status-note-saved" class="status-note-saved">{move || store.saved_hint.get()}</span>
                        <span class="status-dirty">"Unsaved changes"</span>
                    </span>
                </footer>
            </main>
            <NotesDrawer/>
        </div>
        <SearchOverlay/>
        <DropOverlay/>
        <datalist id="tag-options">
            {move || store.overview.with(|o| o.tags.clone()).into_iter().map(|(t, _)| view! { <option value=t></option> }).collect_view()}
        </datalist>
        <Overlays/>
    }
}

/// Build what a mounted viewer gets from the shell. Every callback is guarded by the mount's
/// epoch, so a viewer that was replaced cannot touch the shell.
fn viewer_ctx(store: Store, epoch: u64, root: u32, path: String, kind: String) -> ViewerCtx {
    let live = move || store.epoch_live(epoch);
    ViewerCtx {
        root,
        path,
        kind,
        edit: store.edit.get_untracked(),
        theme: store.theme.into(),
        preview_vars: store.preview_vars.into(),
        has_libreoffice: store.has_libreoffice.get_untracked(),
        autosave: store.config.with_untracked(|c| c.autosave),
        remote: store.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root && r.path.starts_with("ssh://"))),
        register: Rc::new(move |api| {
            if live() {
                store.viewer.set_value(Some(api));
            }
        }),
        on_dirty: Rc::new(move |d| {
            if live() {
                store.set_dirty(d);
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
            MainView::Missing(_) => view! { <Missing/> }.into_any(),
            MainView::File(epoch) => match store.current.get_untracked() {
                Some(Current::Entry { root, path, kind, .. }) => {
                    store.viewer.set_value(None);
                    store.words.set(None);
                    let ctx = viewer_ctx(store, epoch, root, path, kind);
                    view! { <Viewer ctx=ctx/> }.into_any()
                }
                _ => view! { <Home/> }.into_any(),
            },
        })
    }
}
