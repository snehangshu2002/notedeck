//! Sidebar (port of the sidebar parts of `ui/app.js`): brand header, search trigger, Favorites /
//! Recent / Tags, folder trees with keyboard navigation, drag-to-move, context menus, the
//! resizer and OS drag-and-drop import. Markup matches the JS UI so `app.css` applies as is.
//!
//! The tree rows are fine-grained reactive (each folder's child list depends only on its own
//! open state), which gives the same targeted updates as the JS `setFolderOpen`/`setActiveRow`.
//! Click, context-menu, keyboard and drag handling is delegated on `#trees`, as in app.js.

use std::cell::RefCell;
use std::rc::Rc;

use leptos::prelude::*;
use notedeck_types::shortcuts::names;
use notedeck_types::{Entry, Node};
use serde::Deserialize;
use wasm_bindgen::JsCast;

use crate::files::dots;
use crate::state::{key, Current, MainView, Store, Target};
use crate::image_drop;
use crate::tauri::listen_here;
use crate::util::{
    add_listener, attr, base_name, body_class, closest, document, entry_display_name, icon_view, kind_icon, kind_icon_view,
    icon, parent_path, by_id, query, scroll_nearest, shown_path, set_root_var, spawn, storage_get, storage_set, timeout, toast, toast_err,
};
use crate::actions::Shown;
use crate::dialogs::{context_menu, CtxItem};
use crate::folder_views::FolderMode;

const GRAPH_PATHS: &str = r##"<circle cx="6" cy="18" r="2.5"/><circle cx="18" cy="6" r="2.5"/><circle cx="18" cy="18" r="2.5"/><path d="M8.1 16.2 15.9 7.8M8.5 18h7M18 8.5v7"/>"##;
const SIDEBAR_DEFAULT: u32 = 290;
/// Recent files listed in the sidebar; the search palette and the home screen show more.
const RECENT_SHOWN: usize = 5;

const TABLE_PATHS: &str = r##"<rect x="3" y="3" width="18" height="18" rx="2"/><path d="M3 9h18M9 9v12M3 15h18"/>"##;

pub fn current_folder_target(store: Store) -> Option<(u32, String)> {
    store.drop_target()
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
    let db_active = move || matches!(store.main.get(), MainView::Folder) && store.folder_mode.get() != FolderMode::Files;
    let graph_active = move || matches!(store.main.get(), MainView::Graph);

    view! {
        <nav id="activity-rail" class="activity-rail" aria-label="Activity">
            <div class="rail-group">
                <button
                    class="rail-btn"
                    class:active=move || matches!(store.main.get(), MainView::Home)
                    id="rail-home"
                    title="Home"
                    aria-label="Home"
                    on:click=move |_| spawn(async move {
                        if store.confirm_leave().await {
                            store.show_home();
                        }
                    })
                >{icon_view("home", "")}</button>
                <button
                    class="rail-btn"
                    class:active=files_active
                    id="rail-files"
                    title=move || store.tip("Files", "toggle-sidebar")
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
                    id="rail-today"
                    hidden=hidden("today")
                    title=move || store.tip("Today's note", "today")
                    aria-label="Today's note"
                    on:click=move |_| spawn(async move { store.open_today().await })
                >{icon_view("note", "")}</button>
                <button
                    class="rail-btn"
                    class:active=db_active
                    id="rail-folder-db"
                    hidden=hidden("folder-db")
                    title="Folder as a table or gallery"
                    aria-label="Folder database view"
                    on:click=move |_| {
                        if db_active() {
                            store.set_folder_mode(FolderMode::Files);
                            return;
                        }
                        let Some((root, dir)) = current_folder_target(store) else {
                            spawn(async move { store.need_folder().await });
                            return;
                        };
                        if store.folder_mode.get_untracked() == FolderMode::Files {
                            store.set_folder_mode(FolderMode::Table);
                        }
                        store.reveal_in_tree(root, &dir);
                        spawn(async move { store.open_entry(root, &dir, None).await });
                    }
                >
                    <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" inner_html=TABLE_PATHS></svg>
                </button>
                <button
                    class="rail-btn"
                    class:active=graph_active
                    id="rail-graph"
                    hidden=hidden("graph")
                    title="Link graph"
                    aria-label="Link graph"
                    on:click=move |_| spawn(async move { store.open_graph().await })
                >
                    <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" inner_html=GRAPH_PATHS></svg>
                </button>
                <button
                    class="rail-btn"
                    class:active=move || matches!(store.main.get(), MainView::Tasks)
                    id="rail-tasks"
                    hidden=hidden("tasks")
                    title="Tasks"
                    aria-label="Tasks"
                    on:click=move |_| spawn(async move { store.open_tasks().await })
                    inner_html=icon("check", "")
                ></button>
                <button
                    class="rail-btn"
                    class:active=move || matches!(store.main.get(), MainView::Calendar)
                    id="rail-calendar"
                    hidden=hidden("calendar")
                    title="Calendar"
                    aria-label="Calendar"
                    on:click=move |_| spawn(async move { store.open_calendar().await })
                    inner_html=icon("calendar", "")
                ></button>
            </div>
            <div class="rail-spacer"></div>
            <div class="rail-group">
                <crate::updates::RailUpdate/>
                <div class="rail-sep"></div>
                <button class="rail-btn" id="rail-favorites" title="Favorites" aria-label="Favorites" aria-haspopup="menu" hidden=hidden("favorites")
                    on:click=move |ev| rail_list(store, &ev, RailList::Favorites)>{icon_view("star", "")}</button>
                <button class="rail-btn" id="rail-recent" title="Recent files" aria-label="Recent files" aria-haspopup="menu" hidden=hidden("recent")
                    on:click=move |ev| rail_list(store, &ev, RailList::Recent)>{icon_view("clock", "")}</button>
                <button class="rail-btn" id="rail-tags" title="Tags" aria-label="Tags" aria-haspopup="menu" hidden=hidden("tags")
                    on:click=move |ev| rail_list(store, &ev, RailList::Tags)>{icon_view("tag", "")}</button>
                <button
                    class="rail-btn"
                    id="rail-icons"
                    title="Show or hide sidebar icons"
                    aria-label="Show or hide sidebar icons"
                    on:click=move |ev: web_sys::MouseEvent| rail_icons_menu(store, ev.client_x() as f64, ev.client_y() as f64)
                >{icon_view("sliders", "")}</button>
                <button class="rail-btn" id="rail-theme" aria-label="Toggle theme"
                    title=move || if is_dark() { "Switch to the light theme" } else { "Switch to the dark theme" }
                    on:click=move |_| {
                        let next = if store.theme.get_untracked() == "dark" { "light" } else { "dark" };
                        store.config.update(|c| c.theme = next.to_string());
                        store.apply_theme();
                        spawn(async move {
                            let _ = crate::tauri::invoke_unit("set_settings", &serde_json::json!({"theme": next})).await;
                        });
                    }>{move || icon_view(if is_dark() { "sun" } else { "moon" }, "")}</button>
                <button class="rail-btn" id="rail-settings" title="Settings" aria-label="Settings"
                    on:click=move |_| spawn(async move { store.open_settings().await })>{icon_view("gear", "")}</button>
            </div>
        </nav>
    }
}

/// Rail buttons that can be hidden: (id, label).
const RAIL_ITEMS: &[(&str, &str)] = &[
    ("files", "Files"),
    ("git", "Source control"),
    ("ssh", "Remote (SSH)"),
    ("today", "Today's note"),
    ("folder-db", "Folder as a table"),
    ("graph", "Link graph"),
    ("tasks", "Tasks"),
    ("calendar", "Calendar"),
    ("favorites", "Favorites"),
    ("recent", "Recent files"),
    ("tags", "Tags"),
];

#[derive(Clone, Copy)]
enum RailList {
    Favorites,
    Recent,
    Tags,
}

/// Menu beside a rail button with the favorites, recent files or tags, so they are at hand
/// while the sidebar is hidden too.
fn rail_list(store: Store, ev: &web_sys::MouseEvent, list: RailList) {
    const MOST: usize = 20;
    let Some(r) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).map(|e| e.get_bounding_client_rect()) else { return };
    let entries = |list: &[Entry], icon: &'static str| {
        list.iter()
            .take(MOST)
            .map(|e| {
                let (root, path) = (e.root, e.path.clone());
                CtxItem::new(entry_display_name(&e.name, e.kind == "folder"), icon, move || {
                    let path = path.clone();
                    store.reveal_in_tree(root, &path);
                    spawn(async move { store.open_entry(root, &path, None).await });
                })
            })
            .collect::<Vec<_>>()
    };
    let (items, none) = store.overview.with_untracked(|o| match list {
        RailList::Favorites => (entries(&o.favorites, "star"), "No favorites yet. The star above a file adds it."),
        RailList::Recent => (entries(&o.recent, "clock"), "No recent files yet"),
        RailList::Tags => {
            let tags = o.tags.iter().take(MOST).map(|(t, n)| {
                let t = t.clone();
                CtxItem::new(&format!("#{t} ({n})"), "tag", move || {
                    let t = t.clone();
                    spawn(async move { store.open_tag(&t).await });
                })
            });
            (tags.collect(), "No tags yet. Add one under the tabs of an open file.")
        }
    });
    if items.is_empty() {
        toast(none, "info");
        return;
    }
    context_menu(r.right() + 6.0, r.top(), items);
}

/// Menu of the rail-icons button: tick an icon to show it, untick to hide it.
fn rail_icons_menu(store: Store, x: f64, y: f64) {
    let items = RAIL_ITEMS
        .iter()
        .map(|&(id, label)| {
            let shown = !store.rail_hidden.with_untracked(|h| h.iter().any(|x| x == id));
            CtxItem::new(label, "", move || {
                store.rail_hidden.update(|h| {
                    if let Some(i) = h.iter().position(|x| x == id) {
                        h.remove(i);
                    } else {
                        h.push(id.to_string());
                    }
                });
                crate::util::storage_set("ndRailHidden", &store.rail_hidden.with_untracked(|h| h.join(",")));
            })
            .checked(shown)
        })
        .collect();
    context_menu(x, y, items);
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
        <aside id="sidebar" on:pointermove=|_| hover(true) on:pointerleave=|_| hover(false)>
            <div class="side-head">
                <span class="side-title">{move || store.side_pane.with(|p| match p.as_str() { "git" => "Source control", "ssh" => "Remote (SSH)", _ => "Files" })}</span>
                <div class="side-head-actions">
                    <span class="side-h3-actions" hidden=move || store.side_pane.with(|p| p != "files")>
                        <button class="icon-btn small" id="btn-new-file" title=move || store.tip(names::NEW_FILE, "new-note") aria-label=names::NEW_FILE
                            on:click=move |_| store.new_file_here()>{icon_view("filePlus", "")}</button>
                        <button class="icon-btn small" id="btn-new-folder" title=move || store.tip(names::NEW_FOLDER, "new-folder") aria-label=names::NEW_FOLDER
                            on:click=move |_| store.new_folder_here()>{icon_view("folderPlus", "")}</button>
                        <button class="icon-btn small" id="btn-tree-filter" title="Filter files by name" aria-label="Filter files by name"
                            class:active=move || store.tree_filter_open.get()
                            on:click=move |_| store.toggle_tree_filter()>{icon_view("filter", "")}</button>
                        <button class="icon-btn small" id="btn-collapse-all" title="Collapse all folders" aria-label="Collapse all folders"
                            disabled=move || store.expanded.with(|e| e.is_empty())
                            on:click=move |_| store.collapse_all()>{icon_view("collapseAll", "")}</button>
                        <button class="icon-btn small" id="btn-tree-more" title="File list options" aria-label="File list options"
                            on:click=move |ev| {
                                let (x, y) = below(&ev);
                                context_menu(x, y, tree_options(store));
                            }>{icon_view("more", "")}</button>
                    </span>
                    <button id="btn-collapse-sidebar" class="icon-btn small" title=move || store.tip("Hide sidebar", "toggle-sidebar") aria-label="Hide sidebar" on:click=move |_| store.toggle_sidebar()>
                        {icon_view("panelLeft", "")}
                    </button>
                </div>
            </div>
            <div id="side-files" class="side-pane" hidden=move || store.side_pane.with(|p| p != "files")>
                <Overview/>
                <section class="side-section" id="sec-libs">
                    {move || store.tree_filter_open.get().then(|| view! { <TreeFilter/> })}
                    <div id="side-scroll">
                        <div id="trees" tabindex="0" aria-label="Files"
                            on:click=move |ev| tree_click(store, ev.into())
                            on:contextmenu=move |ev| {
                                let e: web_sys::Event = ev.clone().into();
                                if let Some(row) = closest(&e, ".row") {
                                    ev.prevent_default();
                                    tree_menu(store, &row, ev.client_x() as f64, ev.client_y() as f64);
                                }
                            }
                            on:keydown=move |ev| tree_keydown(store, ev)
                            on:pointerdown=move |ev| { kbd_mode(false); drag_pointerdown(store, ev) }
                        ><Trees/></div>
                    </div>
                </section>
                <TagSection/>
                <SideFoot/>
            </div>
            <div id="side-git" class="side-pane" hidden=move || store.side_pane.with(|p| p != "git")>
                <crate::git_panel::GitPanel/>
            </div>
            <div id="side-ssh" class="side-pane" hidden=move || store.side_pane.with(|p| p != "ssh")>
                <crate::ssh_panel::SshPanel/>
            </div>
            <crate::updates::UpdateCard/>
        </aside>
        <Resizer/>
    }
}

/// Position for a menu that drops down from the clicked button.
fn below(ev: &web_sys::MouseEvent) -> (f64, f64) {
    match ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
        Some(b) => {
            let r = b.get_bounding_client_rect();
            (r.left(), r.bottom() + 4.0)
        }
        None => (ev.client_x() as f64, ev.client_y() as f64),
    }
}

fn tree_options(store: Store) -> Vec<CtxItem> {
    let on = store.show_build.get_untracked();
    let mut items = vec![CtxItem::new("Show LaTeX build files", "", move || store.set_show_build(!on)).checked(on)];
    if let Some(Current::Entry { root, path, .. }) = store.current.get_untracked().filter(|c| !matches!(c, Current::Entry { path, .. } if path.is_empty())) {
        items.push(CtxItem::new("Go to the open file", "eye", move || {
            store.tree_filter.set(String::new());
            store.reveal_in_tree(root, &path);
            store.scroll_tree_to(root, &path);
        }));
    }
    items.push(CtxItem::sep());
    items.push(CtxItem::new(&dots(names::MANAGE_FOLDERS), "library", move || store.open_settings_at("libraries")));
    items
}

/// WebKit keeps `:hover` on the row that was under the pointer when the list scrolls or the
/// pointer leaves the window, so rows only show it after a real pointer movement.
fn hover(on: bool) {
    if let Some(el) = by_id("sidebar") {
        let _ = el.class_list().toggle_with_force("no-hover", !on);
    }
}

/// Outline the row the keyboard is on (not after mouse clicks).
fn kbd_mode(on: bool) {
    if let Some(el) = by_id("trees") {
        let _ = el.class_list().toggle_with_force("kbd", on);
    }
}

fn tree_row(root: u32, path: &str) -> Option<web_sys::Element> {
    let list = document().query_selector_all(&format!("#trees .row[data-root=\"{root}\"]")).ok()?;
    (0..list.length()).filter_map(|i| list.item(i)?.dyn_into::<web_sys::Element>().ok()).find(|r| attr(r, "data-path") == path)
}

impl Store {
    /// Bring the row of an entry into view, if it is not already, once the tree has updated.
    pub fn scroll_tree_to(self, root: u32, path: &str) {
        let path = path.to_string();
        timeout(30, move || {
            let (Some(row), Some(area)) = (tree_row(root, &path), by_id("side-scroll")) else { return };
            let (r, a) = (row.get_bounding_client_rect(), area.get_bounding_client_rect());
            if a.height() < 1.0 || (r.top() >= a.top() && r.bottom() <= a.bottom()) {
                return;
            }
            hover(false);
            let delta = r.top() - a.top() - (a.height() - r.height()) / 2.0;
            area.set_scroll_top(area.scroll_top() + delta as i32);
        });
    }

    pub fn collapse_all(self) {
        self.expanded.update(|e| e.clear());
        self.save_expanded();
    }

    pub fn toggle_tree_filter(self) {
        let open = !self.tree_filter_open.get_untracked();
        self.tree_filter.set(String::new());
        self.tree_filter_open.set(open);
        if open {
            timeout(0, || focus_el("#tree-filter"));
        }
    }
}

fn focus_el(selector: &str) {
    if let Some(el) = query(selector).and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = el.focus();
    }
}

#[component]
fn TreeFilter() -> impl IntoView {
    let store = crate::state::use_store();
    let timer = StoredValue::new_local(crate::util::Timer::new());
    view! {
        <div class="tree-filter">
            {icon_view("filter", "")}
            <input id="tree-filter" placeholder="Filter files" spellcheck="false" autocomplete="off" aria-label="Filter files by name"
                on:input=move |ev| {
                    let v = event_target_value(&ev);
                    timer.with_value(|t| t.set(100, move || {
                        store.tree_filter.set(v);
                        if let Some(area) = by_id("side-scroll") {
                            area.set_scroll_top(0);
                        }
                    }));
                }
                on:keydown=move |ev: web_sys::KeyboardEvent| match ev.key().as_str() {
                    "Escape" => {
                        ev.prevent_default();
                        ev.stop_propagation();
                        timer.with_value(|t| t.clear());
                        store.toggle_tree_filter();
                        focus_el("#trees");
                    }
                    "ArrowDown" | "Enter" => {
                        ev.prevent_default();
                        // Start on the first file found.
                        if let Some(row) = query("#trees .row[data-dir=\"0\"]") {
                            store.kb_focus.set(key(attr(&row, "data-root").parse().unwrap_or(0), &attr(&row, "data-path")));
                            focus_el("#trees");
                            kbd_mode(true);
                            if ev.key() == "Enter" {
                                let t = row_target(&row);
                                spawn(async move { store.open_entry(t.root, &t.path, None).await });
                            }
                        }
                    }
                    _ => {}
                }/>
            <button class="icon-btn small" title="Close filter (Esc)" aria-label="Close filter" on:click=move |_| store.toggle_tree_filter()>{icon_view("x", "")}</button>
        </div>
    }
}

/// Context menu of a tree row, which is outlined while the menu is open.
fn tree_menu(store: Store, row: &web_sys::Element, x: f64, y: f64) {
    let t = row_target(row);
    store.kb_focus.set(key(t.root, &t.path));
    kbd_mode(true);
    store.entry_menu(x, y, t, false);
}

fn open_row(store: Store, t: Target) {
    store.reveal_in_tree(t.root, &t.path);
    spawn(async move { store.open_entry(t.root, &t.path, None).await });
}

#[component]
fn Overview() -> impl IntoView {
    let store = crate::state::use_store();
    let favorites = Memo::new(move |_| store.overview.with(|o| o.favorites.clone()));
    let recent = Memo::new(move |_| store.overview.with(|o| o.recent.iter().take(RECENT_SHOWN).cloned().collect::<Vec<_>>()));

    // Two files of the same name (main.tex …) are told apart by their folder.
    let rows = move |list: Vec<Entry>, icon: &'static str| {
        let names: Vec<String> = list.iter().map(|e| entry_display_name(&e.name, e.kind == "folder").to_string()).collect();
        list.into_iter().map(|e| {
            let label = entry_display_name(&e.name, e.kind == "folder");
            let same = names.iter().filter(|n| n.as_str() == label).count() > 1;
            item(store, e, same, icon)
        }).collect_view()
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
    view! {
        <div id="side-overview">
            <div hidden=move || favorites.with(|f| f.is_empty()) on:click=click on:contextmenu=ctx>
                <SideSection id="sec-fav" title="Favorites" open=true count=Signal::derive(move || favorites.with(|f| f.len()))>
                    <ul>{move || rows(favorites.get(), "star")}</ul>
                </SideSection>
            </div>
            <div hidden=move || recent.with(|f| f.is_empty()) on:click=click on:contextmenu=ctx>
                <SideSection id="sec-recent" title="Recent" open=true count=Signal::derive(move || recent.with(|f| f.len()))>
                    <ul>{move || rows(recent.get(), "clock")}</ul>
                </SideSection>
            </div>
        </div>
    }
}

/// Tags stay below the tree.
#[component]
fn TagSection() -> impl IntoView {
    let store = crate::state::use_store();
    let tags = Memo::new(move |_| store.overview.with(|o| o.tags.clone()));
    view! {
        <div id="side-tags" hidden=move || tags.with(|f| f.is_empty())>
            <SideSection id="sec-tags" title="Tags" open=true count=Signal::derive(move || tags.with(|f| f.len()))>
                <div class="tag-cloud">
                    {move || tags.get().into_iter().map(|(t, n)| {
                        let t2 = t.clone();
                        let t3 = t.clone();
                        view! {
                            <button class="tag" data-tag=t.clone() title=format!("Files tagged #{t}")
                                class:active=move || store.current.with(|c| matches!(c, Some(Current::Tag(x)) if *x == t2))
                                on:click=move |_| { let t = t3.clone(); spawn(async move { store.open_tag(&t).await }) }>
                                {format!("#{t}")}" "<small>{n}</small>
                            </button>
                        }
                    }).collect_view()}
                </div>
            </SideSection>
        </div>
    }
}

/// Number of files in the library in use, and where it is.
#[component]
fn SideFoot() -> impl IntoView {
    let store = crate::state::use_store();
    let root = Memo::new(move |_| crate::toolbar::current_root(store));
    let files = Memo::new(move |_| root.get().and_then(|r| store.trees.with(|t| t.get(&r.id).map(|n| count_files(n)))));
    view! {
        <div class="side-foot" hidden=move || root.with(|r| r.is_none())>
            <span>{move || files.get().map(|n| format!("{} file{}", crate::util::locale_num(n as _), if n == 1 { "" } else { "s" }))}</span>
            <span>{move || root.with(|r| r.as_ref().map(|r| if r.is_ssh() { "SSH" } else { "Local" }))}</span>
        </div>
    }
}

fn item(store: Store, e: Entry, show_folder: bool, icon: &'static str) -> impl IntoView {
    let title = format!("{} / {}", store.root_name(e.root), e.path);
    let label = entry_display_name(&e.name, e.kind == "folder").to_string();
    let folder = show_folder.then(|| match parent_path(&e.path) {
        "" => store.root_name(e.root),
        d => base_name(d).to_string(),
    });
    let k = key(e.root, &e.path);
    let (icon_root, icon_path, is_dir) = (e.root, e.path.clone(), e.kind == "folder");
    let row_icon = Memo::new(move |_| (!is_dir).then(|| store.page_icon(icon_root, &icon_path)).flatten());
    view! {
        <li><div class="row flat" data-root=e.root data-path=e.path.clone() data-dir=if is_dir { "1" } else { "0" } data-kind=e.kind.clone() title=title
            class:current=move || store.current.with(|c| c.as_ref().and_then(Current::key).as_deref() == Some(k.as_str()))>
            {move || match row_icon.get() {
                Some(emoji) => view! { <span class="nd-page-icon-sm" aria-hidden="true">{emoji}</span> }.into_any(),
                None => icon_view(icon, &format!("side-{icon}")).into_any(),
            }}<span class="label">{label}{folder.map(|f| view! { " "<small>{f}</small> })}</span>
        </div></li>
    }
}

/// A sidebar section that folds away; whether it is open is remembered.
#[component]
fn SideSection(id: &'static str, title: &'static str, open: bool, count: Signal<usize>, children: Children) -> impl IntoView {
    let store_key = format!("ndSection:{id}");
    let open = RwSignal::new(storage_get(&store_key).map_or(open, |v| v == "1"));
    view! {
        <section class="side-section" id=id class:collapsed=move || !open.get()>
            <h3>
                <button class="side-toggle" aria-expanded=move || open.get().to_string() on:click=move |ev| {
                    ev.stop_propagation();
                    open.update(|o| *o = !*o);
                    storage_set(&store_key, if open.get_untracked() { "1" } else { "0" });
                }>
                    <span class="twisty" class:open=move || open.get()>{icon_view("chevron", "")}</span>{title}
                    <small hidden=move || open.get()>{count}</small>
                </button>
            </h3>
            {children()}
        </section>
    }
}

// ------------------------------------------------------------------ trees

/// What a tree row shows of its entry. Size and date are not among it, so a saved file changes
/// no row.
#[derive(Clone, PartialEq)]
struct RowData {
    name: String,
    path: String,
    kind: String,
    is_dir: bool,
}

/// The shown entries of one folder of one library. Each open folder has its own list, so a
/// change on disk redraws only the rows that changed.
fn folder_rows(store: Store, root: u32, path: String, words: Memo<Vec<String>>) -> Memo<Vec<RowData>> {
    Memo::new(move |_| {
        let hide_build = !store.show_build.get();
        words.with(|words| {
            store.trees.with(|t| {
                let Some(tree) = t.get(&root) else { return Vec::new() };
                Shown { hide_build, words }
                    .entries(tree, &path)
                    .into_iter()
                    .map(|n| RowData { name: n.name.clone(), path: n.path.clone(), kind: n.kind.clone(), is_dir: n.is_dir })
                    .collect()
            })
        })
    })
}

/// The rows of a folder, or `empty` when there are none.
fn tree_list(root: u32, rows: Memo<Vec<RowData>>, depth: u32, words: Memo<Vec<String>>, empty: impl Fn() -> &'static str + Send + 'static) -> impl IntoView {
    let none = Memo::new(move |_| rows.with(Vec::is_empty));
    move || {
        if none.get() {
            return empty_row(depth, empty()).into_any();
        }
        view! {
            <ul>
                <For
                    each=move || rows.get()
                    key=|r| (r.path.clone(), r.kind.clone(), r.is_dir)
                    children=move |r| view! { <TreeRow root=root row=r depth=depth words=words/> }
                />
            </ul>
        }
        .into_any()
    }
}

#[component]
fn TreeRow(root: u32, row: RowData, depth: u32, words: Memo<Vec<String>>) -> AnyView {
    let store = crate::state::use_store();
    let RowData { name, path, kind, is_dir } = row;
    let k = key(root, &path);
    let kc = k.clone();
    let is_open = Memo::new(move |_| is_dir && (filtering(store) || store.expanded.with(|e| e.contains(&kc))));
    let (k2, k3) = (k.clone(), k);
    let active = move || store.current.with(|c| c.as_ref().and_then(Current::key).as_deref() == Some(k2.as_str()));
    let kb = move || store.kb_focus.with(|f| *f == k3);
    let folder = path.clone();
    // Read before `kind` and `name` are given away.
    let (data_kind, title) = (kind.clone(), name.clone());
    let label = entry_display_name(&name, is_dir).to_string();
    let icon_path = path.clone();
    let page_icon = (!is_dir).then(|| Memo::new(move |_| store.page_icon(root, &icon_path)));
    view! {
        <li style=format!("--depth:{depth}")>
            <div class="row" class:active=active class=("kb-focus", kb)
                data-root=root data-path=path data-dir=if is_dir { "1" } else { "0" } data-kind=data_kind
                title=title>
                {move || match page_icon.and_then(|m| m.get()) {
                    Some(emoji) => view! { <span class="nd-page-icon-sm" aria-hidden="true">{emoji}</span> }.into_any(),
                    None => kind_icon_view(kind.clone(), move || is_open.get()).into_any(),
                }}
                <span class="label">{label}</span>
                {is_dir.then(|| view! { <span class="twisty" class:open=move || is_open.get()>{icon_view("chevron", "")}</span> })}
            </div>
            // Only an open folder has its rows made.
            {move || is_open.get().then(|| {
                let rows = folder_rows(store, root, folder.clone(), words);
                tree_list(root, rows, depth + 1, words, || "Empty")
            })}
        </li>
    }
    .into_any()
}

/// "Open Folder…", "Open File…" and the rarer ways, where nothing is open yet.
#[component]
pub fn OpenButtons(place: &'static str) -> impl IntoView {
    let store = crate::state::use_store();
    let (first, group) = if place == "side" { ("btn small primary", "side-empty-actions") } else { ("btn primary big", "row-btns") };
    let other = if place == "side" { "btn small" } else { "btn big" };
    view! {
        <div class=group>
            <button class=first id=format!("{place}-open-folder") on:click=move |_| spawn(async move { store.add_root().await })>
                {icon_view("folderOpen", "")}{dots(names::OPEN_FOLDER)}
            </button>
            <button class=other id=format!("{place}-open-file") on:click=move |_| spawn(async move { store.open_file().await })>
                {icon_view("file", "")}{dots(names::OPEN_FILE)}
            </button>
            <button class=other id=format!("{place}-more") aria-haspopup="menu" title="Other ways to open a folder" on:click=move |ev: web_sys::MouseEvent| {
                let (x, y) = below(&ev);
                context_menu(x, y, crate::files::more_items(store));
            }>"More"{icon_view("chevronDown", "")}</button>
        </div>
    }
}

/// A line of text where the children would be, on the same connector line.
fn empty_row(depth: u32, text: &'static str) -> impl IntoView {
    view! { <ul><li style=format!("--depth:{depth}")><div class="row-empty">{text}</div></li></ul> }
}

fn filtering(store: Store) -> bool {
    store.tree_filter.with(|f| !f.trim().is_empty())
}

#[component]
fn Trees() -> impl IntoView {
    let store = crate::state::use_store();
    // Whatever opens an entry (tab, link, search …), its row is shown.
    let current = Memo::new(move |_| {
        store.current.with(|c| match c {
            Some(Current::Entry { root, path, .. }) if !path.is_empty() => Some((*root, path.clone())),
            _ => None,
        })
    });
    Effect::new(move |prev: Option<Option<(u32, String)>>| {
        let cur = current.get();
        let shown = !store.sidebar_collapsed.get() && store.side_pane.with(|p| p == "files");
        if let Some((root, path)) = &cur {
            if prev.as_ref() != Some(&cur) {
                store.reveal_in_tree(*root, path);
            }
            if shown {
                store.scroll_tree_to(*root, path);
            }
        }
        cur
    });
    let roots = Memo::new(move |_| store.config.with(|c| c.roots.clone()));
    let words = Memo::new(move |_| store.tree_filter.with(|f| f.to_lowercase().split_whitespace().map(String::from).collect::<Vec<_>>()));
    move || {
        let list = roots.get();
        if list.is_empty() {
            return view! {
                <div class="side-empty">"No folder open."<br/>
                    <OpenButtons place="side"/>
                </div>
            }
            .into_any();
        }
        list.into_iter()
            .map(|r| {
                let id = r.id;
                let rk = key(id, "");
                let (rk2, rk3) = (rk.clone(), rk);
                let files = Memo::new(move |_| {
                    let hide_build = !store.show_build.get();
                    words.with(|words| {
                        store.trees.with(|t| t.get(&id).map_or(0, |nodes| Shown { hide_build, words }.count(nodes, false)))
                    })
                });
                let open = Memo::new(move |_| filtering(store) || !store.collapsed_roots.with(|c| c.contains(&id)));
                let loaded = Memo::new(move |_| store.trees.with(|t| t.contains_key(&id)));
                let active = move || store.current.with(|c| c.as_ref().and_then(Current::key).as_deref() == Some(rk2.as_str()));
                let kb = move || store.kb_focus.with(|f| *f == rk3);
                view! {
                    <div class="tree-root">
                        <div class="row root-row" class:active=active class=("kb-focus", kb) data-root=id data-path="" data-dir="1" data-kind="folder" title=shown_path(&r.path)>
                            {icon_view(if r.is_ssh() { "server" } else { "library" }, "")}<span class="label">{r.name.clone()}</span>
                            <span class="count" title="Files">{move || files.get()}</span>
                            <span class="twisty" class:open=move || open.get()>{icon_view("chevron", "")}</span>
                        </div>
                        {move || open.get().then(|| {
                            let rows = folder_rows(store, id, String::new(), words);
                            tree_list(id, rows, 1, words, move || {
                                if !loaded.get() { "Loading\u{2026}" } else if filtering(store) { "No matching files" } else { "Empty" }
                            })
                        })}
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
    activate(store, t);
}

/// Open an entry from the tree. A folder also unfolds, and folds again when it is already the
/// open one.
fn activate(store: Store, t: Target) {
    let current = store.is_current(t.root, &t.path) && matches!(store.main.get_untracked(), MainView::Folder);
    if t.is_dir && (current || !store.is_folder_open(t.root, &t.path)) {
        store.toggle_folder(t.root, &t.path);
    }
    if !(t.is_dir && current) {
        spawn(async move { store.open_entry(t.root, &t.path, None).await });
    }
}

fn tree_keydown(store: Store, ev: web_sys::KeyboardEvent) {
    let k = ev.key();
    let menu = k == "ContextMenu" || (k == "F10" && ev.shift_key());
    let plain = !(ev.ctrl_key() || ev.alt_key() || ev.meta_key());
    if !(menu || plain && ["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Home", "End", "Enter", "F2", "Delete"].contains(&k.as_str())) {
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
    hover(false);
    kbd_mode(true);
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
    if menu {
        ev.prevent_default();
        let b = row.get_bounding_client_rect();
        tree_menu(store, row, b.left() + 40.0, b.bottom());
        return;
    }
    match k.as_str() {
        "Home" => {
            ev.prevent_default();
            set_focus(rows.first());
        }
        "End" => {
            ev.prevent_default();
            set_focus(rows.last());
        }
        "F2" => {
            ev.prevent_default();
            spawn(async move {
                if t.path.is_empty() {
                    store.rename_root(t.root).await;
                } else {
                    store.rename_entry(t.root, &t.path).await;
                }
            });
        }
        "Delete" if !t.path.is_empty() => {
            ev.prevent_default();
            spawn(async move { store.trash_entry(t.root, &t.path, t.is_dir).await });
        }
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
            activate(store, t);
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
                    span.set_text_content(Some(entry_display_name(&src_m.path, src_m.is_dir)));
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
        <div id="resizer" title="Drag to resize, double-click to reset" on:dblclick=move |_| {
            set_root_var("--sidebar-w", &format!("{SIDEBAR_DEFAULT}px"));
            store.config.update(|c| c.sidebar_width = SIDEBAR_DEFAULT);
            spawn(async move {
                let _ = crate::tauri::invoke_unit("set_settings", &serde_json::json!({"sidebarWidth": SIDEBAR_DEFAULT})).await;
            });
        } on:pointerdown=move |ev: web_sys::PointerEvent| {
            let Some(el) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
            let _ = el.set_pointer_capture(ev.pointer_id());
            body_class("resizing", true);
            let et: web_sys::EventTarget = el.clone().into();
            let handles: Rc<RefCell<Vec<crate::util::Listener>>> = Rc::new(RefCell::new(Vec::new()));
            let mv = add_listener(&et, "pointermove", move |e| {
                let Ok(pe) = e.dyn_into::<web_sys::PointerEvent>() else { return };
                let left = by_id("sidebar").map_or(0.0, |s| s.get_bounding_client_rect().left());
                let w = ((pe.client_x() as f64 - left).max(0.0) as u32).clamp(180, 540);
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
    #[serde(default)]
    position: DropPoint,
}

#[derive(Deserialize, Default)]
struct DropPoint {
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
}

impl Store {
    /// Tauri's drag-and-drop events (what `getCurrentWebview().onDragDropEvent` wraps).
    pub async fn bind_os_drop(self) {
        // Where the files would be copied to. Unused while no folder is open: they are opened then.
        let label = move |s: Store| match s.drop_target() {
            Some((root, path)) => format!("{}{}", s.root_name(root), if path.is_empty() { String::new() } else { format!(" / {path}") }),
            None => "NoteDeck".to_string(),
        };
        // Only entering and dropping say which files are dragged.
        let images = StoredValue::new(false);
        // The overlay's text: empty when the pictures would go into a note.
        let over = move |p: DropPayload| {
            let (x, y) = image_drop::css_point(p.position.x, p.position.y);
            let into_note = images.get_value() && image_drop::target_at(x, y).is_some();
            let text = if into_note { String::new() } else { label(self) };
            if self.drop_overlay.get_untracked().as_ref() != Some(&text) {
                self.drop_overlay.set(Some(text));
            }
        };
        let payload = |p| serde_wasm_bindgen::from_value::<DropPayload>(p).unwrap_or_default();
        let _ = listen_here("tauri://drag-enter", move |p| {
            let p = payload(p);
            images.set_value(image_drop::all_images(&p.paths));
            over(p);
        })
        .await;
        let _ = listen_here("tauri://drag-over", move |p| over(payload(p))).await;
        let _ = listen_here("tauri://drag-leave", move |_| self.drop_overlay.set(None)).await;
        let _ = listen_here("tauri://drag-drop", move |p| {
            self.drop_overlay.set(None);
            let DropPayload { paths, position } = payload(p);
            if paths.is_empty() {
                return;
            }
            let (x, y) = image_drop::css_point(position.x, position.y);
            if let Some(take) = image_drop::target_at(x, y) {
                if image_drop::all_images(&paths) {
                    take(paths, x, y);
                    return;
                }
                // Said once the files are in: a message now would be covered by that one.
                let none_open = self.drop_target().is_none();
                timeout(1500, move || {
                    let done = if none_open { "opened" } else { "copied into the folder" };
                    toast(format!("Only pictures can be dropped into a note, so the files were {done}"), "info")
                });
            }
            match self.drop_target() {
                // No folder is open: folders are opened, files are opened on their own.
                None => spawn(async move {
                    for path in paths {
                        if let Err(e) = self.open_outside(&path).await {
                            toast_err(e);
                        }
                    }
                }),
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
            <div>{move || match store.drop_overlay.get().unwrap_or_default() {
                into if into.is_empty() => "Drop to insert into the note".into_any(),
                _ if store.config.with(|c| c.roots.is_empty()) => "Drop to open".into_any(),
                into => view! { "Copy into "<b>{into}</b> }.into_any(),
            }}</div>
        </div>
    }
}
