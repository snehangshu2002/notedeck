//! Relations (`[[links]]` in properties) and rollups in the folder table.

use std::collections::{BTreeSet, HashMap};

use leptos::prelude::*;
use notedeck_types::{FolderViewRow, RelationLink, RelationNote};

use crate::folder_groups::{display_value, rollup, wiki_refs, WikiRef};
use crate::folder_views::{sentence, ViewCtx};
use crate::table_formulas::{AggKind, RollupCol};
use crate::util::icon_view;

/// Where each link leads.
pub type Relations = HashMap<RelationLink, RelationNote>;

pub fn refs_of(row: &FolderViewRow, key: &str) -> Vec<WikiRef> {
    row.props.get(key).map_or_else(Vec::new, |v| wiki_refs(v, row.prop_types.get(key).map_or("", String::as_str)))
}

fn link_of(row: &FolderViewRow, r: &WikiRef) -> RelationLink {
    RelationLink { from: row.path.clone(), target: r.target.clone() }
}

/// Every different link in the rows' properties, to ask the backend about all at once.
pub fn all_links(rows: &[FolderViewRow]) -> Vec<RelationLink> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        for key in row.props.keys() {
            for r in refs_of(row, key) {
                let link = link_of(row, &r);
                if seen.insert(link.clone()) {
                    out.push(link);
                }
            }
        }
    }
    out
}

/// The text of one rollup cell.
pub fn rollup_cell(row: &FolderViewRow, col: &RollupCol, relations: &Relations) -> String {
    let values: Vec<String> = refs_of(row, &col.relation)
        .iter()
        .filter_map(|r| relations.get(&link_of(row, r)))
        .map(|note| match note.props.get(&col.property) {
            Some(v) => display_value(v, note.prop_types.get(&col.property).map_or("", String::as_str)),
            // Every file has a title, written or not.
            None if col.property == "title" => note.title.clone(),
            None => String::new(),
        })
        .collect();
    rollup(&values, col.agg)
}

/// A relation: its links as chips that open the file, and a text field to change them.
#[component]
pub fn RelationCell(
    ctx: ViewCtx,
    row_path: String,
    /// The value as one line of text.
    text: String,
    links: Vec<WikiRef>,
    relations: RwSignal<Relations>,
    label: String,
    save: impl Fn(String) + Send + Sync + Clone + 'static,
) -> impl IntoView {
    let editing = RwSignal::new(false);
    move || {
        if editing.get() {
            let (old, old2, save) = (text.clone(), text.clone(), save.clone());
            let input = NodeRef::<leptos::html::Input>::new();
            Effect::new(move |_| {
                if let Some(i) = input.get() {
                    let _ = i.focus();
                }
            });
            return view! {
                <input node_ref=input class="fdb-cell-input" value=old.clone() aria-label=label.clone()
                    on:blur=move |ev| {
                        let next = event_target_value(&ev);
                        if next != old {
                            save(next);
                        }
                        editing.set(false);
                    }
                    on:keydown=move |ev| crate::folder_views::cell_key(ev, &old2)/>
            }
            .into_any();
        }
        let chips = links
            .iter()
            .map(|r| {
                let link = RelationLink { from: row_path.clone(), target: r.target.clone() };
                let note = relations.with(|m| m.get(&link).map(|n| (n.path.clone(), n.title.clone())));
                let name = r
                    .alias
                    .clone()
                    .or_else(|| note.as_ref().map(|n| n.1.clone()))
                    .unwrap_or_else(|| r.target.split('|').next().unwrap_or_default().to_string());
                match note {
                    Some((path, _)) => view! {
                        <button class="fdb-chip" title=path.clone() on:click=move |_| ctx.open(path.clone())>{name}</button>
                    }
                    .into_any(),
                    None => view! { <span class="fdb-chip fdb-chip-missing" title="No file with this name">{name}</span> }.into_any(),
                }
            })
            .collect_view();
        view! {
            <div class="fdb-relation">
                {chips}
                <button class="fdb-formula-edit-btn" title="Edit links" aria-label=format!("Edit {label}") on:click=move |_| editing.set(true)>
                    {icon_view("edit", "")}
                </button>
            </div>
        }
        .into_any()
    }
}

/// The add and edit dialog of a rollup column. `draft` with an empty id is a new one.
#[component]
pub fn RollupDialog(
    ctx: ViewCtx,
    draft: RwSignal<Option<RollupCol>>,
    relation_keys: Vec<String>,
    relations: RwSignal<Relations>,
) -> impl IntoView {
    let Some(first) = draft.get_untracked() else { return ().into_any() };
    let is_edit = !first.id.is_empty();
    // The properties the linked files have.
    let mut linked: BTreeSet<String> = relations.with(|m| m.values().flat_map(|n| n.props.keys().cloned()).collect());
    linked.insert("title".into());
    if !first.property.is_empty() {
        linked.insert(first.property.clone());
    }
    let mut relation_keys = relation_keys;
    if !first.relation.is_empty() && !relation_keys.contains(&first.relation) {
        relation_keys.push(first.relation.clone());
    }
    let field = move |set: fn(&mut RollupCol, String), v: String| draft.update(|d| if let Some(d) = d { set(d, v) });
    let ready = move || draft.with(|d| d.as_ref().is_some_and(|d| !d.name.trim().is_empty() && !d.relation.is_empty() && !d.property.is_empty()));
    let close = move || draft.set(None);
    let save = move || {
        if !ready() {
            return;
        }
        let Some(mut col) = draft.get_untracked() else { return };
        col.name = col.name.trim().to_string();
        draft.set(None);
        ctx.update(|c| {
            if col.id.is_empty() {
                col.id = c.next_rollup_id();
                c.rollups.push(col);
            } else if let Some(old) = c.rollups.iter_mut().find(|r| r.id == col.id) {
                *old = col;
            }
        });
    };
    let delete = move || {
        let Some(col) = draft.get_untracked() else { return };
        draft.set(None);
        ctx.update(|c| {
            c.rollups.retain(|r| r.id != col.id);
            c.aggs.remove(&format!("rollup:{}", col.id));
        });
    };
    let name_input = NodeRef::<leptos::html::Input>::new();
    Effect::new(move |_| {
        if let Some(i) = name_input.get() {
            let _ = i.focus();
        }
    });
    let body = if relation_keys.is_empty() {
        view! { <p class="muted">"A rollup needs a relation: a property that holds [[links]], such as project: [[Apollo]]."</p> }.into_any()
    } else {
        view! {
            <label class="fdb-field">
                <span>"Column name"</span>
                <input node_ref=name_input class="fdb-input" type="text" placeholder="e.g. Budget" value=first.name.clone()
                    on:input=move |ev| field(|d, v| d.name = v, event_target_value(&ev))/>
            </label>
            <label class="fdb-field">
                <span>"Relation"</span>
                <select class="fdb-input" on:change=move |ev| field(|d, v| d.relation = v, event_target_value(&ev))>
                    {relation_keys.iter().map(|k| view! { <option value=k.clone() selected=*k == first.relation>{sentence(k)}</option> }).collect_view()}
                </select>
            </label>
            <label class="fdb-field">
                <span>"Property of the linked files"</span>
                <select class="fdb-input" on:change=move |ev| field(|d, v| d.property = v, event_target_value(&ev))>
                    {linked.into_iter().map(|k| {
                        let on = k == first.property;
                        view! { <option value=k.clone() selected=on>{sentence(&k)}</option> }
                    }).collect_view()}
                </select>
            </label>
            <label class="fdb-field">
                <span>"Calculate"</span>
                <select class="fdb-input" on:change=move |ev| field(|d, v| d.agg = AggKind::from_str_opt(&v), event_target_value(&ev))>
                    {AggKind::ALL.iter().map(|k| view! {
                        <option value=k.as_str() selected=*k == first.agg>{if *k == AggKind::None { "Show all values" } else { k.label() }}</option>
                    }).collect_view()}
                </select>
            </label>
        }
        .into_any()
    };
    view! {
        <div class="fdb-modal-backdrop" on:click=move |_| close()
            on:keydown=move |ev: web_sys::KeyboardEvent| {
                if ev.key() == "Escape" {
                    ev.stop_propagation();
                    close();
                } else if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) {
                    ev.prevent_default();
                    save();
                }
            }>
            <div class="fdb-modal" role="dialog" aria-modal="true" aria-label="Rollup column" on:click=move |ev| ev.stop_propagation()>
                <div class="fdb-modal-head">
                    <h3>{if is_edit { "Edit rollup column" } else { "Add rollup column" }}</h3>
                    <button class="fdb-modal-close" aria-label="Close" on:click=move |_| close()>{icon_view("x", "")}</button>
                </div>
                <div class="fdb-modal-body">{body}</div>
                <div class="fdb-modal-foot">
                    {is_edit.then(|| view! {
                        <button type="button" class="btn danger small" on:click=move |_| delete()>{icon_view("trash", "")}<span>"Delete"</span></button>
                    })}
                    <span class="fdb-modal-spacer"></span>
                    <button type="button" class="btn small" on:click=move |_| close()>"Cancel"</button>
                    <button type="button" class="btn primary small" disabled=move || !ready() on:click=move |_| save()>"Save"</button>
                </div>
            </div>
        </div>
    }
    .into_any()
}
