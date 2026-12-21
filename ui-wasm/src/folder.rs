//! Folder view with sort and filter, tag results, home screen (port of `renderFolder`,
//! `fileList`, `openTag`, `showHome` in `ui/app.js`).

use std::cmp::Ordering;

use leptos::prelude::*;
use notedeck_types::Node;
use serde_json::json;

use crate::folder_views::{FolderDbView, FolderMode, FolderModeBar};
use crate::sidebar::{count_files, drag_pointerdown, row_target};
use crate::state::{key, use_store, Current, SortCol, Store};
use notedeck_types::Entry;
use crate::tauri::invoke;
use crate::util::{
    closest, fmt_date, fmt_size, icon_view, kind_icon_static, kind_label, natural_cmp, parent_path, query, spawn,
};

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
        FlEntry {
            root,
            name: n.name.clone(),
            path: n.path.clone(),
            kind: n.kind.clone(),
            is_dir: n.is_dir || n.kind == "folder",
            size: n.size,
            modified: n.modified,
            items: n.children.as_deref().map_or(0, count_files),
            show_path,
        }
    }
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
    #[prop(optional)] mode: Option<RwSignal<FolderMode>>,
) -> impl IntoView {
    let store = use_store();
    let rows = move || {
        let q = store.folder_filter.get().trim().to_lowercase();
        let (col, asc) = store.folder_sort.get();
        let all = entries.get();
        let filtered: Vec<FlEntry> = if q.is_empty() {
            all
        } else {
            all.into_iter().filter(|n| n.name.to_lowercase().contains(&q) || n.path.to_lowercase().contains(&q)).collect()
        };
        let sorted = sort_entries(filtered, col, asc);
        if sorted.is_empty() {
            let f = store.folder_filter.get();
            return view! { <div class="fl-empty">{format!("No items match \u{201c}{f}\u{201d}.")}</div> }.into_any();
        }
        sorted
            .into_iter()
            .map(|n| {
                let size = if n.is_dir { format!("{} items", n.items) } else { fmt_size(n.size) };
                let sub = n.show_path.then(|| format!("{} / {}", store.root_name(n.root), parent_path(&n.path)));
                view! {
                    <div class="fl-row" data-root=n.root data-path=n.path.clone() data-dir=if n.is_dir { "1" } else { "0" } data-kind=n.kind.clone()>
                        <span class="fl-name">{kind_icon_static(&n.kind)}<span>{n.name.clone()}</span>{sub.map(|s| view! { <small>{s}</small> })}</span>
                        <span class="muted">{kind_label(&n.kind)}</span>
                        <span class="muted">{size}</span>
                        <span class="muted">{fmt_date(n.modified)}</span>
                    </div>
                }
            })
            .collect_view()
            .into_any()
    };
    let col_btn = move |id: SortCol, label: &'static str| {
        let on_click = move |_| {
            store.folder_sort.update(|(c, asc)| {
                if *c == id {
                    *asc = !*asc;
                } else {
                    *c = id;
                    *asc = !matches!(id, SortCol::Modified | SortCol::Size);
                }
            });
        };
        view! {
            <button class="sort-col" class:active=move || store.folder_sort.get().0 == id on:click=on_click>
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
        let t = row_target(&row);
        store.reveal_in_tree(t.root, &t.path);
        if t.is_dir {
            store.expanded.update(|x| {
                x.insert(key(t.root, &t.path));
            });
            store.save_expanded();
        }
        spawn(async move { store.open_entry(t.root, &t.path, None).await });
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
                    {mode.map(|m| view! { <FolderModeBar mode=m/> })}
                    {(!subtitle.is_empty()).then(|| view! { <p class="folder-sub">{subtitle.clone()}</p> })}
                </div>
                <div class="folder-filter">
                    {icon_view("search", "")}
                    <input id="folder-filter-input" placeholder="Filter" spellcheck="false" autocomplete="off"
                        prop:value=move || store.folder_filter.get()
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
            <div class="file-list" on:click=click on:contextmenu=ctx on:pointerdown=move |ev| drag_pointerdown(store, ev)>
                <div class="fl-head">
                    {col_btn(SortCol::Name, "Name")}
                    {col_btn(SortCol::Type, "Type")}
                    {col_btn(SortCol::Size, "Size")}
                    {col_btn(SortCol::Modified, "Modified")}
                </div>
                {rows}
            </div>
        </div>
    }
}

/// The open folder (or library root).
#[component]
pub fn FolderView() -> impl IntoView {
    let store = use_store();
    let node = Memo::new(move |_| {
        store.trees.track();
        store.config.track();
        match store.current.get() {
            Some(Current::Entry { root, path, is_dir: true, .. }) => store.find_node(root, &path).map(|n| (root, n)),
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
    let mode = RwSignal::new(FolderMode::from_storage());
    move || match node.get() {
        None => view! { <div class="empty-state"></div> }.into_any(),
        Some((root, n)) => {
            if mode.get() != FolderMode::Files {
                return view! {
                    <FolderDbView root=root folder_path=n.path.clone() folder_name=n.name.clone() mode=mode/>
                }
                .into_any();
            }
            let kids = n.children.clone().unwrap_or_default();
            let (path, p2) = (n.path.clone(), n.path.clone());
            if kids.is_empty() {
                let (p3, p4) = (path.clone(), path);
                view! {
                    <div class="empty-state">
                        <div class="big-icon">{icon_view("folderOpen", "")}</div>
                        <h2>{format!("{} is empty", n.name)}</h2>
                        <p class="muted">"Create a note, or drag files here from your file manager."</p>
                        <div class="row-btns">
                            <button class="btn primary" on:click=move |_| { let p = p3.clone(); spawn(async move { store.new_note(root, &p).await }) }>{icon_view("plus", "")}" New note"</button>
                            <button class="btn" on:click=move |_| { let p = p4.clone(); spawn(async move { store.import_dialog(root, &p).await }) }>{icon_view("import", "")}" Import files"</button>
                        </div>
                    </div>
                }
                .into_any()
            } else {
                let _ = p2;
                let entries: Vec<FlEntry> = kids.iter().map(|k| FlEntry::from_node(root, k, false)).collect();
                view! { <FileList entries=Signal::derive(move || entries.clone()) title=n.name.clone() mode=mode/> }.into_any()
            }
        }
    }
}

/// Files with a tag, across libraries.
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

#[component]
pub fn Home() -> impl IntoView {
    let store = use_store();
    move || {
        if store.config.with(|c| c.roots.is_empty()) {
            view! {
                <div class="empty-state welcome">
                    <img src="icon.png" class="welcome-logo" alt=""/>
                    <h1>"Welcome to NoteDeck"</h1>
                    <p class="muted">"Pick the folder where you keep your notes. Its subfolders become your categories, and NoteDeck renders HTML, Markdown, PDF, Word, Excel, PowerPoint and code files locally."</p>
                    <button class="btn primary big" id="welcome-add" on:click=move |_| spawn(async move { store.add_root().await })>{icon_view("folderOpen", "")}" Choose your notes folder"</button>
                    <button class="btn" id="welcome-ssh" on:click=move |_| store.show_ssh_panel()>{icon_view("server", "")}" Open a folder over SSH\u{2026}"</button>
                    <p class="muted small">"Tip: you can also drag a folder onto this window."</p>
                </div>
            }
            .into_any()
        } else {
            let recent: Vec<Entry> = store.overview.with(|o| o.recent.iter().take(6).cloned().collect());
            view! {
                <div class="empty-state">
                    <img src="icon.png" class="welcome-logo" alt=""/>
                    <h2>"Select a note from the sidebar"</h2>
                    <p class="muted">"or press "<kbd>"Ctrl K"</kbd>" to search everything."</p>
                    {(!recent.is_empty()).then(|| view! {
                        <div class="recent-cards">
                            {recent.into_iter().map(|e| {
                                let (root, path) = (e.root, e.path.clone());
                                view! {
                                    <button class="recent-card" data-root=e.root data-path=e.path.clone() on:click=move |_| {
                                        store.reveal_in_tree(root, &path);
                                        let p = path.clone();
                                        spawn(async move { store.open_entry(root, &p, None).await });
                                    }>{kind_icon_static(&e.kind)}<span>{e.name.clone()}</span></button>
                                }
                            }).collect_view()}
                        </div>
                    })}
                </div>
            }
            .into_any()
        }
    }
}

#[component]
pub fn Missing() -> impl IntoView {
    view! {
        <div class="empty-state"><h2>"This file was moved or deleted"</h2><p class="muted">"It no longer exists in the library."</p></div>
    }
}

pub fn _unused(_: Store) {}
