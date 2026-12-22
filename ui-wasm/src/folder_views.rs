//! Folder-as-a-Database views: Table, Kanban, and Gallery.
//!
//! Kanban uses column dropdowns (strictly NO HTML5 drag-and-drop).

use std::collections::BTreeMap;

use leptos::prelude::*;
use notedeck_types::{FolderViewResult, FolderViewRow};

use crate::folder::{fmt_full, fmt_when};
use crate::state::{use_store, Store};
use crate::tauri::{query_folder_view, set_tags, update_note_property, FolderViewQuery};
use crate::util::{icon_view, kind_icon_static, kind_label, natural_cmp, spawn, storage_get, storage_set, toast_err};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderMode {
    Files,
    Table,
    Kanban,
    Gallery,
}

impl FolderMode {
    pub fn from_storage() -> Self {
        match storage_get("ndFolderMode").as_deref() {
            Some("table") => Self::Table,
            Some("kanban") => Self::Kanban,
            Some("gallery") => Self::Gallery,
            _ => Self::Files,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Table => "table",
            Self::Kanban => "kanban",
            Self::Gallery => "gallery",
        }
    }
}

impl Store {
    pub fn set_folder_mode(self, mode: FolderMode) {
        self.folder_mode.set(mode);
        storage_set("ndFolderMode", mode.as_str());
    }
}

/// Order of board columns: the usual stages of work first, in their order, then by name;
/// files without a value come last.
fn column_order(a: &str, b: &str) -> std::cmp::Ordering {
    let rank = |s: &str| match s.trim().to_lowercase().replace(['-', '_'], " ").as_str() {
        "idea" | "ideas" | "backlog" => 0,
        "todo" | "to do" | "next" | "planned" | "open" | "new" => 1,
        "doing" | "in progress" | "progress" | "active" | "wip" | "draft" | "drafting" | "reading" | "started" => 2,
        "waiting" | "blocked" | "on hold" | "review" | "in review" => 3,
        "done" | "finished" | "complete" | "completed" | "read" | "submitted" | "published" | "closed" => 5,
        "cancelled" | "canceled" | "dropped" | "archived" => 6,
        NO_VALUE_KEY => 7,
        _ => 4,
    };
    rank(a).cmp(&rank(b)).then_with(|| natural_cmp(a, b))
}

/// Column key for files without the property or tag (never a real value: it is trimmed).
const NO_VALUE_KEY: &str = "\u{1}none";

/// File groups for the type filter: name and the kinds it covers.
const TYPE_GROUPS: &[(&str, &[&str])] = &[
    ("Markdown", &["markdown"]),
    ("PDF", &["pdf"]),
    ("LaTeX", &["latex"]),
    ("Spreadsheets", &["sheet"]),
    ("Word", &["docx", "office"]),
    ("Slides", &["pptx"]),
    ("Notebooks", &["notebook"]),
    ("Images", &["image"]),
    ("HTML", &["html"]),
];

fn in_group(kind: &str, group: &str) -> bool {
    group.is_empty() || TYPE_GROUPS.iter().any(|(g, kinds)| *g == group && kinds.contains(&kind))
}

/// Enter in a table cell saves by leaving it; Escape puts the old value back.
fn cell_key(ev: web_sys::KeyboardEvent, old: &str) {
    let Some(input) = ev.target().and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlInputElement>(t).ok()) else { return };
    match ev.key().as_str() {
        "Enter" => {
            ev.prevent_default();
            let _ = input.blur();
        }
        "Escape" => {
            ev.stop_propagation();
            input.set_value(old);
            let _ = input.blur();
        }
        _ => {}
    }
}

/// The tags of a table row: chips, and a text field once clicked.
#[component]
fn TagCell(tags: Vec<String>, save: impl Fn(String) + Send + Sync + Clone + 'static) -> impl IntoView {
    let editing = RwSignal::new(false);
    let text = tags.join(", ");
    move || {
        if editing.get() {
            let (old, old2, save, tags) = (text.clone(), text.clone(), save.clone(), tags.clone());
            let input = NodeRef::<leptos::html::Input>::new();
            Effect::new(move |_| {
                if let Some(i) = input.get() {
                    let _ = i.focus();
                }
            });
            return view! {
                <input node_ref=input class="fdb-cell-input" value=old.clone() placeholder="work, urgent" aria-label="Tags, separated by commas"
                    on:blur=move |ev| {
                        let next = event_target_value(&ev);
                        if parse_tags_input(&next) != tags {
                            save(next);
                        }
                        editing.set(false);
                    }
                    on:keydown=move |ev| cell_key(ev, &old2)/>
            }
            .into_any();
        }
        view! {
            <button class="fdb-tag-cell" title="Edit tags" on:click=move |_| editing.set(true)>
                {tags.iter().map(|t| view! { <span class="fdb-tag-chip">{format!("#{t}")}</span> }).collect_view()}
                {tags.is_empty().then(|| view! { <span class="fdb-add">"Add tags"</span> })}
            </button>
        }
        .into_any()
    }
}

/// Shared view-mode switcher bar rendered in both standard `FileList` and `FolderDbView`.
#[component]
pub fn FolderModeBar() -> impl IntoView {
    let store = use_store();
    let mode = store.folder_mode;
    let btn = move |m: FolderMode, label: &'static str| {
        view! {
            <button
                class="fdb-mode-btn"
                role="tab"
                aria-selected=move || (mode.get() == m).to_string()
                class:active=move || mode.get() == m
                on:click=move |_| store.set_folder_mode(m)
            >{label}</button>
        }
    };
    view! {
        <div class="fdb-mode-bar" role="tablist" aria-label="Folder view mode">
            {btn(FolderMode::Files, "Files")}
            {btn(FolderMode::Table, "Table")}
            {btn(FolderMode::Kanban, "Board")}
            {btn(FolderMode::Gallery, "Gallery")}
        </div>
    }
}

fn meta_badges(row: &FolderViewRow) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(p) = row.page_count {
        out.push(format!("{p} page{}", if p == 1 { "" } else { "s" }));
    }
    if let Some(sheets) = &row.sheet_names {
        if !sheets.is_empty() {
            out.push(format!("{} sheet{}", sheets.len(), if sheets.len() == 1 { "" } else { "s" }));
        }
    }
    if let Some(s) = row.slide_count {
        out.push(format!("{s} slide{}", if s == 1 { "" } else { "s" }));
    }
    out
}

/// A property name as a heading: "due_date" → "Due date".
fn sentence(key: &str) -> String {
    let k = key.replace(['_', '-'], " ");
    let mut c = k.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn parse_tags_input(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().trim_start_matches('#').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn matches_query(row: &FolderViewRow, q: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    row.name.to_ascii_lowercase().contains(q)
        || row.title.to_ascii_lowercase().contains(q)
        || row.path.to_ascii_lowercase().contains(q)
        || row.tags.iter().any(|t| t.to_ascii_lowercase().contains(q))
}

#[component]
pub fn FolderDbView(
    root: u32,
    folder_path: String,
    folder_name: String,
) -> impl IntoView {
    let store = use_store();
    let mode = store.folder_mode;
    let subfolders = RwSignal::new(false);
    let group = RwSignal::new(String::new());
    let filter_tag = RwSignal::new(String::new());
    let search_q = RwSignal::new(String::new());
    let sort_by = RwSignal::new("name".to_string());
    let sort_asc = RwSignal::new(true);
    let group_by = RwSignal::new(String::new());
    let reload_tick = RwSignal::new(0u64);
    let data: RwSignal<Option<FolderViewResult>> = RwSignal::new(None);
    let error_msg: RwSignal<Option<String>> = RwSignal::new(None);

    let fp_eff = folder_path.clone();
    Effect::new(move |_| {
        let _tick = reload_tick.get();
        // Files added, renamed or deleted meanwhile.
        store.trees.track();
        let inc = subfolders.get();
        let tag = filter_tag.get();
        let sb = sort_by.get();
        let dir = if sort_asc.get() { "asc" } else { "desc" };
        let fp = fp_eff.clone();
        spawn(async move {
            let q = FolderViewQuery {
                root,
                folder_path: &fp,
                include_subfolders: Some(inc),
                filter_ext: None,
                filter_tag: (!tag.is_empty()).then_some(tag.as_str()),
                sort_by: Some(sb.as_str()),
                sort_dir: Some(dir),
            };
            match query_folder_view(&q).await {
                Ok(res) => {
                    if group_by.get_untracked().is_empty() {
                        if res.prop_keys.iter().any(|k| k == "status") {
                            group_by.set("status".into());
                        } else {
                            group_by.set("tag".into());
                        }
                    }
                    error_msg.set(None);
                    data.set(Some(res));
                }
                Err(e) => error_msg.set(Some(e)),
            }
        });
    });

    let toggle_sort = move |col: String| {
        if sort_by.get_untracked() == col {
            sort_asc.update(|a| *a = !*a);
        } else {
            sort_by.set(col);
            sort_asc.set(true);
        }
    };

    let open_file = move |path: String| {
        spawn(async move { store.open_entry(root, &path, None).await });
    };

    let save_prop = move |path: String, key: String, val: String| {
        spawn(async move {
            if let Err(e) = update_note_property(root, &path, &key, &val).await {
                toast_err(e);
            } else {
                reload_tick.update(|t| *t += 1);
            }
        });
    };

    let save_tags = move |path: String, raw: String| {
        let tags = parse_tags_input(&raw);
        spawn(async move {
            if let Err(e) = set_tags(root, &path, &tags).await {
                toast_err(e);
            } else {
                reload_tick.update(|t| *t += 1);
            }
        });
    };

    view! {
        <div class="folder-view fdb-view">
            <div class="folder-header fdb-header">
                <div class="fdb-title-row">
                    <h1>{folder_name}</h1>
                    <FolderModeBar/>
                </div>
                <div class="fdb-controls">
                    <label class="fdb-check" title="Also list the files in the folders below this one">
                        <input type="checkbox"
                            prop:checked=move || subfolders.get()
                            on:change=move |ev| subfolders.set(event_target_checked(&ev))/>
                        <span>"Include subfolders"</span>
                    </label>
                    <div class="fdb-type-pills" role="group" aria-label="File type filter">
                        {move || {
                            // Only the types that are here.
                            let kinds: Vec<String> = data.with(|d| d.as_ref().map(|r| r.rows.iter().map(|x| x.kind.clone()).collect()).unwrap_or_default());
                            let here: Vec<&'static str> = TYPE_GROUPS.iter().filter(|(_, k)| kinds.iter().any(|x| k.contains(&x.as_str()))).map(|(g, _)| *g).collect();
                            let pills = if here.len() < 2 && group.get().is_empty() { Vec::new() } else { std::iter::once("").chain(here).collect() };
                            pills
                                .into_iter()
                                .map(|g| view! {
                                    <button class="fdb-type-pill" class:active=move || group.get() == g aria-pressed=move || (group.get() == g).to_string()
                                        on:click=move |_| group.set(g.to_string())>{if g.is_empty() { "All" } else { g }}</button>
                                })
                                .collect_view()
                        }}
                    </div>
                    <select class="fdb-select" aria-label="Filter by tag" hidden=move || filter_tag.with(|t| t.is_empty()) && data.with(|d| d.as_ref().is_none_or(|r| r.all_tags.is_empty()))
                        prop:value=move || filter_tag.get()
                        on:change=move |ev| filter_tag.set(event_target_value(&ev))>
                        <option value="">"All tags"</option>
                        {move || data.with(|d| d.as_ref().map(|r| r.all_tags.clone()).unwrap_or_default())
                            .into_iter()
                            .map(|tag| view! { <option value=tag.clone()>{format!("#{tag}")}</option> })
                            .collect_view()}
                    </select>
                    {move || (mode.get() == FolderMode::Kanban).then(|| {
                        let mut prop_keys = data.with(|d| d.as_ref().map(|r| r.prop_keys.clone()).unwrap_or_default());
                        prop_keys.retain(|k| k != "tags" && k != "title");
                        for required in ["priority", "status"] {
                            if !prop_keys.iter().any(|k| k == required) {
                                prop_keys.insert(0, required.to_string());
                            }
                        }
                        view! {
                            <select class="fdb-select" aria-label="Group by"
                                prop:value=move || group_by.get()
                                on:change=move |ev| group_by.set(event_target_value(&ev))>
                                <option value="tag">"Columns: tag"</option>
                                {prop_keys.into_iter().map(|k| {
                                    let lbl = format!("Columns: {k}");
                                    let on = group_by.get_untracked() == k;
                                    view! { <option value=k selected=on>{lbl}</option> }
                                }).collect_view()}
                            </select>
                        }
                    })}
                    <div class="folder-filter">
                        {icon_view("search", "")}
                        <input placeholder="Filter" spellcheck="false" autocomplete="off"
                            prop:value=move || search_q.get()
                            on:input=move |ev| search_q.set(event_target_value(&ev))/>
                    </div>
                </div>
            </div>

            {move || {
                if let Some(err) = error_msg.get() {
                    return view! { <div class="fdb-empty">{format!("Could not load folder view: {err}")}</div> }.into_any();
                }
                let Some(res) = data.get() else {
                    return view! { <div class="fdb-empty">"Loading\u{2026}"</div> }.into_any();
                };
                let q = search_q.get().trim().to_ascii_lowercase();
                let g = group.get();
                let _ = store.show_build.get();
                let mut rows: Vec<FolderViewRow> = res
                    .rows
                    .into_iter()
                    .filter(|r| in_group(&r.kind, &g) && matches_query(r, &q) && !store.is_hidden_build_file(root, &r.path))
                    .collect();
                if sort_by.get() == "name" {
                    // As in the file tree: "Week 2" before "Week 10".
                    rows.sort_by(|a, b| natural_cmp(&a.name, &b.name));
                    if !sort_asc.get() {
                        rows.reverse();
                    }
                }
                if rows.is_empty() {
                    let filtering = !q.is_empty() || !g.is_empty() || !filter_tag.get().is_empty();
                    return if filtering {
                        view! { <div class="fdb-empty">"No files match the filters."</div> }.into_any()
                    } else if !subfolders.get() {
                        view! {
                            <div class="fdb-empty"><p>"There are no files directly in this folder."</p>
                                <button class="btn small" on:click=move |_| subfolders.set(true)>"Include subfolders"</button></div>
                        }.into_any()
                    } else {
                        view! { <div class="fdb-empty">"There are no files in this folder."</div> }.into_any()
                    };
                }
                // Tags and the title have their own column.
                let prop_keys: Vec<String> = res.prop_keys.into_iter().filter(|k| k != "tags" && k != "title").collect();

                match mode.get() {
                    FolderMode::Table => {
                        let sort_hdr = |key: String, label: String| {
                            let by = format!("Sort by {}", label.to_lowercase());
                            let k_act = key.clone();
                            let k_arr = key.clone();
                            let k_clk = key;
                            view! {
                                <th class="fdb-th">
                                    <button class="sort-col" title=by class:active=move || sort_by.get() == k_act
                                        on:click=move |_| toggle_sort(k_clk.clone())>
                                        <span>{label}</span>
                                        {move || (sort_by.get() == k_arr).then(|| icon_view(if sort_asc.get() { "sortAsc" } else { "sortDesc" }, "sort-arrow"))}
                                    </button>
                                </th>
                            }
                        };
                        view! {
                            <div class="fdb-table-wrap">
                                <table class="fdb-table">
                                    <thead>
                                        <tr>
                                            {sort_hdr("name".into(), "Name".into())}
                                            {sort_hdr("ext".into(), "Type".into())}
                                            <th class="fdb-th">"Tags"</th>
                                            {prop_keys.iter().map(|pk| sort_hdr(pk.clone(), sentence(pk))).collect_view()}
                                            {sort_hdr("modified".into(), "Modified".into())}
                                        </tr>
                                    </thead>
                                    <tbody>
                                        {rows.into_iter().map(|row| {
                                            let p_open = row.path.clone();
                                            let p_tags = row.path.clone();
                                            let title = if row.title.is_empty() { row.name.clone() } else { row.title.clone() };
                                            let prop_cells = prop_keys.iter().map(|pk| {
                                                let cur = row.props.get(pk).cloned().unwrap_or_default();
                                                let cur_b = cur.clone();
                                                let cur_k = cur.clone();
                                                let p_b = row.path.clone();
                                                let k_b = pk.clone();
                                                let label = format!("{} of {}", sentence(pk), row.name);
                                                view! {
                                                    <td class="fdb-td">
                                                        <input class="fdb-cell-input" value=cur aria-label=label
                                                            on:blur=move |ev| {
                                                                let next = event_target_value(&ev);
                                                                if next != cur_b {
                                                                    save_prop(p_b.clone(), k_b.clone(), next);
                                                                }
                                                            }
                                                            on:keydown=move |ev| cell_key(ev, &cur_k)/>
                                                    </td>
                                                }
                                            }).collect_view();
                                            view! {
                                                <tr class="fdb-tr">
                                                    <td class="fdb-td fdb-name-cell">
                                                        <button class="fdb-open-btn" title=row.path.clone() on:click=move |_| open_file(p_open.clone())>
                                                            {kind_icon_static(&row.kind)}
                                                            <span>{title}</span>
                                                        </button>
                                                    </td>
                                                    <td class="fdb-td muted">{kind_label(&row.kind)}</td>
                                                    <td class="fdb-td">
                                                        <TagCell tags=row.tags.clone() save=move |raw| save_tags(p_tags.clone(), raw)/>
                                                    </td>
                                                    {prop_cells}
                                                    <td class="fdb-td muted fdb-date" title=fmt_full(row.modified)>{fmt_when(row.modified)}</td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                    </tbody>
                                </table>
                            </div>
                        }.into_any()
                    }
                    FolderMode::Kanban => {
                        let gb = group_by.get();
                        let is_tag = gb == "tag" || gb.is_empty();
                        let mut cols: BTreeMap<String, Vec<FolderViewRow>> = BTreeMap::new();
                        for r in rows {
                            let col_key = if is_tag {
                                r.tags.first().cloned().unwrap_or_else(|| NO_VALUE_KEY.into())
                            } else {
                                r.props.get(&gb).filter(|v| !v.trim().is_empty()).cloned().unwrap_or_else(|| NO_VALUE_KEY.into())
                            };
                            cols.entry(col_key).or_default().push(r);
                        }
                        let mut cols: Vec<(String, Vec<FolderViewRow>)> = cols.into_iter().collect();
                        cols.sort_by(|a, b| column_order(&a.0, &b.0));
                        let mut col_names: Vec<String> = cols.iter().map(|c| c.0.clone()).collect();
                        if !col_names.iter().any(|c| c == NO_VALUE_KEY) {
                            col_names.push(NO_VALUE_KEY.into());
                        }
                        let none_label = if is_tag { "No tag".to_string() } else { format!("No {}", gb.replace(['_', '-'], " ")) };
                        let col_label = move |c: &str| if c == NO_VALUE_KEY { none_label.clone() } else if is_tag { format!("#{c}") } else { c.to_string() };
                        view! {
                            <div class="fdb-kanban">
                                {cols.into_iter().map(|(col_name, items)| {
                                    let count = items.len();
                                    let target_cols = col_names.clone();
                                    let gb_card = gb.clone();
                                    let col_label = col_label.clone();
                                    view! {
                                        <section class="fdb-col">
                                            <header class="fdb-col-head">
                                                <strong>{col_label(&col_name)}</strong>
                                                <span class="fdb-col-count">{count}</span>
                                            </header>
                                            <div class="fdb-col-cards">
                                                {items.into_iter().map(|row| {
                                                    let p_open = row.path.clone();
                                                    let p_move = row.path.clone();
                                                    let title = if row.title.is_empty() { row.name.clone() } else { row.title.clone() };
                                                    let badges = meta_badges(&row);
                                                    let move_opts = target_cols.clone();
                                                    let cur_col = col_name.clone();
                                                    let cur_col_m = col_name.clone();
                                                    let existing_tags = row.tags.clone();
                                                    let gb_m = gb_card.clone();
                                                    view! {
                                                        <article class="fdb-card">
                                                            <button class="fdb-card-open" on:click=move |_| open_file(p_open.clone())>
                                                                <div class="fdb-card-title">{kind_icon_static(&row.kind)}<span>{title}</span></div>
                                                                <div class="fdb-card-meta">
                                                                    <span class="fdb-badge">{kind_label(&row.kind)}</span>
                                                                    {badges.into_iter().map(|b| view! { <span class="fdb-badge">{b}</span> }).collect_view()}
                                                                </div>
                                                            </button>
                                                            <div class="fdb-card-move">
                                                                <select class="fdb-move-select" aria-label="Move to column"
                                                                    prop:value=cur_col.clone()
                                                                    on:change=move |ev| {
                                                                        let next = event_target_value(&ev);
                                                                        if next == cur_col_m {
                                                                            return;
                                                                        }
                                                                        if is_tag {
                                                                            let mut updated: Vec<String> = existing_tags
                                                                                .iter()
                                                                                .filter(|t| *t != &cur_col_m)
                                                                                .cloned()
                                                                                .collect();
                                                                            if next != NO_VALUE_KEY && !updated.iter().any(|t| t == &next) {
                                                                                updated.push(next);
                                                                            }
                                                                            save_tags(p_move.clone(), updated.join(", "));
                                                                        } else {
                                                                            let val = if next == NO_VALUE_KEY { String::new() } else { next };
                                                                            save_prop(p_move.clone(), gb_m.clone(), val);
                                                                        }
                                                                    }>
                                                                    {move_opts.into_iter().map(|c| {
                                                                        let selected = c == cur_col;
                                                                        let val = c.clone();
                                                                        view! { <option value=val selected=selected>{col_label(&c)}</option> }
                                                                    }).collect_view()}
                                                                </select>
                                                            </div>
                                                        </article>
                                                    }
                                                }).collect_view()}
                                            </div>
                                        </section>
                                    }
                                }).collect_view()}
                            </div>
                        }.into_any()
                    }
                    FolderMode::Gallery | FolderMode::Files => {
                        view! {
                            <div class="fdb-gallery">
                                {rows.into_iter().map(|row| {
                                    let p_open = row.path.clone();
                                    let title = if row.title.is_empty() { row.name.clone() } else { row.title.clone() };
                                    let badges = meta_badges(&row);
                                    let tags = row.tags.clone();
                                    let props: Vec<(String, String)> = row.props.into_iter().filter(|(k, v)| k != "tags" && k != "title" && !v.trim().is_empty()).take(4).collect();
                                    view! {
                                        <button class="fdb-gcard" title=row.path.clone() on:click=move |_| open_file(p_open.clone())>
                                            <div class="fdb-gcard-head">
                                                {kind_icon_static(&row.kind)}
                                                <span class="fdb-gcard-ext">{kind_label(&row.kind)}</span>
                                                <span class="fdb-gcard-date" title=fmt_full(row.modified)>{fmt_when(row.modified)}</span>
                                            </div>
                                            <div class="fdb-gcard-title">{title}</div>
                                            {(!badges.is_empty()).then(|| view! {
                                                <div class="fdb-card-meta">
                                                    {badges.into_iter().map(|b| view! { <span class="fdb-badge">{b}</span> }).collect_view()}
                                                </div>
                                            })}
                                            {(!tags.is_empty()).then(|| view! {
                                                <div class="fdb-card-meta">
                                                    {tags.into_iter().take(4).map(|t| view! { <span class="fdb-tag">{format!("#{t}")}</span> }).collect_view()}
                                                </div>
                                            })}
                                            {(!props.is_empty()).then(|| view! {
                                                <div class="fdb-gcard-props">
                                                    {props.into_iter().map(|(k, v)| view! {
                                                        <div class="fdb-prop-line"><span class="muted">{format!("{}: ", sentence(&k))}</span><span>{v}</span></div>
                                                    }).collect_view()}
                                                </div>
                                            })}
                                        </button>
                                    }
                                }).collect_view()}
                            </div>
                        }.into_any()
                    }
                }
            }}
        </div>
    }
}
