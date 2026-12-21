//! Sidebar (port of the sidebar parts of `ui/app.js`): brand header, search trigger, Favorites /
//! Recent / Tags, library trees with keyboard navigation, drag-to-move, context menus, the
//! resizer and OS drag-and-drop import. Markup matches the JS UI so `app.css` applies as is.
//!
//! The tree rows are fine-grained reactive (each folder's child list depends only on its own
//! open state), which gives the same targeted updates as the JS `setFolderOpen`/`setActiveRow`.
//! Click, context-menu, keyboard and drag handling is delegated on `#trees`, as in app.js.

use std::cell::RefCell;
use std::rc::Rc;

use leptos::prelude::*;
use notedeck_types::{Entry, Node};
use serde::Deserialize;
use wasm_bindgen::JsCast;

use crate::state::{key, Current, MainView, Store, Target};
use crate::tauri::listen_here;
use crate::util::{
    add_listener, attr, base_name, body_class, closest, document, icon_view, kind_icon, kind_icon_view,
    kind_icon_static, parent_path, scroll_nearest, set_root_var, spawn, storage_get, storage_set, timeout, toast_err,
};

const SETTINGS_PATHS: &str = r##"<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1Z"/>"##;
const GRAPH_PATHS: &str = r##"<circle cx="6" cy="18" r="2.5"/><circle cx="18" cy="6" r="2.5"/><circle cx="18" cy="18" r="2.5"/><path d="M8.1 16.2 15.9 7.8M8.5 18h7M18 8.5v7"/>"##;
const MOON_PATHS: &str = r##"<path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79Z"/>"##;
const SUN_PATHS: &str = r##"<circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41"/>"##;
const TABLE_PATHS: &str = r##"<rect x="3" y="3" width="18" height="18" rx="2"/><path d="M3 9h18M9 9v12M3 15h18"/>"##;

fn current_folder_target(store: Store) -> Option<(u32, String)> {
    match store.current.get_untracked() {
        Some(Current::Entry { root, path, is_dir: true, .. }) => Some((root, path)),
        Some(Current::Entry { root, path, is_dir: false, .. }) => Some((root, parent_path(&path).to_string())),
        _ => store.config.with_untracked(|c| c.roots.first().map(|r| (r.id, String::new()))),
    }
}

/// Slim vertical activity rail pinned to the far left of `#app`.
#[component]
pub fn ActivityRail() -> impl IntoView {
    let store = crate::state::use_store();
    let is_dark = move || store.theme.get() == "dark";
    let files_active = move || !store.sidebar_collapsed.get() && store.side_pane.with(|p| p == "files");
    let git_active = move || !store.sidebar_collapsed.get() && store.side_pane.with(|p| p == "git");
    let ssh_active = move || !store.sidebar_collapsed.get() && store.side_pane.with(|p| p == "ssh");
    let hidden = move |id: &'static str| move || store.rail_hidden.with(|h| h.iter().any(|x| x == id));
    let search_active = move || store.search_open.get();
    let db_active = move || matches!(store.main.get(), MainView::Folder);
    let graph_active = move || matches!(store.main.get(), MainView::Graph);

    view! {
        <nav id="activity-rail" class="activity-rail" aria-label="Activity">
            <div class="rail-group">
                <button
                    class="rail-btn"
                    class:active=files_active
                    id="rail-files"
                    title="Files (Ctrl+\\)"
                    aria-label="Files"
                    hidden=hidden("files")
                    on:click=move |_| store.show_pane("files")
                >{icon_view("folder", "")}</button>
                <button
                    class="rail-btn"
                    class:active=git_active
                    id="rail-git"
                    title="Source control"
                    aria-label="Source control"
                    hidden=hidden("git")
                    on:click=move |_| store.show_pane("git")
                >{icon_view("gitBranch", "")}</button>
                <button
                    class="rail-btn"
                    class:active=ssh_active
                    id="rail-ssh"
                    title="Remote (SSH)"
                    aria-label="Remote (SSH)"
                    hidden=hidden("ssh")
                    on:click=move |_| store.show_pane("ssh")
                >{icon_view("server", "")}</button>
                <button
                    class="rail-btn"
                    class:active=search_active
                    id="rail-search"
                    hidden=hidden("search")
                    title="Search & Commands (Ctrl+K)"
                    aria-label="Search and commands"
                    on:click=move |_| store.open_search()
                >{icon_view("search", "")}</button>
                <button
                    class="rail-btn"
                    id="rail-new-note"
                    hidden=hidden("new-note")
                    title="New Note (Ctrl+N)"
                    aria-label="New note"
                    on:click=move |_| {
                        if let Some((root, dir)) = current_folder_target(store) {
                            spawn(async move { store.new_note(root, &dir).await });
                        } else {
                            spawn(async move { store.add_root().await });
                        }
                    }
                >{icon_view("plus", "")}</button>
                <button
                    class="rail-btn"
                    class:active=db_active
                    id="rail-folder-db"
                    hidden=hidden("folder-db")
                    title="Folder Database View"
                    aria-label="Folder database view"
                    on:click=move |_| {
                        let cur_mode = storage_get("ndFolderMode").unwrap_or_default();
                        if cur_mode.is_empty() || cur_mode == "files" {
                            storage_set("ndFolderMode", "table");
                        }
                        if let Some((root, dir)) = current_folder_target(store) {
                            store.reveal_in_tree(root, &dir);
                            spawn(async move { store.open_entry(root, &dir, None).await });
                        } else {
                            spawn(async move { store.add_root().await });
                        }
                    }
                >
                    <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" inner_html=TABLE_PATHS></svg>
                </button>
                <button
                    class="rail-btn"
                    class:active=graph_active
                    id="rail-graph"
                    hidden=hidden("graph")
                    title="Knowledge Graph"
                    aria-label="Knowledge graph"
                    on:click=move |_| {
                        store.viewer_class.set("viewer kind-graph".into());
                        store.main.set(MainView::Graph);
                    }
                >
                    <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" inner_html=GRAPH_PATHS></svg>
                </button>
                <button
                    class="rail-btn"
                    id="rail-icons"
                    title="Show or hide sidebar icons"
                    aria-label="Show or hide sidebar icons"
                    on:click=move |ev: web_sys::MouseEvent| rail_icons_menu(store, ev.client_x() as f64, ev.client_y() as f64)
                >{icon_view("sliders", "")}</button>
            </div>
            <div class="rail-spacer"></div>
            <div class="rail-group">
                <button
                    class="rail-btn"
                    id="rail-theme"
                    title=move || if is_dark() { "Switch to Light theme" } else { "Switch to Dark theme" }
                    aria-label="Toggle theme"
                    on:click=move |_| {
                        let next = if store.theme.get_untracked() == "dark" { "light" } else { "dark" };
                        store.config.update(|c| c.theme = next.to_string());
                        store.apply_theme();
                        spawn(async move {
                            let _ = crate::tauri::invoke_unit("set_settings", &serde_json::json!({"theme": next})).await;
                        });
                    }
                >
                    <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"
                        inner_html=move || if is_dark() { SUN_PATHS } else { MOON_PATHS }></svg>
                </button>
                <button
                    class="rail-btn"
                    id="rail-settings"
                    title="Settings"
                    aria-label="Settings"
                    on:click=move |_| spawn(async move { store.open_settings().await })
                >
                    <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" inner_html=SETTINGS_PATHS></svg>
                </button>
            </div>
        </nav>
    }
}

/// Rail buttons that can be hidden: (id, label).
const RAIL_ITEMS: &[(&str, &str)] = &[
    ("files", "Files"),
    ("git", "Source control"),
    ("ssh", "Remote (SSH)"),
    ("search", "Search"),
    ("new-note", "New note"),
    ("folder-db", "Folder database view"),
    ("graph", "Knowledge graph"),
];

/// Menu of the rail-icons button: tick an icon to show it, untick to hide it.
fn rail_icons_menu(store: Store, x: f64, y: f64) {
    let items = RAIL_ITEMS
        .iter()
        .map(|&(id, label)| {
            let shown = !store.rail_hidden.with_untracked(|h| h.iter().any(|x| x == id));
            let text = format!("{} {label}", if shown { "\u{2713}" } else { "\u{2003}" });
            crate::dialogs::CtxItem::new(&text, "", move || {
                store.rail_hidden.update(|h| {
                    if let Some(i) = h.iter().position(|x| x == id) {
                        h.remove(i);
                    } else {
                        h.push(id.to_string());
                    }
                });
                crate::util::storage_set("ndRailHidden", &store.rail_hidden.with_untracked(|h| h.join(",")));
            })
        })
        .collect();
    crate::util::context_menu(x, y, items);
}

/// `rowTarget` of app.js: the entry a row element stands for.
pub fn row_target(row: &web_sys::Element) -> Target {
    Target {
        root: attr(row, "data-root").parse().unwrap_or(0),
        path: attr(row, "data-path"),
        is_dir: attr(row, "data-dir") == "1",
        kind: attr(row, "data-kind"),
    }
}

pub fn count_files(nodes: &[Node]) -> usize {
    nodes.iter().map(|n| if n.is_dir { n.children.as_deref().map_or(0, count_files) } else { 1 }).sum()
}

// ------------------------------------------------------------------ sidebar shell

#[component]
pub fn Sidebar() -> impl IntoView {
    let store = crate::state::use_store();
    view! {
        <aside id="sidebar">
            <div class="side-head">
                <div class="brand"><img src="icon.png" alt=""/><span>"NoteDeck"</span></div>
                <div class="side-head-actions">
                    <button id="btn-graph-view" class="icon-btn" title="Link Graph" on:click=move |_| {
                        store.viewer_class.set("viewer kind-graph".into());
                        store.main.set(crate::state::MainView::Graph);
                    }>
                        <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" inner_html=r##"<circle cx="6" cy="18" r="2.5"/><circle cx="18" cy="6" r="2.5"/><circle cx="18" cy="18" r="2.5"/><path d="M8.1 16.2 15.9 7.8M8.5 18h7M18 8.5v7"/>"##></svg>
                    </button>
                    <button id="btn-collapse-sidebar" class="icon-btn" title="Toggle sidebar (Ctrl+\\)" on:click=move |_| store.toggle_sidebar()>
                        {icon_view("panelLeft", "")}
                    </button>
                    <button id="btn-settings" class="icon-btn" title="Settings" on:click=move |_| spawn(async move { store.open_settings().await })>
                        <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" inner_html=SETTINGS_PATHS></svg>
                    </button>
                </div>
            </div>
            <button id="search-trigger" class="search-trigger" on:click=move |_| store.open_search()>
                <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" inner_html=r##"<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>"##></svg>
                <span>"Search"</span><kbd>"Ctrl K"</kbd>
            </button>
            <div id="side-scroll" hidden=move || store.side_pane.with(|p| p != "files")>
                <Overview/>
                <section class="side-section" id="sec-libs">
                    <h3>"Libraries"
                        <span class="side-h3-actions">
                            <button id="btn-open-file" class="icon-btn small" title="Open file (Ctrl+O)" on:click=move |_| spawn(async move { store.open_file().await })>
                                {icon_view("file", "")}
                            </button>
                        </span>
                    </h3>
                    // With no library yet, the list itself offers these (see `Trees`).
                    <div class="lib-add" hidden=move || store.config.with(|c| c.roots.is_empty())>
                        <button id="btn-add-root" class="btn small" title="Open a folder on this computer (Ctrl+Shift+O)" on:click=move |_| spawn(async move { store.add_root().await })>
                            {icon_view("folderOpen", "")}"Open folder"
                        </button>
                        <button id="btn-add-remote" class="btn small" title="Open a folder on another computer over SSH" on:click=move |_| store.show_ssh_panel()>
                            {icon_view("server", "")}"Over SSH"
                        </button>
                    </div>
                    <div id="trees" tabindex="0"
                        on:click=move |ev| tree_click(store, ev.into())
                        on:contextmenu=move |ev| {
                            let e: web_sys::Event = ev.clone().into();
                            if let Some(row) = closest(&e, ".row") {
                                ev.prevent_default();
                                store.entry_menu(ev.client_x() as f64, ev.client_y() as f64, row_target(&row), false);
                            }
                        }
                        on:keydown=move |ev| tree_keydown(store, ev)
                        on:pointerdown=move |ev| drag_pointerdown(store, ev)
                    ><Trees/></div>
                </section>
            </div>
            <div id="side-git" class="side-pane" hidden=move || store.side_pane.with(|p| p != "git")>
                <crate::git_panel::GitPanel/>
            </div>
            <div id="side-ssh" class="side-pane" hidden=move || store.side_pane.with(|p| p != "ssh")>
                <crate::ssh_panel::SshPanel/>
            </div>
        </aside>
        <Resizer/>
    }
}

fn open_row(store: Store, t: Target) {
    store.reveal_in_tree(t.root, &t.path);
    spawn(async move { store.open_entry(t.root, &t.path, None).await });
}

#[component]
fn Overview() -> impl IntoView {
    let store = crate::state::use_store();
    let fav_collapsed = RwSignal::new(false);
    let rec_collapsed = RwSignal::new(false);
    let tag_collapsed = RwSignal::new(false);
    let favorites = Memo::new(move |_| store.overview.with(|o| o.favorites.clone()));
    let recent = Memo::new(move |_| store.overview.with(|o| o.recent.iter().take(8).cloned().collect::<Vec<_>>()));
    let tags = Memo::new(move |_| store.overview.with(|o| o.tags.clone()));

    let item = move |e: Entry| {
        let title = format!("{} / {}", store.root_name(e.root), e.path);
        view! {
            <li><div class="row flat" data-root=e.root data-path=e.path.clone() data-dir=if e.kind == "folder" { "1" } else { "0" } data-kind=e.kind.clone() title=title>
                {kind_icon_static(&e.kind)}<span class="label">{e.name.clone()}</span>
            </div></li>
        }
    };
    let click = move |ev: web_sys::MouseEvent| {
        let e: web_sys::Event = ev.into();
        if let Some(row) = closest(&e, ".row") {
            open_row(store, row_target(&row));
        }
    };
    let ctx = move |ev: web_sys::MouseEvent| {
        let e: web_sys::Event = ev.clone().into();
        if let Some(row) = closest(&e, ".row") {
            ev.prevent_default();
            store.entry_menu(ev.client_x() as f64, ev.client_y() as f64, row_target(&row), false);
        }
    };
    let h3_click = move |sig: RwSignal<bool>| {
        move |ev: web_sys::MouseEvent| {
            let e: web_sys::Event = ev.into();
            if closest(&e, "button").is_none() {
                sig.update(|c| *c = !*c);
            }
        }
    };
    view! {
        <section class="side-section" id="sec-fav" class:collapsed=move || fav_collapsed.get() hidden=move || favorites.with(|f| f.is_empty())
            on:click=click on:contextmenu=ctx>
            <h3 data-collapse on:click=h3_click(fav_collapsed)>"Favorites"</h3>
            <ul>{move || favorites.get().into_iter().map(item).collect_view()}</ul>
        </section>
        <section class="side-section" id="sec-recent" class:collapsed=move || rec_collapsed.get() hidden=move || recent.with(|f| f.is_empty())
            on:click=click on:contextmenu=ctx>
            <h3 data-collapse on:click=h3_click(rec_collapsed)>"Recent"</h3>
            <ul>{move || recent.get().into_iter().map(item).collect_view()}</ul>
        </section>
        <section class="side-section" id="sec-tags" class:collapsed=move || tag_collapsed.get() hidden=move || tags.with(|f| f.is_empty())>
            <h3 data-collapse on:click=h3_click(tag_collapsed)>"Tags"</h3>
            <div class="tag-cloud">
                {move || tags.get().into_iter().map(|(t, n)| {
                    let t2 = t.clone();
                    let t3 = t.clone();
                    view! {
                        <button class="tag" data-tag=t.clone()
                            class:active=move || store.current.with(|c| matches!(c, Some(Current::Tag(x)) if *x == t2))
                            on:click=move |_| { let t = t3.clone(); spawn(async move { store.open_tag(&t).await }) }>
                            {format!("#{t}")}" "<small>{n}</small>
                        </button>
                    }
                }).collect_view()}
            </div>
        </section>
    }
}

// ------------------------------------------------------------------ trees

#[component]
fn TreeRows(root: u32, nodes: Vec<Node>, depth: u32) -> AnyView {
    let store = crate::state::use_store();
    nodes
        .into_iter()
        .map(|n| {
            let k = key(root, &n.path);
            let is_dir = n.is_dir;
            let kc = k.clone();
            let is_open = Memo::new(move |_| is_dir && store.expanded.with(|e| e.contains(&kc)));
            let (k2, k3) = (k.clone(), k.clone());
            let active = move || store.current.with(|c| c.as_ref().and_then(Current::key).as_deref() == Some(k2.as_str()));
            let kb = move || store.kb_focus.with(|f| *f == k3);
            let kind = n.kind.clone();
            let children = n.children.clone().unwrap_or_default();
            view! {
                <li>
                    <div class="row" class:active=active class=("kb-focus", kb)
                        data-root=root data-path=n.path.clone() data-dir=if is_dir { "1" } else { "0" } data-kind=n.kind.clone()
                        style=format!("--depth:{depth}") title=n.name.clone()>
                        <span class="twisty" class:open=move || is_open.get() class:none=!is_dir>
                            {is_dir.then(|| icon_view("chevron", ""))}
                        </span>
                        {kind_icon_view(kind, move || is_open.get())}
                        <span class="label">{n.name.clone()}</span>
                    </div>
                    {move || (is_open.get() && !children.is_empty()).then(|| {
                        view! { <ul><TreeRows root=root nodes=children.clone() depth=depth + 1/></ul> }
                    })}
                </li>
            }
        })
        .collect_view()
        .into_any()
}

#[component]
fn Trees() -> impl IntoView {
    let store = crate::state::use_store();
    let roots = Memo::new(move |_| store.config.with(|c| c.roots.clone()));
    move || {
        let list = roots.get();
        if list.is_empty() {
            return view! {
                <div class="side-empty">"No library yet."<br/>
                    <div class="side-empty-actions">
                        <button class="btn small primary" id="side-add-root" on:click=move |_| spawn(async move { store.add_root().await })>
                            {icon_view("folderOpen", "")}" Open Folder\u{2026}"
                        </button>
                        <button class="btn small" id="side-open-file" on:click=move |_| spawn(async move { store.open_file().await })>
                            {icon_view("file", "")}" Open File\u{2026}"
                        </button>
                        <button class="btn small" id="side-add-remote" on:click=move |_| store.show_ssh_panel()>
                            {icon_view("server", "")}" Open over SSH\u{2026}"
                        </button>
                    </div>
                </div>
            }
            .into_any();
        }
        list.into_iter()
            .map(|r| {
                let id = r.id;
                let rk = key(id, "");
                let (rk2, rk3) = (rk.clone(), rk);
                let nodes = Memo::new(move |_| store.trees.with(|t| t.get(&id).cloned().unwrap_or_default()));
                let open = Memo::new(move |_| !store.collapsed_roots.with(|c| c.contains(&id)));
                let active = move || store.current.with(|c| c.as_ref().and_then(Current::key).as_deref() == Some(rk2.as_str()));
                let kb = move || store.kb_focus.with(|f| *f == rk3);
                view! {
                    <div class="tree-root">
                        <div class="row root-row" class:active=active class=("kb-focus", kb) data-root=id data-path="" data-dir="1" data-kind="folder" title=r.path.clone()>
                            <span class="twisty" class:open=move || open.get()>{icon_view("chevron", "")}</span>
                            {icon_view("library", "")}<span class="label">{r.name.clone()}</span>
                            <span class="count">{move || nodes.with(|n| count_files(n))}</span>
                        </div>
                        {move || open.get().then(|| view! { <ul><TreeRows root=id nodes=nodes.get() depth=1/></ul> })}
                    </div>
                }
            })
            .collect_view()
            .into_any()
    }
}

fn tree_click(store: Store, e: web_sys::Event) {
    if store.just_dragged.get_value() {
        return;
    }
    let Some(row) = closest(&e, ".row") else { return };
    let t = row_target(&row);
    store.kb_focus.set(key(t.root, &t.path));
    if t.is_dir && closest(&e, ".twisty").is_some() {
        store.toggle_folder(t.root, &t.path);
        return;
    }
    if t.is_dir {
        let k = key(t.root, &t.path);
        if store.is_current(t.root, &t.path) || t.path.is_empty() {
            store.toggle_folder(t.root, &t.path);
        } else if !store.expanded.with_untracked(|x| x.contains(&k)) {
            store.expanded.update(|x| {
                x.insert(k);
            });
            store.save_expanded();
        }
    }
    spawn(async move { store.open_entry(t.root, &t.path, None).await });
}

fn tree_keydown(store: Store, ev: web_sys::KeyboardEvent) {
    let k = ev.key();
    if !["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Enter"].contains(&k.as_str()) {
        return;
    }
    let Some(container) = crate::util::by_id("trees") else { return };
    let list = container.query_selector_all(".row").ok();
    let rows: Vec<web_sys::Element> = list
        .map(|l| (0..l.length()).filter_map(|i| l.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok())).collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return;
    }
    let kb = store.kb_focus.get_untracked();
    let key_of = |r: &web_sys::Element| key(attr(r, "data-root").parse().unwrap_or(0), &attr(r, "data-path"));
    let idx = rows
        .iter()
        .position(|r| key_of(r) == kb)
        .or_else(|| rows.iter().position(|r| r.class_list().contains("active")))
        .unwrap_or(0);
    let set_focus = |row: Option<&web_sys::Element>| {
        if let Some(row) = row {
            store.kb_focus.set(key_of(row));
            scroll_nearest(row);
        }
    };
    let row = &rows[idx];
    let t = row_target(row);
    match k.as_str() {
        "ArrowDown" => {
            ev.prevent_default();
            set_focus(rows.get((idx + 1).min(rows.len() - 1)));
        }
        "ArrowUp" => {
            ev.prevent_default();
            set_focus(rows.get(idx.saturating_sub(1)));
        }
        "ArrowRight" => {
            ev.prevent_default();
            if !t.is_dir {
                return;
            }
            if !store.is_folder_open(t.root, &t.path) {
                store.toggle_folder(t.root, &t.path);
            } else {
                set_focus(rows.get(idx + 1));
            }
        }
        "ArrowLeft" => {
            ev.prevent_default();
            if t.is_dir && store.is_folder_open(t.root, &t.path) {
                store.toggle_folder(t.root, &t.path);
            } else if !t.path.is_empty() {
                let pp = parent_path(&t.path).to_string();
                let parent = rows.iter().find(|r| attr(r, "data-root") == t.root.to_string() && attr(r, "data-path") == pp);
                set_focus(parent);
            }
        }
        "Enter" => {
            ev.prevent_default();
            spawn(async move { store.open_entry(t.root, &t.path, None).await });
        }
        _ => {}
    }
}

// ------------------------------------------------------------------ drag to move

struct Drag {
    ghost: Option<web_sys::HtmlElement>,
    target: Option<web_sys::Element>,
}

/// Pointer-down on a sidebar tree / folder list row: after 6px of movement a ghost follows the
/// pointer and the folder under it becomes the drop target (same library or across libraries).
pub fn drag_pointerdown(store: Store, ev: web_sys::PointerEvent) {
    if ev.button() != 0 {
        return;
    }
    let e: web_sys::Event = ev.clone().into();
    let Some(row) = closest(&e, "[data-path]") else { return };
    if attr(&row, "data-path").is_empty() {
        return;
    }
    let src = row_target(&row);
    let (sx, sy) = (ev.client_x() as f64, ev.client_y() as f64);
    let st = Rc::new(RefCell::new(Drag { ghost: None, target: None }));
    let Some(win) = web_sys::window() else { return };
    let win_t: web_sys::EventTarget = win.clone().into();
    let handles: Rc<RefCell<Vec<crate::util::Listener>>> = Rc::new(RefCell::new(Vec::new()));

    let st_m = st.clone();
    let src_m = src.clone();
    let mv = add_listener(&win_t, "pointermove", move |e| {
        let Ok(pe) = e.dyn_into::<web_sys::PointerEvent>() else { return };
        let (x, y) = (pe.client_x() as f64, pe.client_y() as f64);
        let mut d = st_m.borrow_mut();
        if d.ghost.is_none() {
            if ((x - sx).powi(2) + (y - sy).powi(2)).sqrt() < 6.0 {
                return;
            }
            let g = document().create_element("div").ok().and_then(|g| g.dyn_into::<web_sys::HtmlElement>().ok());
            if let Some(g) = g {
                g.set_class_name("drag-ghost");
                g.set_inner_html(&kind_icon(&src_m.kind, false));
                if let Ok(span) = document().create_element("span") {
                    span.set_text_content(Some(base_name(&src_m.path)));
                    let _ = g.append_child(&span);
                }
                if let Some(b) = document().body() {
                    let _ = b.append_child(&g);
                }
                body_class("is-dragging", true);
                d.ghost = Some(g);
            }
        }
        if let Some(g) = &d.ghost {
            let _ = g.style().set_property("transform", &format!("translate({}px, {}px)", x + 14.0, y + 10.0));
        }
        let el = document().element_from_point(x as f32, y as f32).and_then(|e| e.closest("[data-dir=\"1\"]").ok().flatten());
        let ok = el.as_ref().is_some_and(|el| {
            let same_root = attr(el, "data-root") == src_m.root.to_string();
            let p = attr(el, "data-path");
            !same_root || (p != src_m.path && !p.starts_with(&format!("{}/", src_m.path)) && p != parent_path(&src_m.path))
        });
        let next = if ok { el } else { None };
        if next != d.target {
            if let Some(t) = &d.target {
                let _ = t.class_list().remove_1("drop-target");
            }
            if let Some(t) = &next {
                let _ = t.class_list().add_1("drop-target");
            }
            d.target = next;
        }
    });
    handles.borrow_mut().push(mv);

    let handles_u = handles.clone();
    let up = add_listener(&win_t, "pointerup", move |_| {
        for h in handles_u.borrow_mut().drain(..) {
            h.remove();
        }
        let (ghost, target) = {
            let mut d = st.borrow_mut();
            (d.ghost.take(), d.target.take())
        };
        let Some(g) = ghost else { return };
        g.remove();
        body_class("is-dragging", false);
        store.just_dragged.set_value(true);
        timeout(50, move || store.just_dragged.set_value(false));
        if let Some(t) = target {
            let _ = t.class_list().remove_1("drop-target");
            let dest_root: u32 = attr(&t, "data-root").parse().unwrap_or(0);
            let dest_dir = attr(&t, "data-path");
            let src = src.clone();
            spawn(async move {
                if dest_root == src.root {
                    store.move_entry(src.root, &src.path, &dest_dir).await;
                } else {
                    store.move_entry_cross_root(src.root, &src.path, dest_root, &dest_dir).await;
                }
            });
        }
    });
    handles.borrow_mut().push(up);
}

// ------------------------------------------------------------------ resizer

#[component]
fn Resizer() -> impl IntoView {
    let store = crate::state::use_store();
    view! {
        <div id="resizer" on:pointerdown=move |ev: web_sys::PointerEvent| {
            let Some(el) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
            let _ = el.set_pointer_capture(ev.pointer_id());
            body_class("resizing", true);
            let et: web_sys::EventTarget = el.clone().into();
            let handles: Rc<RefCell<Vec<crate::util::Listener>>> = Rc::new(RefCell::new(Vec::new()));
            let mv = add_listener(&et, "pointermove", move |e| {
                let Ok(pe) = e.dyn_into::<web_sys::PointerEvent>() else { return };
                let w = (pe.client_x() as u32).clamp(180, 540);
                set_root_var("--sidebar-w", &format!("{w}px"));
                store.config.update(|c| c.sidebar_width = w);
            });
            handles.borrow_mut().push(mv);
            let h2 = handles.clone();
            let up = add_listener(&et, "pointerup", move |_| {
                for h in h2.borrow_mut().drain(..) {
                    h.remove();
                }
                body_class("resizing", false);
                let w = store.config.with_untracked(|c| c.sidebar_width);
                spawn(async move {
                    let _ = crate::tauri::invoke_unit("set_settings", &serde_json::json!({"sidebarWidth": w})).await;
                });
            });
            handles.borrow_mut().push(up);
        }></div>
    }
}

// ------------------------------------------------------------------ OS drag and drop

#[derive(Deserialize, Default)]
struct DropPayload {
    #[serde(default)]
    paths: Vec<String>,
}

impl Store {
    /// Tauri's drag-and-drop events (what `getCurrentWebview().onDragDropEvent` wraps).
    pub async fn bind_os_drop(self) {
        let label = move |s: Store| match s.drop_target() {
            Some((root, path)) => format!("{}{}", s.root_name(root), if path.is_empty() { String::new() } else { format!(" / {path}") }),
            None => "a new library".to_string(),
        };
        let _ = listen_here("tauri://drag-enter", move |_| self.drop_overlay.set(Some(label(self)))).await;
        let _ = listen_here("tauri://drag-over", move |_| {
            if self.drop_overlay.get_untracked().is_none() {
                self.drop_overlay.set(Some(label(self)));
            }
        })
        .await;
        let _ = listen_here("tauri://drag-leave", move |_| self.drop_overlay.set(None)).await;
        let _ = listen_here("tauri://drag-drop", move |p| {
            self.drop_overlay.set(None);
            let paths = serde_wasm_bindgen::from_value::<DropPayload>(p).unwrap_or_default().paths;
            if paths.is_empty() {
                return;
            }
            match self.drop_target() {
                None => {
                    if paths.len() == 1 {
                        let path = paths[0].clone();
                        spawn(async move {
                            match crate::tauri::invoke::<_, notedeck_types::Root>("add_root", &serde_json::json!({"path": path})).await {
                                Ok(r) => {
                                    self.refresh_all().await;
                                    self.open_entry(r.id, "", None).await;
                                }
                                Err(e) => toast_err(e),
                            }
                        });
                    }
                }
                Some((root, dir)) => spawn(async move { self.import_paths(root, &dir, paths).await }),
            }
        })
        .await;
    }
}

#[component]
pub fn DropOverlay() -> impl IntoView {
    let store = crate::state::use_store();
    view! {
        <div id="drop-overlay" class:show=move || store.drop_overlay.with(|o| o.is_some())>
            <div>"Drop to import into "<b>{move || store.drop_overlay.get().unwrap_or_default()}</b></div>
        </div>
    }
}
