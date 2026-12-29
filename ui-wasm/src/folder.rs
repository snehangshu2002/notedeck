//! Folder view with sort and filter, tag results, home screen (port of `renderFolder`,
//! `fileList`, `openTag`, `showHome` in `ui/app.js`).

use std::cmp::Ordering;

use leptos::prelude::*;
use notedeck_types::shortcuts::names;
use notedeck_types::Node;
use serde_json::json;

use crate::folder_views::{FolderDbView, FolderMode, FolderModeBar};
use crate::actions::{without_build_files, Shown};
use crate::files::dots;
use crate::sidebar::{count_files, drag_pointerdown, row_target, OpenButtons};
use crate::state::{key, use_store, Current, SortCol, Store};
use notedeck_types::Entry;
use crate::tauri::invoke;
use crate::util::{
    closest, entry_display_name, fmt_size, icon_view, js_call, js_obj, kind_icon_static, kind_label, natural_cmp, parent_path, query, spawn,
    storage_get, storage_set,
};
use wasm_bindgen::{JsCast, JsValue};

// ------------------------------------------------------------------ dates

fn js_date(secs: i64) -> js_sys::Date {
    js_sys::Date::new(&JsValue::from_f64(secs as f64 * 1000.0))
}

fn local(d: &js_sys::Date, method: &str, opts: &[(&str, &str)]) -> String {
    js_call(d, method, &[js_sys::Array::new().into(), js_obj(opts)]).and_then(|v| v.as_string()).unwrap_or_default()
}

/// Whole days from `d` to today in local time (0 today, 1 yesterday).
fn days_ago(d: &js_sys::Date) -> i64 {
    let midnight = |x: &js_sys::Date| js_sys::Date::new_with_year_month_day(x.get_full_year(), x.get_month() as i32, x.get_date() as i32).get_time();
    ((midnight(&js_sys::Date::new_0()) - midnight(d)) / 86_400_000.0).round() as i64
}

/// When a file changed: "Today 14:05", "Yesterday 09:30", then the date.
pub fn fmt_when(secs: i64) -> String {
    if secs <= 0 {
        return "\u{2014}".into();
    }
    let d = js_date(secs);
    let time = || local(&d, "toLocaleTimeString", &[("hour", "2-digit"), ("minute", "2-digit")]);
    match days_ago(&d) {
        0 => format!("Today {}", time()),
        1 => format!("Yesterday {}", time()),
        _ => local(&d, "toLocaleDateString", &[("year", "numeric"), ("month", "short"), ("day", "numeric")]),
    }
}

/// Full date and time, for tooltips.
pub fn fmt_full(secs: i64) -> String {
    if secs <= 0 { String::new() } else { local(&js_date(secs), "toLocaleString", &[("dateStyle", "full"), ("timeStyle", "short")]) }
}

/// When a file was last opened, for lists of recent files.
pub fn home_time(secs: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    let mins = ((js_sys::Date::now() / 1000.0) as i64 - secs).max(0) / 60;
    match mins {
        0 => "Just now".into(),
        1..=59 => format!("{mins} min ago"),
        _ => fmt_when(secs),
    }
}

// ------------------------------------------------------------------ file lists

/// One row of a file list.
#[derive(Clone, Debug, PartialEq)]
pub struct FlEntry {
    pub root: u32,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    /// Files below a folder.
    pub items: usize,
    pub show_path: bool,
}

impl FlEntry {
    pub fn from_node(root: u32, n: &Node, show_path: bool) -> Self {
        FlEntry { items: n.children.as_deref().map_or(0, count_files), ..FlEntry::from_entry(root, n, show_path) }
    }

    /// `from_node` without counting what is below a folder.
    fn from_entry(root: u32, n: &Node, show_path: bool) -> Self {
        FlEntry {
            root,
            name: n.name.clone(),
            path: n.path.clone(),
            kind: n.kind.clone(),
            is_dir: n.is_dir || n.kind == "folder",
            size: n.size,
            modified: n.modified,
            items: 0,
            show_path,
        }
    }
}

/// The sort order of the last session ("modified:0": by date, newest first).
pub fn sort_from_storage() -> (SortCol, bool) {
    let v = storage_get("ndFolderSort").unwrap_or_default();
    let (col, asc) = v.split_once(':').unwrap_or(("name", "1"));
    let col = match col {
        "type" => SortCol::Type,
        "size" => SortCol::Size,
        "modified" => SortCol::Modified,
        _ => SortCol::Name,
    };
    (col, asc != "0")
}

fn remember_sort((col, asc): (SortCol, bool)) {
    let col = match col {
        SortCol::Name => "name",
        SortCol::Type => "type",
        SortCol::Size => "size",
        SortCol::Modified => "modified",
    };
    storage_set("ndFolderSort", &format!("{col}:{}", u8::from(asc)));
}

/// "1 item", "3 items".
fn count_label(n: usize) -> String {
    if n == 0 { "Empty".into() } else { format!("{n} file{}", if n == 1 { "" } else { "s" }) }
}

/// Arrow keys, Home and End move between the rows of a list; F2, Delete and the menu key act
/// on the focused one; Backspace goes to the folder above.
fn list_keydown(store: Store, ev: web_sys::KeyboardEvent) {
    let e: &web_sys::Event = ev.as_ref();
    let Some(row) = closest(e, ".fl-row") else { return };
    if ev.ctrl_key() || ev.alt_key() || ev.meta_key() {
        return;
    }
    let focus = |el: Option<web_sys::Element>| {
        if let Some(el) = el.filter(|e| e.class_list().contains("fl-row")).and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = el.focus();
        }
    };
    let t = row_target(&row);
    match ev.key().as_str() {
        "ArrowDown" => focus(row.next_element_sibling()),
        "ArrowUp" => focus(row.previous_element_sibling()),
        "Home" => focus(query(".fl-row")),
        "End" => focus(row.parent_element().and_then(|p| p.last_element_child())),
        "Enter" | " " => open_target(store, t),
        "F2" => spawn(async move { store.rename_entry(t.root, &t.path).await }),
        "Delete" => spawn(async move { store.trash_entry(t.root, &t.path, t.is_dir).await }),
        "Backspace" => {
            if let Some(Current::Entry { root, path, is_dir: true, .. }) = store.current.get_untracked() {
                if !path.is_empty() {
                    spawn(async move { store.open_entry(root, parent_path(&path), None).await });
                }
            }
        }
        "ContextMenu" => {
            let b = row.get_bounding_client_rect();
            store.entry_menu(b.left() + 40.0, b.bottom(), t, false);
        }
        _ => return,
    }
    ev.prevent_default();
}

fn open_target(store: Store, t: crate::state::Target) {
    if t.is_dir {
        store.expanded.update(|x| {
            x.insert(key(t.root, &t.path));
        });
        store.save_expanded();
    }
    spawn(async move { store.open_entry(t.root, &t.path, None).await });
}

fn sort_entries(mut v: Vec<FlEntry>, col: SortCol, asc: bool) -> Vec<FlEntry> {
    let mul = if asc { 1 } else { -1 };
    let ord = |o: Ordering| mul * (o as i32);
    v.sort_by(|a, b| {
        let (ad, bd) = (!a.is_dir, !b.is_dir);
        if ad != bd {
            return ad.cmp(&bd);
        }
        let by_name = ord(natural_cmp(&a.name, &b.name));
        let r = match col {
            SortCol::Type => {
                let t = ord(kind_label(&a.kind).cmp(kind_label(&b.kind)));
                if t != 0 { t } else { natural_cmp(&a.name, &b.name) as i32 }
            }
            SortCol::Size => {
                let av = if a.is_dir { a.items as u64 } else { a.size };
                let bv = if b.is_dir { b.items as u64 } else { b.size };
                mul * (av.cmp(&bv) as i32)
            }
            SortCol::Modified => mul * (a.modified.cmp(&b.modified) as i32),
            SortCol::Name => by_name,
        };
        r.cmp(&0)
    });
    v
}

#[component]
pub fn FileList(
    entries: Signal<Vec<FlEntry>>,
    title: String,
    #[prop(optional)] subtitle: String,
    /// Whether to offer the table and gallery views (folders).
    #[prop(optional)] modes: bool,
) -> impl IntoView {
    let store = use_store();
    let rows = move || {
        let q = store.folder_filter.get().trim().to_lowercase();
        let (col, asc) = store.folder_sort.get();
        let all = entries.get();
        let filtered: Vec<FlEntry> = if q.is_empty() {
            all
        } else {
            all.into_iter().filter(|n| n.name.to_lowercase().contains(&q) || (n.show_path && n.path.to_lowercase().contains(&q))).collect()
        };
        let sorted = sort_entries(filtered, col, asc);
        if sorted.is_empty() {
            let f = store.folder_filter.get();
            let msg = if f.trim().is_empty() { "Nothing here yet.".to_string() } else { format!("No items match \u{201c}{}\u{201d}.", f.trim()) };
            return view! { <div class="fl-empty">{msg}</div> }.into_any();
        }
        sorted
            .into_iter()
            .map(|n| {
                let size = if n.is_dir { count_label(n.items) } else { fmt_size(n.size) };
                let sub = n.show_path.then(|| store.place_name(n.root, parent_path(&n.path)));
                let label = entry_display_name(&n.name, n.is_dir).to_string();
                let (icon_root, icon_path, icon_kind, icon_is_dir) = (n.root, n.path.clone(), n.kind.clone(), n.is_dir);
                let row_icon = move || match (!icon_is_dir).then(|| store.page_icon(icon_root, &icon_path)).flatten() {
                    Some(emoji) => view! { <span class="nd-page-icon-sm" aria-hidden="true">{emoji}</span> }.into_any(),
                    None => kind_icon_static(&icon_kind).into_any(),
                };
                view! {
                    <div class="fl-row" tabindex="0" role="button" title=n.name.clone() data-root=n.root data-path=n.path.clone() data-dir=if n.is_dir { "1" } else { "0" } data-kind=n.kind.clone()>
                        <span class="fl-name">{row_icon}<span>{label}</span>{sub.map(|s| view! { <small>{s}</small> })}</span>
                        <span class="muted fl-type">{kind_label(&n.kind)}</span>
                        <span class="muted fl-size">{size}</span>
                        <span class="muted fl-date" title=fmt_full(n.modified)>{fmt_when(n.modified)}</span>
                    </div>
                }
            })
            .collect_view()
            .into_any()
    };
    let col_btn = move |id: SortCol, label: &'static str, cls: &'static str| {
        let on_click = move |_| {
            store.folder_sort.update(|(c, asc)| {
                if *c == id {
                    *asc = !*asc;
                } else {
                    *c = id;
                    *asc = !matches!(id, SortCol::Modified | SortCol::Size);
                }
            });
            remember_sort(store.folder_sort.get_untracked());
        };
        view! {
            <button class=format!("sort-col {cls}") title=format!("Sort by {}", label.to_lowercase()) class:active=move || store.folder_sort.get().0 == id on:click=on_click>
                <span>{label}</span>
                {move || (store.folder_sort.get().0 == id).then(|| icon_view(if store.folder_sort.get().1 { "sortAsc" } else { "sortDesc" }, "sort-arrow"))}
            </button>
        }
    };
    let click = move |ev: web_sys::MouseEvent| {
        let e: web_sys::Event = ev.into();
        if store.just_dragged.get_value() || closest(&e, "[data-sort]").is_some() || closest(&e, ".sort-col").is_some() {
            return;
        }
        let Some(row) = closest(&e, ".fl-row") else { return };
        open_target(store, row_target(&row));
    };
    let ctx = move |ev: web_sys::MouseEvent| {
        let e: web_sys::Event = ev.clone().into();
        if let Some(row) = closest(&e, ".fl-row") {
            ev.prevent_default();
            store.entry_menu(ev.client_x() as f64, ev.client_y() as f64, row_target(&row), false);
        }
    };
    view! {
        <div class="folder-view">
            <div class="folder-header">
                <div class="fdb-title-row">
                    <h1>{title}</h1>
                    {modes.then(|| view! { <FolderModeBar/> })}
                    {(!subtitle.is_empty()).then(|| view! { <p class="folder-sub">{subtitle.clone()}</p> })}
                </div>
                <div class="folder-filter">
                    {icon_view("search", "")}
                    <input id="folder-filter-input" placeholder="Filter" spellcheck="false" autocomplete="off"
                        prop:value=move || store.folder_filter.get()
                        aria-label="Filter this list"
                        on:keydown=move |ev: web_sys::KeyboardEvent| match ev.key().as_str() {
                            "Escape" => store.folder_filter.set(String::new()),
                            "ArrowDown" => {
                                ev.prevent_default();
                                if let Some(el) = query(".fl-row").and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
                                    let _ = el.focus();
                                }
                            }
                            _ => {}
                        }
                        on:input=move |ev| store.folder_filter.set(event_target_value(&ev))/>
                    <button class="folder-filter-clear" id="folder-filter-clear" title="Clear filter"
                        hidden=move || store.folder_filter.with(|f| f.is_empty())
                        on:click=move |_| {
                            store.folder_filter.set(String::new());
                            if let Some(el) = query("#folder-filter-input") {
                                let _ = wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(el).map(|e| e.focus());
                            }
                        }>{icon_view("x", "")}</button>
                </div>
            </div>
            <div class="file-list" on:click=click on:keydown=move |ev| list_keydown(store, ev) on:contextmenu=ctx on:pointerdown=move |ev| drag_pointerdown(store, ev)>
                <div class="fl-head">
                    {col_btn(SortCol::Name, "Name", "fl-name-col")}
                    {col_btn(SortCol::Type, "Type", "fl-type")}
                    {col_btn(SortCol::Size, "Size", "fl-size")}
                    {col_btn(SortCol::Modified, "Modified", "fl-date")}
                </div>
                {rows}
            </div>
        </div>
    }
}

/// What the folder page shows.
#[derive(Clone, PartialEq)]
struct OpenFolder {
    root: u32,
    path: String,
    name: String,
    entries: Vec<FlEntry>,
}

/// The open folder (also the top of a tree).
#[component]
pub fn FolderView() -> impl IntoView {
    let store = use_store();
    let node = Memo::new(move |_| {
        store.trees.track();
        store.config.with(|c| c.roots.clone());
        let hide = !store.show_build.get();
        match store.current.get() {
            Some(Current::Entry { root, path, is_dir: true, .. }) => {
                let shown = Shown { hide_build: hide, words: &[] };
                // The folder's own entries, with a count of what is below: nothing deeper is copied.
                let entries = store.with_children(root, &path, |kids| {
                    kids.map(|kids| {
                        let visible: Vec<&Node> = if hide { without_build_files(kids).collect() } else { kids.iter().collect() };
                        visible
                            .into_iter()
                            .map(|k| {
                                let mut e = FlEntry::from_entry(root, k, false);
                                e.items = k.children.as_deref().map_or(0, |c| shown.count(c, false));
                                e
                            })
                            .collect()
                    })
                })?;
                let name = store.node_info(root, &path)?.name;
                Some(OpenFolder { root, path, name, entries })
            }
            _ => None,
        }
    });
    // Folder status line follows the tree.
    Effect::new(move |_| {
        if let Some(Current::Entry { root, path, is_dir: true, .. }) = store.current.get() {
            store.trees.track();
            store.set_folder_status(root, &path);
        }
    });
    let mode = store.folder_mode;
    move || match node.get() {
        None => view! { <div class="empty-state"></div> }.into_any(),
        Some(n) => {
            let (root, path, entries) = (n.root, n.path.clone(), n.entries.clone());
            if entries.is_empty() {
                let (p2, p3) = (path.clone(), path);
                view! {
                    <div class="empty-state">
                        <div class="big-icon">{icon_view("folderOpen", "")}</div>
                        <h2>{format!("{} is empty", n.name)}</h2>
                        <p class="muted">"Create a file here, or drag files in from your file manager."</p>
                        <div class="row-btns">
                            <button class="btn primary" on:click=move |_| { let p = p2.clone(); spawn(async move { store.new_page(root, &p).await }) }>{icon_view("plus", "")}{names::NEW_PAGE}</button>
                            <button class="btn" on:click=move |_| { let p = p3.clone(); spawn(async move { store.new_note(root, &p).await }) }>{icon_view("filePlus", "")}{dots(names::NEW_FILE)}</button>
                        </div>
                    </div>
                }
                .into_any()
            } else if mode.get() != FolderMode::Files {
                view! { <FolderDbView root=root folder_path=path folder_name=n.name.clone()/> }.into_any()
            } else {
                view! { <FileList entries=Signal::derive(move || entries.clone()) title=n.name.clone() modes=true/> }.into_any()
            }
        }
    }
}

/// Files with a tag, across folders.
#[component]
pub fn TagView(tag: String) -> impl IntoView {
    let store = use_store();
    let rows: RwSignal<Option<Vec<FlEntry>>> = RwSignal::new(None);
    let t = tag.clone();
    spawn(async move {
        let list = invoke::<_, Vec<Entry>>("files_with_tag", &json!({"tag": t})).await.unwrap_or_default();
        let out = list
            .into_iter()
            .map(|e| {
                let node = store.find_node(e.root, &e.path);
                let mut fe = node
                    .map(|n| FlEntry::from_node(e.root, &n, true))
                    .unwrap_or(FlEntry { root: e.root, name: e.name.clone(), path: e.path.clone(), kind: e.kind.clone(), is_dir: false, size: 0, modified: 0, items: 0, show_path: true });
                fe.name = e.name;
                fe.kind = e.kind.clone();
                fe.is_dir = e.kind == "folder";
                fe
            })
            .collect();
        rows.set(Some(out));
    });
    move || {
        rows.get().map(|r| {
            let n = r.len();
            let sub = format!("{n} item{} tagged", if n == 1 { "" } else { "s" });
            view! { <FileList entries=Signal::derive(move || r.clone()) title=format!("#{tag}") subtitle=sub/> }
        })
    }
}

/// One line of the home screen: a file, its folder, and when it was opened.
fn home_row(store: Store, e: Entry) -> impl IntoView {
    let place = store.place_name(e.root, parent_path(&e.path));
    let when = home_time(e.opened);
    let title = format!("{} / {}", store.root_name(e.root), e.path);
    let label = entry_display_name(&e.name, e.kind == "folder").to_string();
    let (root, path) = (e.root, e.path.clone());
    let (icon_path, icon_kind, icon_is_dir) = (e.path.clone(), e.kind.clone(), e.kind == "folder");
    let row_icon = move || match (!icon_is_dir).then(|| store.page_icon(root, &icon_path)).flatten() {
        Some(emoji) => view! { <span class="nd-page-icon-sm" aria-hidden="true">{emoji}</span> }.into_any(),
        None => kind_icon_static(&icon_kind).into_any(),
    };
    view! {
        <button class="home-row" title=title data-root=e.root data-path=e.path.clone() on:click=move |_| {
            let p = path.clone();
            spawn(async move { store.open_entry(root, &p, None).await });
        }>
            {row_icon}
            <span class="home-name">{label}</span>
            <span class="home-place">{place}</span>
            <span class="home-when">{when}</span>
        </button>
    }
}

/// Recent files on the home screen.
const HOME_RECENT: usize = 8;

#[component]
pub fn Home() -> impl IntoView {
    let store = use_store();
    let no_library = Memo::new(move |_| store.config.with(|c| c.roots.is_empty()));
    let menu = move |ev: web_sys::MouseEvent, items: Vec<Entry>| {
        let e: web_sys::Event = ev.clone().into();
        let Some(row) = closest(&e, ".home-row") else { return };
        let t = row_target(&row);
        if let Some(e) = items.into_iter().find(|e| e.root == t.root && e.path == t.path) {
            ev.prevent_default();
            let t = crate::state::Target { is_dir: e.kind == "folder", kind: e.kind, ..t };
            store.entry_menu(ev.client_x() as f64, ev.client_y() as f64, t, false);
        }
    };
    move || {
        if no_library.get() {
            return view! {
                <div class="empty-state welcome">
                    <img src="icon.png" class="welcome-logo" alt=""/>
                    <h1>"Welcome to NoteDeck"</h1>
                    <p class="muted">"Open the folder where you keep your notes. NoteDeck shows its files and subfolders and opens Markdown, LaTeX, PDF, Word, Excel, PowerPoint, notebooks, HTML and code. Everything stays on your computer."</p>
                    <OpenButtons place="welcome"/>
                    <p class="muted small">"You can also drag a folder or a file onto this window."</p>
                </div>
            }
            .into_any();
        }
        let recent = move || store.overview.with(|o| o.recent.iter().take(HOME_RECENT).cloned().collect::<Vec<Entry>>());
        let favorites = move || store.overview.with(|o| o.favorites.clone());
        view! {
            <div class="home">
                <div class="home-actions">
                    <button class="btn primary" on:click=move |_| store.new_page_here()>{icon_view("plus", "")}{names::NEW_PAGE}</button>
                    <button class="btn" on:click=move |_| store.new_file_here()>{icon_view("filePlus", "")}{dots(names::NEW_FILE)}</button>
                    <button class="btn" on:click=move |_| store.open_search()>{icon_view("search", "")}"Search"{move || store.key_of("search").map(|k| view! { <kbd>{k.replace('+', " ")}</kbd> })}</button>
                    <button class="btn" on:click=move |_| spawn(async move { store.open_file().await })>{icon_view("file", "")}{dots(names::OPEN_FILE)}</button>
                    <button class="btn" on:click=move |_| spawn(async move { store.add_root().await })>{icon_view("folderOpen", "")}{dots(names::OPEN_FOLDER)}</button>
                </div>
                <section on:contextmenu=move |ev| menu(ev, store.overview.with_untracked(|o| o.recent.clone()))>
                    <h2>"Continue where you left off"</h2>
                    {move || {
                        let list = recent();
                        if list.is_empty() {
                            view! { <p class="muted">"Files you open appear here. Pick one in the sidebar to start."</p> }.into_any()
                        } else {
                            list.into_iter().map(|e| home_row(store, e)).collect_view().into_any()
                        }
                    }}
                </section>
                {move || (!favorites().is_empty()).then(|| view! {
                    <section on:contextmenu=move |ev| menu(ev, store.overview.with_untracked(|o| o.favorites.clone()))>
                        <h2>"Favorites"</h2>
                        {favorites().into_iter().map(|e| home_row(store, e)).collect_view()}
                    </section>
                })}
            </div>
        }
        .into_any()
    }
}

/// The open file (or a tab's file) no longer exists.
#[component]
pub fn Missing() -> impl IntoView {
    let store = use_store();
    move || {
        let Some((t, moved)) = store.missing.get() else { return ().into_any() };
        let name = crate::util::entry_display_name(&t.path, t.is_dir).to_string();
        let gone = untrack(|| store.is_gone(t.root, &t.path));
        let (title, text) = if gone {
            (format!("\u{201c}{name}\u{201d} was moved or deleted"), "It is no longer in the folder. If it comes back, it opens here again.".to_string())
        } else {
            (format!("\u{201c}{name}\u{201d} is not available"), format!("The folder \u{201c}{}\u{201d} is not connected.", store.root_name(t.root)))
        };
        let close = {
            let t = t.clone();
            move |_| {
                let i = store.tabs.with_untracked(|v| v.iter().position(|x| x.root == t.root && x.path == t.path));
                spawn(async move {
                    match i {
                        Some(i) => store.close_tab(i).await,
                        None => store.show_home(),
                    }
                });
            }
        };
        let root = t.root;
        view! {
            <div class="empty-state">
                <div class="big-icon">{icon_view("file", "")}</div>
                <h2>{title}</h2>
                <p class="muted">{text}</p>
                <div class="row-btns">
                    {moved.map(|p| {
                        let (label, old) = (format!(" Open {p}"), t.path.clone());
                        view! { <button class="btn primary" id="missing-open" on:click=move |_| store.follow_moved(root, &old, &p)>{icon_view("arrowRight", "")}{label}</button> }
                    })}
                    <button class="btn" on:click=move |_| store.open_search()>{icon_view("search", "")}" Search"</button>
                    <button class="btn" id="missing-close" on:click=close>"Close tab"</button>
                </div>
            </div>
        }
        .into_any()
    }
}
