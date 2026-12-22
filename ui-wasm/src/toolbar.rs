//! Toolbar (port of `renderFile` / `renderFolder` / `buildNavGroup` / `breadcrumb` toolbars).

use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::dialogs::CtxItem;
use crate::state::{use_store, Current, MainView, Store, Target};
use crate::util::{attr, closest, context_menu, icon_view, spawn, toast_err};
use crate::viewers::EDITABLE;

#[component]
fn NavGroup() -> impl IntoView {
    let store = use_store();
    view! {
        <div class="nav-group">
            <button class="icon-btn" id="tb-sidebar-toggle" title="Show sidebar (Ctrl+\\)" aria-label="Show sidebar"
                hidden=move || !store.sidebar_collapsed.get() on:click=move |_| store.toggle_sidebar()>{icon_view("panelLeft", "")}</button>
            <button class="icon-btn" id="tb-back" title="Back (Alt+Left)" aria-label="Back"
                disabled=move || store.history_step(-1).is_none() on:click=move |_| spawn(async move { store.nav_history(-1).await })>{icon_view("arrowLeft", "")}</button>
            <button class="icon-btn" id="tb-fwd" title="Forward (Alt+Right)" aria-label="Forward"
                disabled=move || store.history_step(1).is_none()
                on:click=move |_| spawn(async move { store.nav_history(1).await })>{icon_view("arrowRight", "")}</button>
        </div>
        <span class="tb-sep"></span>
    }
}

#[component]
fn Breadcrumb(root: u32, path: String) -> impl IntoView {
    let store = use_store();
    let parts: Vec<String> = if path.is_empty() { vec![] } else { path.split('/').map(String::from).collect() };
    let mut acc = String::new();
    let n = parts.len();
    let full = path.clone();
    // (label, path) of the folders above; None is the library itself.
    let mut above: Vec<(Option<String>, String)> = if n > 0 { vec![(None, String::new())] } else { vec![] };
    let mut crumbs = vec![view! {
        <button class="crumb" data-path="">{icon_view("library", "")}{move || store.root_name(root)}</button>
    }
    .into_any()];
    for (i, p) in parts.into_iter().enumerate() {
        acc = if acc.is_empty() { p.clone() } else { format!("{acc}/{p}") };
        crumbs.push(view! { <span class="crumb-sep">"/"</span> }.into_any());
        if i == n - 1 {
            crumbs.push(view! { <span class="crumb current" title=p.clone()>{p.clone()}</span> }.into_any());
        } else {
            above.push((Some(p.clone()), acc.clone()));
            crumbs.push(view! { <button class="crumb" data-path=acc.clone()>{p}</button> }.into_any());
        }
    }
    // When space is short the folders above collapse into this button.
    let has_above = !above.is_empty();
    let long = full.chars().count() > 48;
    let above_menu = move |ev: web_sys::MouseEvent| {
        ev.stop_propagation();
        let items = above
            .iter()
            .map(|(label, p)| {
                let p = p.clone();
                let (label, icon) = match label {
                    Some(l) => (l.clone(), "folder"),
                    None => (store.root_name(root), "library"),
                };
                CtxItem::new(&label, icon, move || {
                    let p = p.clone();
                    spawn(async move { store.open_entry(root, &p, None).await });
                })
            })
            .collect();
        let (x, y) = button_rect(&ev);
        context_menu(x, y, items);
    };
    let title = move || {
        store.config.track();
        if full.is_empty() { store.root_name(root) } else { format!("{} / {full}", store.root_name(root)) }
    };
    view! {
        {has_above.then(|| view! {
            <button class="crumb crumb-above" class:long=long title="Folders above" aria-label="Folders above" aria-haspopup="menu" on:click=above_menu>{icon_view("folder", "")}</button>
            <span class="crumb-sep crumb-above" class:long=long>"/"</span>
        })}
        <nav class="breadcrumb" class:has-above=has_above class:long=long aria-label="Location" title=title on:click=move |ev: web_sys::MouseEvent| {
            let e: web_sys::Event = ev.into();
            if let Some(b) = closest(&e, "button.crumb") {
                let p = attr(&b, "data-path");
                spawn(async move { store.open_entry(root, &p, None).await });
            }
        }>{crumbs}</nav>
    }
}

fn button_rect(ev: &web_sys::MouseEvent) -> (f64, f64) {
    ev.current_target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .map(|el| {
            let r = el.get_bounding_client_rect();
            (r.left(), r.bottom() + 4.0)
        })
        .unwrap_or((0.0, 0.0))
}

#[component]
pub fn Toolbar() -> impl IntoView {
    let store = use_store();
    view! {
        <header id="toolbar">
            {move || {
                let main = store.main.get();
                let cur = store.current.get();
                match (main, cur) {
                    (MainView::File(_), Some(Current::Entry { root, path, kind, .. })) => view! { <NavGroup/><Breadcrumb root=root path=path.clone()/><FileActions kind=kind/> }.into_any(),
                    (MainView::Folder, Some(Current::Entry { root, path, .. })) => view! { <NavGroup/><Breadcrumb root=root path=path.clone()/><FolderActions root=root path=path/> }.into_any(),
                    (MainView::Tag(t), _) => view! {
                        <NavGroup/>
                        <nav class="breadcrumb"><span class="crumb current">{icon_view("tag", "")}{format!("#{t}")}</span></nav>
                    }.into_any(),
                    (MainView::Missing(name), _) => view! {
                        <NavGroup/>
                        <div class="breadcrumb"><span class="crumb current">{name}</span></div>
                    }.into_any(),
                    (MainView::Graph, _) => view! {
                        <NavGroup/>
                        <nav class="breadcrumb"><span class="crumb current">"Graph"</span></nav>
                    }.into_any(),
                    (MainView::Tasks, _) => view! {
                        <NavGroup/>
                        <nav class="breadcrumb"><span class="crumb current">"Tasks"</span></nav>
                    }.into_any(),
                    (MainView::Calendar, _) => view! {
                        <NavGroup/>
                        <nav class="breadcrumb"><span class="crumb current">"Calendar"</span></nav>
                    }.into_any(),
                    _ => view! {
                        <NavGroup/>
                        <nav class="breadcrumb"><span class="crumb current">"NoteDeck"</span></nav>
                    }.into_any(),
                }
            }}
            <crate::presence::Presence/>
            <button class="icon-btn" id="tb-zen" title="Leave focus mode (F11)" aria-label="Leave focus mode"
                hidden=move || !store.zen.get() on:click=move |_| store.toggle_zen()>{icon_view("x", "")}</button>
        </header>
    }
}

#[component]
fn FolderActions(root: u32, path: String) -> impl IntoView {
    let store = use_store();
    let (p1, p2, p3, p4) = (path.clone(), path.clone(), path.clone(), path);
    view! {
        <div class="tb-actions">
            <button class="btn small" id="fd-note" title="New note (Ctrl+N)" on:click=move |_| { let p = p1.clone(); spawn(async move { store.new_note(root, &p).await }) }>{icon_view("plus", "")}<span>"New note"</span></button>
            <button class="btn small" id="fd-folder" title="New folder" on:click=move |_| { let p = p2.clone(); spawn(async move { store.new_folder(root, &p).await }) }>{icon_view("folder", "")}<span>"New folder"</span></button>
            <button class="btn small" id="fd-import" title="Import files into this folder" on:click=move |_| { let p = p3.clone(); spawn(async move { store.import_dialog(root, &p).await }) }>{icon_view("import", "")}<span>"Import"</span></button>
            <button class="icon-btn" id="fd-more" title="More actions" aria-label="More actions" on:click=move |ev: web_sys::MouseEvent| {
                let (x, y) = button_rect(&ev);
                store.entry_menu(x, y, Target { root, path: p4.clone(), kind: "folder".into(), is_dir: true }, true);
            }>{icon_view("more", "")}</button>
        </div>
    }
}

#[component]
fn FileActions(kind: String) -> impl IntoView {
    let store = use_store();
    let editable = EDITABLE.contains(&kind.as_str());
    let has_outline = kind == "markdown" || kind == "docx";
    let kind2 = kind.clone();
    view! {
        <div class="tb-actions">
            <Tags/>
            <button class="tb-note-btn" id="tb-notes" title="Companion note (Alt+N)"
                class:active=move || store.notes_visible() class:has-note=move || store.meta.with(|m| m.has_note)
                on:click=move |_| store.toggle_notes(None)>
                {icon_view("note", "")}<span>"Notes"</span><span class="note-dot"></span>
            </button>
            {editable.then(|| view! {
                <div class="seg">
                    <button class="seg-btn" id="tb-view" title="View (Ctrl+E)" aria-pressed=move || (!store.edit.get()).to_string() class:active=move || !store.edit.get()
                        on:click=move |_| spawn(async move { store.set_edit(false).await })>{icon_view("eye", "")}<span>"View"</span></button>
                    <button class="seg-btn" id="tb-edit" title="Edit (Ctrl+E)" aria-pressed=move || store.edit.get().to_string() class:active=move || store.edit.get()
                        on:click=move |_| spawn(async move { store.set_edit(true).await })>{icon_view("edit", "")}<span>"Edit"</span></button>
                </div>
                // With autosave the button would only flash by; the status bar says when text is saved.
                <button class="btn primary small" id="tb-save" title="Save (Ctrl+S)"
                    hidden=move || !store.edit.get() || (store.config.with(|c| c.autosave) && !store.save_failed.get())
                    disabled=move || !store.dirty.get()
                    on:click=move |_| spawn(async move { store.save(false).await; })>{icon_view("save", "")}<span>"Save"</span></button>
            })}
            <div class="tb-action-group">
                <button class="icon-btn" id="tb-fav" title=move || if store.meta.with(|m| m.favorite) { "Remove from favorites" } else { "Add to favorites" } aria-label="Favorite" aria-pressed=move || store.meta.with(|m| m.favorite).to_string() class:fav-on=move || store.meta.with(|m| m.favorite)
                    on:click=move |_| spawn(async move { store.toggle_favorite_current().await })>{icon_view("star", "")}</button>
                {has_outline.then(|| view! {
                    <button class="icon-btn" id="tb-outline" title="Outline" aria-label="Outline" class:active=move || store.outline_open.get()
                        on:click=move |_| store.toggle_outline()>{icon_view("outline", "")}</button>
                })}
                <button class="icon-btn" id="tb-ext" title="Open with default app" aria-label="Open with default app" on:click=move |_| {
                    if let Some(Current::Entry { root, path, .. }) = store.current.get_untracked() {
                        spawn(async move {
                            if let Err(e) = crate::tauri::invoke_unit("open_external", &serde_json::json!({"root": root, "path": path})).await {
                                toast_err(e);
                            }
                        });
                    }
                }>{icon_view("external", "")}</button>
                <button class="icon-btn" id="tb-more" title="More actions" aria-label="More actions" aria-haspopup="menu" on:click=move |ev: web_sys::MouseEvent| {
                    let (x, y) = button_rect(&ev);
                    if let Some(Current::Entry { root, path, .. }) = store.current.get_untracked() {
                        store.entry_menu(x, y, Target { root, path, kind: kind2.clone(), is_dir: false }, true);
                    }
                }>{icon_view("more", "")}</button>
            </div>
        </div>
    }
}

/// Chips shown in the toolbar itself; the rest is behind the button.
const INLINE_TAGS: usize = 2;

/// The tags of the open file: the first ones as chips, all of them in a popover.
#[component]
fn Tags() -> impl IntoView {
    let store = use_store();
    let tags = Memo::new(move |_| store.meta.with(|m| m.tags.clone()));
    let input = NodeRef::<leptos::html::Input>::new();
    Effect::new(move |_| {
        if store.tags_open.get() {
            if let Some(i) = input.get() {
                let _ = i.focus();
            }
        }
    });
    view! {
        <div class="tags-edit">
            <span class="tags-inline">
                {move || tags.get().into_iter().take(INLINE_TAGS).map(|t| {
                    let tag = t.clone();
                    view! {
                        <button class="tag" title=format!("Show everything tagged #{t}") on:click=move |_| {
                            let tag = tag.clone();
                            spawn(async move { store.open_tag(&tag).await });
                        }>{format!("#{t}")}</button>
                    }
                }).collect_view()}
            </span>
            <button class="icon-btn" id="tb-tags" title="Edit tags" aria-label="Edit tags" aria-haspopup="dialog"
                aria-expanded=move || store.tags_open.get().to_string() class:active=move || store.tags_open.get()
                on:click=move |_| store.tags_open.update(|o| *o = !*o)>
                {icon_view("tag", "")}
                {move || {
                    let n = tags.with(|t| t.len());
                    (n > 0).then(|| view! { <span class="tag-count" class:over={n > INLINE_TAGS}>{n}</span> })
                }}
            </button>
            {move || store.tags_open.get().then(|| view! {
                <div class="tags-pop" role="dialog" aria-label="Tags">
                    <div class="tags-list">
                        {move || tags.get().into_iter().map(|t| {
                            let t2 = t.clone();
                            view! {
                                <span class="tag chip">{format!("#{t}")}
                                    <button title="Remove tag" aria-label=format!("Remove tag {t}") on:click=move |_| remove_tag(store, &t2)>{icon_view("x", "")}</button>
                                </span>
                            }
                        }).collect_view()}
                    </div>
                    <input class="tag-input" node_ref=input list="tag-options" placeholder="Add a tag and press Enter" spellcheck="false" autocomplete="off"
                        on:keydown=move |ev: web_sys::KeyboardEvent| tag_keydown(store, ev)/>
                </div>
            })}
        </div>
    }
}

fn remove_tag(store: Store, tag: &str) {
    let Some(Current::Entry { root, path, .. }) = store.current.get_untracked() else { return };
    let tags: Vec<String> = store.meta.with_untracked(|m| m.tags.iter().filter(|t| *t != tag).cloned().collect());
    spawn(async move { store.save_tags(root, &path, tags).await });
}

fn tag_keydown(store: Store, ev: web_sys::KeyboardEvent) {
    let Some(input) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
    let Some(Current::Entry { root, path, .. }) = store.current.get_untracked() else { return };
    let value = input.value();
    let mut tags = store.meta.with_untracked(|m| m.tags.clone());
    let k = ev.key();
    if (k == "Enter" || k == ",") && !value.trim().is_empty() {
        ev.prevent_default();
        tags.extend(value.split(|c: char| c == ',' || c.is_whitespace()).map(String::from));
        input.set_value("");
    } else if k == "Backspace" && value.is_empty() && !tags.is_empty() {
        tags.pop();
    } else {
        return;
    }
    spawn(async move { store.save_tags(root, &path, tags).await });
}
