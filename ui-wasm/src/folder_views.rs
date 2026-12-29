//! Folder-as-a-Database views: Table, Gallery, Board, List, Timeline and Chart.

use leptos::prelude::*;
use notedeck_types::{FolderViewResult, FolderViewRow};

use crate::folder::{fmt_full, fmt_when};
use crate::folder_board::{BoardView, ListView};
use crate::folder_chart::ChartView;
use crate::folder_groups::{can_group, default_group, display_value, is_number};
use crate::folder_relations::{all_links, refs_of, rollup_cell, Relations, RelationCell, RollupDialog};
use crate::folder_timeline::TimelineView;
use crate::state::{use_store, Store};
use crate::table_formulas::{
    cmp_val, compute_agg, eval_formula, load_table_config, parse_formula, prop_ref_snippet,
    save_table_config, AggKind, Expr, FormulaCol, FormulaRow, RollupCol, TableConfig, Val,
};
use crate::tauri::{query_folder_view, resolve_relations, set_tags, update_note_property, FolderViewQuery};
use crate::util::{display_name, icon_view, kind_icon_static, kind_label, natural_cmp, spawn, storage_get, storage_set, toast_err};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderMode {
    Files,
    Table,
    Gallery,
    Board,
    List,
    Timeline,
    Chart,
}

impl FolderMode {
    pub fn from_storage() -> Self {
        match storage_get("ndFolderMode").as_deref() {
            Some("table") => Self::Table,
            Some("gallery") => Self::Gallery,
            // "kanban" was saved by an earlier board view.
            Some("board" | "kanban") => Self::Board,
            Some("list") => Self::List,
            Some("timeline") => Self::Timeline,
            Some("chart") => Self::Chart,
            _ => Self::Files,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Table => "table",
            Self::Gallery => "gallery",
            Self::Board => "board",
            Self::List => "list",
            Self::Timeline => "timeline",
            Self::Chart => "chart",
        }
    }
}

impl Store {
    pub fn set_folder_mode(self, mode: FolderMode) {
        self.folder_mode.set(mode);
        storage_set("ndFolderMode", mode.as_str());
    }
}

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
pub(crate) fn cell_key(ev: web_sys::KeyboardEvent, old: &str) {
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
            {btn(FolderMode::Gallery, "Gallery")}
            {btn(FolderMode::Board, "Board")}
            {btn(FolderMode::List, "List")}
            {btn(FolderMode::Timeline, "Timeline")}
            {btn(FolderMode::Chart, "Chart")}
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
pub(crate) fn sentence(key: &str) -> String {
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

#[derive(Clone, Debug)]
struct FormulaDraft {
    editing_id: Option<String>,
    name: String,
    expr: String,
}

const FORMULA_SNIPPETS: &[(&str, &str)] = &[
    ("if()", "if(cond, a, b)"),
    ("round()", "round(n, 2)"),
    ("abs()", "abs(n)"),
    ("min()", "min(a, b)"),
    ("max()", "max(a, b)"),
    ("concat()", "concat(a, b)"),
    ("len()", "len(s)"),
    ("lower()", "lower(s)"),
    ("upper()", "upper(s)"),
    ("coalesce()", "coalesce(a, b)"),
];

fn append_snippet(current: &str, snippet: &str) -> String {
    if current.is_empty() {
        return snippet.to_string();
    }
    let needs_space = current
        .chars()
        .last()
        .is_some_and(|c| !c.is_whitespace() && !matches!(c, '(' | ',' | '+' | '-' | '*' | '/' | '%' | '!'));
    if needs_space {
        format!("{current} {snippet}")
    } else {
        format!("{current}{snippet}")
    }
}

fn formula_col_key(id: &str) -> String {
    format!("formula:{id}")
}

pub(crate) fn row_formula_ctx(row: &FolderViewRow) -> FormulaRow<'_> {
    FormulaRow {
        name: &row.name,
        path: &row.path,
        ext: &row.ext,
        size: row.size,
        props: &row.props,
    }
}

fn apply_cfg_update(
    root: u32,
    folder_path: &str,
    table_cfg: RwSignal<TableConfig>,
    f: impl FnOnce(&mut TableConfig),
) {
    let mut next = table_cfg.get_untracked();
    f(&mut next);
    save_table_config(root, folder_path, &next);
    table_cfg.set(next);
}

/// The title of a row, or its file name.
pub(crate) fn row_title(row: &FolderViewRow) -> String {
    if row.title.is_empty() { display_name(&row.name).to_string() } else { row.title.clone() }
}

/// What a card shows of a file, in the gallery and on the board.
pub(crate) fn card_body(row: FolderViewRow) -> impl IntoView {
    let title = row_title(&row);
    let badges = meta_badges(&row);
    let tags = row.tags.clone();
    // Not the page's own settings (editor, icon, font, lock): they say nothing about the file.
    let props: Vec<(String, String)> = row.props.into_iter().filter(|(k, v)| can_group(k) && !v.trim().is_empty()).take(4).collect();
    view! {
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
    }
}

/// What the grouped, timeline and chart views share with the folder view.
#[derive(Clone, Copy)]
pub(crate) struct ViewCtx {
    pub store: Store,
    pub root: u32,
    pub folder: StoredValue<String>,
    pub cfg: RwSignal<TableConfig>,
    reload_tick: RwSignal<u64>,
    /// Where the board and the timeline are scrolled to, kept while they are drawn again.
    pub scroll: StoredValue<(i32, Option<i32>)>,
}

impl ViewCtx {
    /// Read the folder again.
    pub fn reload(self) {
        let _ = self.reload_tick.try_update(|t| *t += 1);
    }

    /// Change the folder's settings and draw it again.
    pub fn update(self, f: impl FnOnce(&mut TableConfig)) {
        apply_cfg_update(self.root, &self.folder.get_value(), self.cfg, f);
    }

    /// Save a setting without drawing the view again.
    pub fn remember(self, f: impl FnOnce(&mut TableConfig)) {
        let mut next = self.cfg.get_untracked();
        f(&mut next);
        save_table_config(self.root, &self.folder.get_value(), &next);
        self.cfg.update_untracked(|c| *c = next);
    }

    pub fn open(self, path: String) {
        let (store, root) = (self.store, self.root);
        spawn(async move { store.open_entry(root, &path, None).await });
    }
}

/// The "Group by" menu.
pub(crate) fn group_control(ctx: ViewCtx, keys: &[String], current: &str) -> impl IntoView {
    let mut keys = keys.to_vec();
    if !keys.iter().any(|k| k == current) {
        keys.push(current.to_string());
    }
    let current = current.to_string();
    view! {
        <label class="fdb-pick">
            <span>"Group by"</span>
            <select class="fdb-select" on:change=move |ev| {
                let value = event_target_value(&ev);
                ctx.update(|c| c.group_by = value);
            }>
                {keys.into_iter().map(|k| {
                    let on = k == current;
                    view! { <option value=k.clone() selected=on>{sentence(&k)}</option> }
                }).collect_view()}
            </select>
        </label>
    }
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
    let reload_tick = RwSignal::new(0u64);
    let data: RwSignal<Option<FolderViewResult>> = RwSignal::new(None);
    let error_msg: RwSignal<Option<String>> = RwSignal::new(None);

    let fp_store = StoredValue::new(folder_path.clone());
    let table_cfg: RwSignal<TableConfig> = RwSignal::new(load_table_config(root, &folder_path));
    let formula_draft: RwSignal<Option<FormulaDraft>> = RwSignal::new(None);
    // A deleted rollup column can't be sorted by.
    Effect::new(move |_| {
        let sorted = sort_by.get();
        let Some(id) = sorted.strip_prefix("rollup:") else { return };
        if table_cfg.with(|c| !c.rollups.iter().any(|r| r.id == id)) {
            sort_by.set("name".to_string());
            sort_asc.set(true);
        }
    });
    let rollup_draft: RwSignal<Option<RollupCol>> = RwSignal::new(None);
    let ctx = ViewCtx { store, root, folder: fp_store, cfg: table_cfg, reload_tick, scroll: StoredValue::new((0, None)) };

    // Where the links in properties lead, asked for all rows at once.
    let relations: RwSignal<Relations> = RwSignal::new(Relations::new());
    let asked_links = StoredValue::new(0u64);
    Effect::new(move |_| {
        let links = data.with(|d| d.as_ref().map(|r| all_links(&r.rows)).unwrap_or_default());
        let asked = asked_links.get_value() + 1;
        asked_links.set_value(asked);
        spawn(async move {
            let found = if links.is_empty() { Ok(Vec::new()) } else { resolve_relations(root, &links).await };
            if asked_links.try_get_value() != Some(asked) {
                return;
            }
            match found {
                Ok(notes) => {
                    let next: Relations = links.into_iter().zip(notes).filter_map(|(l, n)| n.map(|n| (l, n))).collect();
                    if relations.with_untracked(|r| *r != next) {
                        relations.set(next);
                    }
                }
                Err(e) => toast_err(e),
            }
        });
    });

    let set_agg = move |col_key: String, kind: AggKind| {
        let fp = fp_store.get_value();
        apply_cfg_update(root, &fp, table_cfg, |cfg| cfg.set_agg(col_key, kind));
    };

    let fp_eff = folder_path.clone();
    let asked_last = StoredValue::new(0u64);
    Effect::new(move |_| {
        let _tick = reload_tick.get();
        // Files added, renamed or deleted meanwhile.
        store.trees.track();
        store.index_rev.track();
        let inc = subfolders.get();
        let tag = filter_tag.get();
        let sb = sort_by.get();
        let dir = if sort_asc.get() { "asc" } else { "desc" };
        let fp = fp_eff.clone();
        // Answers can arrive out of order: only the newest question's counts.
        let asked = asked_last.get_value() + 1;
        asked_last.set_value(asked);
        spawn(async move {
            let sb_q = if sb.starts_with("formula:") || sb.starts_with("rollup:") { "name" } else { sb.as_str() };
            let q = FolderViewQuery {
                root,
                folder_path: &fp,
                include_subfolders: Some(inc),
                filter_ext: None,
                filter_tag: (!tag.is_empty()).then_some(tag.as_str()),
                sort_by: Some(sb_q),
                sort_dir: Some(dir),
            };
            let answer = query_folder_view(&q).await;
            if asked_last.try_get_value() != Some(asked) {
                return;
            }
            match answer {
                Ok(res) => {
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
                // Grouping leaves out the page header and settings.
                let group_keys: Vec<String> = res.prop_keys.iter().filter(|k| can_group(k)).cloned().collect();
                // Tags and the title have their own column.
                let prop_keys: Vec<String> = res.prop_keys.into_iter().filter(|k| k != "tags" && k != "title").collect();
                let cfg = table_cfg.get();
                let formulas: Vec<(FormulaCol, Result<Expr, String>)> = cfg
                    .formulas
                    .iter()
                    .map(|f| (f.clone(), parse_formula(&f.expr)))
                    .collect();

                let cur_sort = sort_by.get();
                if let Some(fid) = cur_sort.strip_prefix("formula:") {
                    if let Some((_, Ok(expr))) = formulas.iter().find(|(f, _)| f.id == fid) {
                        let asc = sort_asc.get();
                        rows.sort_by(|a, b| {
                            let va = eval_formula(expr, &row_formula_ctx(a)).unwrap_or(Val::Null);
                            let vb = eval_formula(expr, &row_formula_ctx(b)).unwrap_or(Val::Null);
                            let ord = cmp_val(&va, &vb);
                            // Keep empty values at the bottom in both directions.
                            if matches!(va, Val::Null) || matches!(vb, Val::Null) {
                                ord
                            } else if asc {
                                ord
                            } else {
                                ord.reverse()
                            }
                        });
                    }
                }

                if let Some(rid) = cur_sort.strip_prefix("rollup:") {
                    if let Some(col) = cfg.rollups.iter().find(|r| r.id == rid) {
                        let found = relations.get();
                        let asc = sort_asc.get();
                        rows.sort_by(|a, b| {
                            let va = Val::from_prop(&rollup_cell(a, col, &found));
                            let vb = Val::from_prop(&rollup_cell(b, col, &found));
                            let ord = cmp_val(&va, &vb);
                            if asc || matches!(va, Val::Null) || matches!(vb, Val::Null) { ord } else { ord.reverse() }
                        });
                    }
                }

                let group_prop = || default_group(&cfg.group_by, &group_keys, &rows);

                match mode.get() {
                    FolderMode::Board => {
                        let prop = group_prop();
                        view! { <BoardView ctx=ctx rows=rows keys=group_keys prop=prop/> }.into_any()
                    }
                    FolderMode::List => {
                        let prop = group_prop();
                        view! { <ListView ctx=ctx rows=rows keys=group_keys prop=prop/> }.into_any()
                    }
                    FolderMode::Chart => {
                        let prop = group_prop();
                        view! { <ChartView ctx=ctx rows=rows keys=group_keys prop=prop/> }.into_any()
                    }
                    FolderMode::Timeline => view! { <TimelineView ctx=ctx rows=rows keys=group_keys/> }.into_any(),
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

                        // Pre-evaluate every formula column once per filtered row so body and footer stay in sync.
                        let formula_evals: Vec<Vec<Result<Val, String>>> = formulas
                            .iter()
                            .map(|(_, parsed)| {
                                rows.iter()
                                    .map(|r| match parsed {
                                        Ok(expr) => eval_formula(expr, &row_formula_ctx(r)),
                                        Err(e) => Err(e.clone()),
                                    })
                                    .collect()
                            })
                            .collect();

                        let rollups = cfg.rollups.clone();
                        let found = relations.get();
                        let rollup_vals: Vec<Vec<String>> = rollups
                            .iter()
                            .map(|col| rows.iter().map(|r| rollup_cell(r, col, &found)).collect())
                            .collect();
                        let relation_keys: Vec<String> =
                            prop_keys.iter().filter(|k| rows.iter().any(|r| !refs_of(r, k).is_empty())).cloned().collect();
                        let relation_keys = StoredValue::new(relation_keys);
                        let rollup_open = Memo::new(move |_| rollup_draft.with(|d| d.as_ref().map(|d| d.id.clone())));

                        // Collect summary values over the CURRENTLY FILTERED rows.
                        let name_vals: Vec<String> = rows
                            .iter()
                            .map(|r| if r.title.is_empty() { display_name(&r.name).to_string() } else { r.title.clone() })
                            .collect();
                        let type_vals: Vec<String> = rows.iter().map(|r| kind_label(&r.kind).to_string()).collect();
                        let tag_vals: Vec<String> = rows.iter().map(|r| r.tags.join(", ")).collect();
                        let prop_val_cols: Vec<Vec<String>> = prop_keys
                            .iter()
                            .map(|pk| rows.iter().map(|r| r.props.get(pk).cloned().unwrap_or_default()).collect())
                            .collect();
                        let formula_val_cols: Vec<Vec<String>> = formula_evals
                            .iter()
                            .map(|col| {
                                col.iter()
                                    .map(|res| res.as_ref().map(Val::to_display).unwrap_or_default())
                                    .collect()
                            })
                            .collect();
                        let modified_vals: Vec<String> = rows
                            .iter()
                            .map(|r| if r.modified > 0 { fmt_when(r.modified) } else { String::new() })
                            .collect();

                        let agg_cell = |col_key: String, col_label: String, vals: &[String]| {
                            let cur_agg = cfg.agg_for(&col_key);
                            let agg_res = compute_agg(cur_agg, vals);
                            let aria = format!("Summary calculation for {col_label}");
                            let col_key_c = col_key.clone();
                            let has_agg = agg_res.is_some();
                            let sum_title = agg_res
                                .as_ref()
                                .map(|r| format!("{}: {}", r.label, r.value))
                                .unwrap_or_else(|| "Calculate".into());
                            view! {
                                <td class="fdb-sum-cell">
                                    <div class="fdb-sum-inner" class:has-agg=has_agg title=sum_title>
                                        <span class="fdb-sum-display">
                                            {match agg_res {
                                                Some(ar) => view! {
                                                    <span class="fdb-sum-label">{ar.label}</span>
                                                    <span class="fdb-sum-val">{ar.value}</span>
                                                }.into_any(),
                                                None => view! {
                                                    <span class="fdb-sum-hint">"Calculate"</span>
                                                }.into_any(),
                                            }}
                                        </span>
                                        <select class="fdb-agg-select" aria-label=aria prop:value=cur_agg.as_str()
                                            on:change=move |ev| set_agg(col_key_c.clone(), AggKind::from_str_opt(&event_target_value(&ev)))>
                                            {AggKind::ALL.iter().map(|k| view! {
                                                <option value=k.as_str() selected=*k == cur_agg>{k.label()}</option>
                                            }).collect_view()}
                                        </select>
                                    </div>
                                </td>
                            }
                        };

                        let sample_row_opt = StoredValue::new(rows.first().cloned());
                        let prop_keys_for_modal = StoredValue::new(prop_keys.clone());
                        let modal_open = Memo::new(move |_| formula_draft.with(|d| d.is_some()));
                        let open_new_formula = move |_| {
                            formula_draft.set(Some(FormulaDraft {
                                editing_id: None,
                                name: String::new(),
                                expr: String::new(),
                            }));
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
                                            {formulas.iter().map(|(f, _)| {
                                                let fk = formula_col_key(&f.id);
                                                let fk_act = fk.clone();
                                                let fk_arr = fk.clone();
                                                let fk_clk = fk;
                                                let f_edit = f.clone();
                                                let by = format!("Sort by {}", f.name);
                                                let edit_title = format!("Edit formula {}", f.name);
                                                view! {
                                                    <th class="fdb-th fdb-th-formula">
                                                        <div class="fdb-th-formula-inner">
                                                            <button class="sort-col" title=by class:active=move || sort_by.get() == fk_act
                                                                on:click=move |_| toggle_sort(fk_clk.clone())>
                                                                <span class="fdb-fx" aria-hidden="true">"ƒx"</span>
                                                                <span>{f.name.clone()}</span>
                                                                {move || (sort_by.get() == fk_arr).then(|| icon_view(if sort_asc.get() { "sortAsc" } else { "sortDesc" }, "sort-arrow"))}
                                                            </button>
                                                            <button class="fdb-formula-edit-btn" title=edit_title aria-label="Edit formula"
                                                                on:click=move |_| formula_draft.set(Some(FormulaDraft {
                                                                    editing_id: Some(f_edit.id.clone()),
                                                                    name: f_edit.name.clone(),
                                                                    expr: f_edit.expr.clone(),
                                                                }))>
                                                                {icon_view("edit", "")}
                                                            </button>
                                                        </div>
                                                    </th>
                                                }
                                            }).collect_view()}
                                            {rollups.iter().map(|col| {
                                                let key = format!("rollup:{}", col.id);
                                                let (k_act, k_arr, k_clk) = (key.clone(), key.clone(), key);
                                                let edit = col.clone();
                                                let by = format!("Sort by {}", col.name);
                                                let edit_title = format!("Edit rollup {}", col.name);
                                                view! {
                                                    <th class="fdb-th fdb-th-formula">
                                                        <div class="fdb-th-formula-inner">
                                                            <button class="sort-col" title=by class:active=move || sort_by.get() == k_act
                                                                on:click=move |_| toggle_sort(k_clk.clone())>
                                                                <span class="fdb-fx" aria-hidden="true">"\u{2197}"</span>
                                                                <span>{col.name.clone()}</span>
                                                                {move || (sort_by.get() == k_arr).then(|| icon_view(if sort_asc.get() { "sortAsc" } else { "sortDesc" }, "sort-arrow"))}
                                                            </button>
                                                            <button class="fdb-formula-edit-btn" title=edit_title aria-label="Edit rollup"
                                                                on:click=move |_| rollup_draft.set(Some(edit.clone()))>
                                                                {icon_view("edit", "")}
                                                            </button>
                                                        </div>
                                                    </th>
                                                }
                                            }).collect_view()}
                                            {sort_hdr("modified".into(), "Modified".into())}
                                            <th class="fdb-th fdb-th-add">
                                                <button class="fdb-add-formula-btn" title="Add formula column" on:click=open_new_formula>
                                                    {icon_view("plus", "")}
                                                    <span>"Formula"</span>
                                                </button>
                                                <button class="fdb-add-formula-btn" title="Add rollup column"
                                                    on:click=move |_| {
                                                        let relation = relation_keys.with_value(|k| k.first().cloned().unwrap_or_default());
                                                        rollup_draft.set(Some(RollupCol { relation, property: "title".into(), ..Default::default() }));
                                                    }>
                                                    {icon_view("plus", "")}
                                                    <span>"Rollup"</span>
                                                </button>
                                            </th>
                                        </tr>
                                    </thead>
                                    <tbody>
                                        {rows.into_iter().enumerate().map(|(r_idx, row)| {
                                            let p_open = row.path.clone();
                                            let p_tags = row.path.clone();
                                            let label_name = display_name(&row.name).to_string();
                                            let title = if row.title.is_empty() { label_name.clone() } else { row.title.clone() };
                                            let prop_cells = prop_keys.iter().map(|pk| {
                                                let links = refs_of(&row, pk);
                                                if !links.is_empty() {
                                                    let text = display_value(
                                                        row.props.get(pk).map_or("", String::as_str),
                                                        row.prop_types.get(pk).map_or("", String::as_str),
                                                    );
                                                    let (p_b, k_b) = (row.path.clone(), pk.clone());
                                                    let label = format!("{} of {}", sentence(pk), label_name);
                                                    return view! {
                                                        <td class="fdb-td">
                                                            <RelationCell ctx=ctx row_path=row.path.clone() text=text links=links relations=relations label=label
                                                                save=move |next| save_prop(p_b.clone(), k_b.clone(), next)/>
                                                        </td>
                                                    }.into_any();
                                                }
                                                let cur = row.props.get(pk).cloned().unwrap_or_default();
                                                let cur_b = cur.clone();
                                                let cur_k = cur.clone();
                                                let p_b = row.path.clone();
                                                let k_b = pk.clone();
                                                let label = format!("{} of {}", sentence(pk), label_name);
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
                                                }.into_any()
                                            }).collect_view();
                                            let r_cells = rollup_vals.iter().map(|col| {
                                                let value = col[r_idx].clone();
                                                view! { <td class="fdb-td fdb-formula-cell" class:fdb-num=is_number(&value) title=value.clone()>{value.clone()}</td> }
                                            }).collect_view();
                                            let f_cells = formulas.iter().enumerate().map(|(f_idx, (f, _))| {
                                                match &formula_evals[f_idx][r_idx] {
                                                    Ok(val) => {
                                                        let is_num = matches!(val, Val::Num(_));
                                                        view! {
                                                            <td class="fdb-td fdb-formula-cell" class:fdb-num=is_num title=f.expr.clone()>
                                                                {val.to_display()}
                                                            </td>
                                                        }.into_any()
                                                    }
                                                    Err(err) => {
                                                        view! {
                                                            <td class="fdb-td fdb-formula-cell fdb-formula-err" title=err.clone()>
                                                                "#ERR"
                                                            </td>
                                                        }.into_any()
                                                    }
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
                                                    {f_cells}
                                                    {r_cells}
                                                    <td class="fdb-td muted fdb-date" title=fmt_full(row.modified)>{fmt_when(row.modified)}</td>
                                                    <td class="fdb-td fdb-td-add"></td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                    </tbody>
                                    <tfoot class="fdb-tfoot">
                                        <tr class="fdb-sum-row">
                                            {agg_cell("name".into(), "Name".into(), &name_vals)}
                                            {agg_cell("ext".into(), "Type".into(), &type_vals)}
                                            {agg_cell("tags".into(), "Tags".into(), &tag_vals)}
                                            {prop_keys.iter().enumerate().map(|(i, pk)| agg_cell(pk.clone(), sentence(pk), &prop_val_cols[i])).collect_view()}
                                            {formulas.iter().enumerate().map(|(i, (f, _))| agg_cell(formula_col_key(&f.id), f.name.clone(), &formula_val_cols[i])).collect_view()}
                                            {rollups.iter().enumerate().map(|(i, col)| agg_cell(format!("rollup:{}", col.id), col.name.clone(), &rollup_vals[i])).collect_view()}
                                            {agg_cell("modified".into(), "Modified".into(), &modified_vals)}
                                            <td class="fdb-sum-cell fdb-sum-add"></td>
                                        </tr>
                                    </tfoot>
                                </table>
                            </div>
                            {move || {
                                rollup_open.get().map(|_| view! {
                                    <RollupDialog ctx=ctx draft=rollup_draft relation_keys=relation_keys.get_value() relations=relations/>
                                })
                            }}
                            {move || {
                                if !modal_open.get() {
                                    return None;
                                }
                                let editing_id = formula_draft.with_untracked(|d| d.as_ref().and_then(|x| x.editing_id.clone()));
                                let is_edit = editing_id.is_some();

                                let mut ref_chips: Vec<(String, String)> = vec![
                                    ("name".into(), "name".into()),
                                    ("size".into(), "size".into()),
                                    ("ext".into(), "ext".into()),
                                    ("path".into(), "path".into()),
                                ];
                                for pk in prop_keys_for_modal.get_value() {
                                    ref_chips.push((pk.clone(), prop_ref_snippet(&pk)));
                                }

                                let close = move || formula_draft.set(None);
                                let on_save = {
                                    let editing_id = editing_id.clone();
                                    move || {
                                        let Some(d) = formula_draft.get_untracked() else { return };
                                        let name = d.name.trim().to_string();
                                        let expr = d.expr.trim().to_string();
                                        if name.is_empty() || parse_formula(&expr).is_err() {
                                            return;
                                        }
                                        let eid = editing_id.clone();
                                        let fp = fp_store.get_value();
                                        apply_cfg_update(root, &fp, table_cfg, |cfg| {
                                            if let Some(id) = eid {
                                                if let Some(col) = cfg.formulas.iter_mut().find(|c| c.id == id) {
                                                    col.name = name;
                                                    col.expr = expr;
                                                }
                                            } else {
                                                let id = cfg.next_formula_id();
                                                cfg.formulas.push(FormulaCol { id, name, expr });
                                            }
                                        });
                                        formula_draft.set(None);
                                    }
                                };
                                let on_save_key = on_save.clone();
                                let on_delete = {
                                    let editing_id = editing_id.clone();
                                    move || {
                                        let Some(id) = editing_id.clone() else { return };
                                        let fk = formula_col_key(&id);
                                        let fp = fp_store.get_value();
                                        apply_cfg_update(root, &fp, table_cfg, |cfg| {
                                            cfg.formulas.retain(|c| c.id != id);
                                            cfg.aggs.remove(&fk);
                                        });
                                        if sort_by.get_untracked() == fk {
                                            sort_by.set("name".to_string());
                                            sort_asc.set(true);
                                        }
                                        formula_draft.set(None);
                                    }
                                };

                                Some(view! {
                                    <div class="fdb-modal-backdrop"
                                        on:click=move |_| close()
                                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                                            if ev.key() == "Escape" {
                                                ev.stop_propagation();
                                                close();
                                            } else if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) {
                                                ev.prevent_default();
                                                on_save_key();
                                            }
                                        }>
                                        <div class="fdb-modal" role="dialog" aria-modal="true" aria-label="Formula column"
                                            on:click=move |ev| ev.stop_propagation()>
                                            <div class="fdb-modal-head">
                                                <span class="fdb-fx" aria-hidden="true">"ƒx"</span>
                                                <h3>{if is_edit { "Edit formula column" } else { "Add formula column" }}</h3>
                                                <button class="fdb-modal-close" aria-label="Close" on:click=move |_| close()>
                                                    {icon_view("x", "")}
                                                </button>
                                            </div>
                                            <div class="fdb-modal-body">
                                                <label class="fdb-field">
                                                    <span>"Column name"</span>
                                                    <input class="fdb-input" type="text" placeholder="e.g. Total"
                                                        prop:value=move || formula_draft.with(|d| d.as_ref().map(|x| x.name.clone()).unwrap_or_default())
                                                        on:input=move |ev| {
                                                            let v = event_target_value(&ev);
                                                            formula_draft.update(|d| { if let Some(x) = d { x.name = v; } });
                                                        }/>
                                                </label>
                                                <label class="fdb-field">
                                                    <span>"Expression"</span>
                                                    <textarea class="fdb-formula-input" rows="3" spellcheck="false" placeholder="e.g. round(price * qty, 2)"
                                                        prop:value=move || formula_draft.with(|d| d.as_ref().map(|x| x.expr.clone()).unwrap_or_default())
                                                        on:input=move |ev| {
                                                            let v = event_target_value(&ev);
                                                            formula_draft.update(|d| { if let Some(x) = d { x.expr = v; } });
                                                        }></textarea>
                                                </label>
                                                {move || {
                                                    let expr_src = formula_draft.with(|d| d.as_ref().map(|x| x.expr.clone()).unwrap_or_default());
                                                    if expr_src.trim().is_empty() {
                                                        return view! { <div class="fdb-formula-status muted">"Enter an expression using properties, operators, or functions."</div> }.into_any();
                                                    }
                                                    match parse_formula(&expr_src) {
                                                        Err(e) => view! { <div class="fdb-formula-status fdb-formula-status-err">{e}</div> }.into_any(),
                                                        Ok(expr) => {
                                                            if let Some(sample) = sample_row_opt.get_value() {
                                                                match eval_formula(&expr, &row_formula_ctx(&sample)) {
                                                                    Ok(v) => view! {
                                                                        <div class="fdb-formula-status fdb-formula-status-ok">
                                                                            {format!("Preview ({}): {}", display_name(&sample.name), v.to_display())}
                                                                        </div>
                                                                    }.into_any(),
                                                                    Err(e) => view! {
                                                                        <div class="fdb-formula-status fdb-formula-status-err">{format!("Preview error: {e}")}</div>
                                                                    }.into_any(),
                                                                }
                                                            } else {
                                                                view! { <div class="fdb-formula-status fdb-formula-status-ok">"Valid formula"</div> }.into_any()
                                                            }
                                                        }
                                                    }
                                                }}
                                                <div class="fdb-ref-group">
                                                    <div class="fdb-ref-label">"Columns"</div>
                                                    <div class="fdb-ref-chips">
                                                        {ref_chips.into_iter().map(|(label, snippet)| {
                                                            let snip = snippet.clone();
                                                            view! {
                                                                <button type="button" class="fdb-ref-chip" title=snippet
                                                                    on:click=move |_| {
                                                                        let s = snip.clone();
                                                                        formula_draft.update(|d| {
                                                                            if let Some(x) = d {
                                                                                x.expr = append_snippet(&x.expr, &s);
                                                                            }
                                                                        });
                                                                    }>{label}</button>
                                                            }
                                                        }).collect_view()}
                                                    </div>
                                                </div>
                                                <div class="fdb-ref-group">
                                                    <div class="fdb-ref-label">"Functions"</div>
                                                    <div class="fdb-ref-chips">
                                                        {FORMULA_SNIPPETS.iter().map(|(label, snippet)| {
                                                            let snip = (*snippet).to_string();
                                                            view! {
                                                                <button type="button" class="fdb-ref-chip fdb-fn-chip" title=*snippet
                                                                    on:click=move |_| {
                                                                        let s = snip.clone();
                                                                        formula_draft.update(|d| {
                                                                            if let Some(x) = d {
                                                                                x.expr = append_snippet(&x.expr, &s);
                                                                            }
                                                                        });
                                                                    }>{*label}</button>
                                                            }
                                                        }).collect_view()}
                                                    </div>
                                                </div>
                                            </div>
                                            <div class="fdb-modal-foot">
                                                {is_edit.then(|| view! {
                                                    <button type="button" class="btn danger small" on:click=move |_| on_delete()>
                                                        {icon_view("trash", "")}
                                                        <span>"Delete"</span>
                                                    </button>
                                                })}
                                                <span class="fdb-modal-spacer"></span>
                                                <button type="button" class="btn small" on:click=move |_| close()>"Cancel"</button>
                                                <button type="button" class="btn primary small"
                                                    disabled=move || formula_draft.with(|d| d.as_ref().is_none_or(|x| x.name.trim().is_empty() || parse_formula(&x.expr).is_err()))
                                                    on:click=move |_| on_save()>"Save"</button>
                                            </div>
                                        </div>
                                    </div>
                                })
                            }}
                        }.into_any()
                    }
                    FolderMode::Gallery | FolderMode::Files => {
                        view! {
                            <div class="fdb-gallery">
                                {rows.into_iter().map(|row| {
                                    let p_open = row.path.clone();
                                    view! {
                                        <button class="fdb-gcard" title=row.path.clone() on:click=move |_| open_file(p_open.clone())>
                                            {card_body(row.clone())}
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
