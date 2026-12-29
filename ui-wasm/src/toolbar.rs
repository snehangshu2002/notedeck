//! The window's top bar, the row of tabs and actions above the document, the row of tags and
//! file details under it, and the status bar's path.

use leptos::prelude::*;
use notedeck_types::shortcuts::names;
use notedeck_types::Root;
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
            <button class="icon-btn" id="tb-back" title=move || store.tip("Back", "back") aria-label="Back"
                disabled=move || store.history_step(-1).is_none() on:click=move |_| spawn(async move { store.nav_history(-1).await })>{icon_view("arrowLeft", "")}</button>
            <button class="icon-btn" id="tb-fwd" title=move || store.tip("Forward", "forward") aria-label="Forward"
                disabled=move || store.history_step(1).is_none()
                on:click=move |_| spawn(async move { store.nav_history(1).await })>{icon_view("arrowRight", "")}</button>
        </div>
    }
}

/// The library in use: that of the open entry, else the first one.
pub fn current_root(store: Store) -> Option<Root> {
    let open = store.current.with(|c| match c {
        Some(Current::Entry { root, .. }) => Some(*root),
        _ => None,
    });
    store.config.with(|c| c.roots.iter().find(|r| Some(r.id) == open).or(c.roots.first()).cloned())
}

/// The app's logo, which opens the File menu.
#[component]
fn FileMenu() -> impl IntoView {
    let store = use_store();
    let menu = move |ev: web_sys::MouseEvent| {
        ev.stop_propagation();
        let (x, y) = button_rect(&ev);
        crate::files::file_menu(store, x, y);
    };
    view! {
        <button class="lib-pill" id="lib-pill" title="New, open and recent" aria-label="File menu" aria-haspopup="menu" on:click=menu>
            // The cover of the book opens over the pages (app.css).
            <span class="app-logo" aria-hidden="true"><span class="app-logo-pages"></span><img src="icon.png" alt="" draggable="false"/></span>
            <span class="lib-name">"File"</span>
            {icon_view("chevronDown", "")}
        </button>
    }
}

/// The bar across the top of the window: File menu, history and location; new page, search and
/// people.
#[component]
pub fn TopBar() -> impl IntoView {
    let store = use_store();
    let plain = |icon: Option<&'static str>, text: String| {
        view! { <nav class="breadcrumb"><span class="crumb current">{icon.map(|i| icon_view(i, ""))}{text}</span></nav> }.into_any()
    };
    view! {
        <header id="topbar">
            <div class="top-left">
                <FileMenu/>
                <span class="tb-sep"></span>
                <NavGroup/>
                {move || match (store.main.get(), store.current.get()) {
                    (MainView::File(_) | MainView::Folder, Some(Current::Entry { root, path, is_dir, .. })) => view! { <Breadcrumb root=root path=path is_dir=is_dir/> }.into_any(),
                    (MainView::Tag(t), _) => plain(Some("tag"), format!("#{t}")),
                    (MainView::Missing(name), _) => plain(None, name),
                    (MainView::Graph, _) => plain(None, "Graph".into()),
                    (MainView::Tasks, _) => plain(None, "Tasks".into()),
                    (MainView::Calendar, _) => plain(None, "Calendar".into()),
                    _ => plain(None, "Home".into()),
                }}
            </div>
            <div class="top-right">
                <crate::updates::NewsButton/>
                <button class="pill-btn accent" id="top-new-note" title=move || store.tip(names::NEW_PAGE, "new-page") aria-label=names::NEW_PAGE
                    on:click=move |_| store.new_page_here()>{icon_view("plus", "")}<span>{names::NEW_PAGE}</span></button>
                <button class="pill-btn" id="search-trigger" title=move || store.tip("Search files, notes and commands", "search") aria-label="Search" on:click=move |_| store.open_search()>
                    {icon_view("search", "")}<span>"Search"</span>{move || store.key_of("search").map(|k| view! { <kbd>{k}</kbd> })}
                </button>
                <crate::presence::Presence/>
            </div>
        </header>
    }
}

/// The first row of the document area: open tabs, and what can be done with the open entry.
#[component]
pub fn DocHead() -> impl IntoView {
    let store = use_store();
    // Views without tabs or actions do not need the row.
    let empty = move || {
        !store.zen.get()
            && !store.sidebar_collapsed.get()
            && store.tabs.with(|t| t.is_empty())
            && !matches!(store.main.get(), MainView::File(_) | MainView::Folder)
    };
    let compact = compact_head(store);
    // The top bar is hidden in focus mode, so the name is shown here.
    let name = move || {
        store.current.with(|c| match c {
            Some(Current::Entry { root, path, .. }) if path.is_empty() => store.root_name(*root),
            Some(Current::Entry { path, is_dir, .. }) => crate::util::entry_display_name(path, *is_dir).to_string(),
            Some(Current::Tag(t)) => format!("#{t}"),
            None => String::new(),
        })
    };
    let zen_icon = move || {
        store.current.with(|c| match c {
            Some(Current::Entry { root, path, is_dir: false, .. }) => store.page_icon(*root, path),
            _ => None,
        })
    };
    view! {
        <div id="doc-head" hidden=empty>
            <button class="icon-btn" id="tb-sidebar-toggle" title=move || store.tip("Show sidebar", "toggle-sidebar") aria-label="Show sidebar"
                hidden=move || !store.sidebar_collapsed.get() on:click=move |_| store.toggle_sidebar()>{icon_view("panelLeft", "")}</button>
            <span class="zen-name" hidden=move || !store.zen.get()>
                {move || zen_icon().map(|emoji| view! { <span class="nd-page-icon-sm" aria-hidden="true">{emoji}</span> })}
                {name}
            </span>
            <crate::tabs::TabBar/>
            {move || (compact.get() && !on_loose(store)).then(|| view! { <Tags inline=2/> })}
            <Toolbar/>
        </div>
    }
}

/// Whether the open file has no `DocMeta` row: LaTeX brings toolbars of its own and needs the height.
/// Its tags are then in the first row and the rest in the status bar.
pub fn compact_head(store: Store) -> Memo<bool> {
    Memo::new(move |_| {
        matches!(store.main.get(), MainView::File(_))
            && store.current.with(|c| matches!(c, Some(Current::Entry { kind, .. }) if kind == "latex"))
    })
}

/// Whether the open file is one without its folder, which has no tags or favorites. Reactive.
fn on_loose(store: Store) -> bool {
    store.current.with(|c| matches!(c, Some(Current::Entry { root, .. }) if store.is_loose(*root)))
}

/// Under the tabs, for an open file: its tags, and its type, size and date (or a message).
#[component]
pub fn DocMeta() -> impl IntoView {
    let store = use_store();
    let compact = compact_head(store);
    move || {
        (matches!(store.main.get(), MainView::File(_)) && !compact.get()).then(|| {
            view! {
                <div id="doc-meta">
                    <div class="doc-meta-in">
                        {(!on_loose(store)).then(|| view! { <Tags inline=6/> })}
                        <span class="doc-stats" title=move || store.status.get()>{move || store.status.get()}</span>
                    </div>
                </div>
            }
        })
    }
}

/// Library, folders and name of the open entry, for the status bar.
#[component]
pub fn StatusPath() -> impl IntoView {
    let store = use_store();
    move || {
        store.config.track();
        let Some(Current::Entry { root, path, is_dir, .. }) = store.current.get() else { return ().into_any() };
        let loose = store.loose_path(root);
        // A single file is named alone: its folder is not open.
        let mut parts = if loose.is_some() { Vec::new() } else { vec![store.root_name(root)] };
        let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let seg_count = segs.len();
        for (i, seg) in segs.into_iter().enumerate() {
            let shown = if i + 1 == seg_count { crate::util::entry_display_name(seg, is_dir) } else { seg };
            parts.push(shown.to_string());
        }
        let title = loose.unwrap_or_else(|| {
            if path.is_empty() {
                store.root_name(root)
            } else {
                format!("{} / {}", store.root_name(root), path.replace('/', " / "))
            }
        });
        let last = parts.len() - 1;
        view! {
            <span class="status-path" title=title>
                {parts.into_iter().enumerate().map(|(i, p)| view! {
                    {(i > 0).then(|| view! { <span class="status-sep">"\u{203a}"</span> })}
                    <span class:last={i == last}>{p}</span>
                }).collect_view()}
            </span>
        }
        .into_any()
    }
}

#[component]
fn Breadcrumb(root: u32, path: String, is_dir: bool) -> impl IntoView {
    let store = use_store();
    if let Some(full) = store.loose_path(root) {
        let shown = crate::util::entry_display_name(&path, is_dir).to_string();
        let leaf_path = path.clone();
        return view! {
            <nav class="breadcrumb" aria-label="Location" title=full>
                <span class="crumb current">
                    {move || (!is_dir).then(|| store.page_icon(root, &leaf_path)).flatten().map(|emoji| view! { <span class="nd-page-icon-sm" aria-hidden="true">{emoji}</span> })}
                    {shown}
                </span>
            </nav>
            <button class="pill-btn" id="open-its-folder" title=names::OPEN_ITS_FOLDER aria-label=names::OPEN_ITS_FOLDER
                on:click=move |_| spawn(async move { store.open_its_folder(root).await })>{icon_view("folderOpen", "")}<span>{names::OPEN_ITS_FOLDER}</span></button>
        }
        .into_any();
    }
    let parts: Vec<String> = if path.is_empty() { vec![] } else { path.split('/').map(String::from).collect() };
    let mut acc = String::new();
    let n = parts.len();
    let full = path.clone();
    // (label, path) of the folders above; None is the library itself.
    let mut above: Vec<(Option<String>, String)> = if n > 0 { vec![(None, String::new())] } else { vec![] };
    // The library itself is named beside it, in `LibraryPill`.
    let mut crumbs: Vec<AnyView> = Vec::new();
    for (i, p) in parts.into_iter().enumerate() {
        acc = if acc.is_empty() { p.clone() } else { format!("{acc}/{p}") };
        if i > 0 {
            crumbs.push(view! { <span class="crumb-sep">"/"</span> }.into_any());
        }
        if i == n - 1 {
            let shown = crate::util::entry_display_name(&p, is_dir).to_string();
            let leaf_path = acc.clone();
            crumbs.push(view! {
                <span class="crumb current" title=p>
                    {move || (!is_dir).then(|| store.page_icon(root, &leaf_path)).flatten().map(|emoji| view! { <span class="nd-page-icon-sm" aria-hidden="true">{emoji}</span> })}
                    {shown}
                </span>
            }.into_any());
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
    .into_any()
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
        <div id="toolbar">
            {move || match (store.main.get(), store.current.get()) {
                (MainView::File(_), Some(Current::Entry { kind, .. })) => view! { <FileActions kind=kind/> }.into_any(),
                (MainView::Folder, Some(Current::Entry { root, path, .. })) => view! { <FolderActions root=root path=path/> }.into_any(),
                _ => ().into_any(),
            }}
            <button class="icon-btn" id="tb-zen" title=move || store.tip("Leave focus mode", "focus-mode") aria-label="Leave focus mode"
                hidden=move || !store.zen.get() on:click=move |_| store.toggle_zen()>{icon_view("x", "")}</button>
        </div>
    }
}

#[component]
fn FolderActions(root: u32, path: String) -> impl IntoView {
    let store = use_store();
    let (p1, p2, p4) = (path.clone(), path.clone(), path);
    view! {
        <div class="tb-actions">
            <button class="pill-btn" id="fd-page" title=names::NEW_PAGE on:click=move |_| { let p = p1.clone(); spawn(async move { store.new_page(root, &p).await }) }>{icon_view("plus", "")}<span>{names::NEW_PAGE}</span></button>
            <button class="pill-btn" id="fd-folder" title=names::NEW_FOLDER on:click=move |_| { let p = p2.clone(); spawn(async move { store.new_folder(root, &p).await }) }>{icon_view("folderPlus", "")}<span>{names::NEW_FOLDER}</span></button>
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
    let loose = untrack(|| on_loose(store));
    view! {
        <div class="tb-actions">
            {editable.then(|| view! {
                <div class="seg">
                    <button class="seg-btn" id="tb-view" title=move || store.tip("View", "view-edit") aria-pressed=move || (!store.edit.get()).to_string() class:active=move || !store.edit.get()
                        on:click=move |_| spawn(async move { store.set_edit(false).await })>"View"</button>
                    <button class="seg-btn" id="tb-edit" title=move || store.tip("Edit", "view-edit") aria-pressed=move || store.edit.get().to_string() class:active=move || store.edit.get()
                        on:click=move |_| spawn(async move { store.set_edit(true).await })>"Edit"</button>
                </div>
                // With autosave the button would only flash by; the status bar says when text is saved.
                <button class="btn primary small" id="tb-save" title=move || store.tip("Save", "save")
                    hidden=move || !store.edit.get() || (store.config.with(|c| c.autosave) && !store.save_failed.get())
                    disabled=move || !store.dirty.get()
                    on:click=move |_| spawn(async move { store.save(false).await; })>{icon_view("save", "")}<span>"Save"</span></button>
            })}
            {has_outline.then(|| view! {
                <button class="pill-btn" id="tb-outline" title="Table of contents" class:active=move || store.outline_open.get()
                    on:click=move |_| store.toggle_outline()>"TOC"</button>
            })}
            {move || store.can_comment().then(|| view! {
                <button class="pill-btn tb-note-btn" id="tb-comments" title="Comments" class:active=move || store.comments_visible()
                    aria-pressed=move || store.comments_visible().to_string()
                    aria-label=move || format!("Comments, {} open", store.comments.open_count())
                    on:click=move |_| store.show_comments(!store.comments.open.get_untracked())>
                    {icon_view("comment", "")}
                    <span class="comments-count" hidden=move || store.comments.open_count() == 0>{move || store.comments.open_count()}</span>
                </button>
            })}
            {move || crate::ai_panel::enabled().then(|| view! {
                <button class="icon-btn" id="tb-ai" title=move || store.tip("AI assistant", "ai-assistant") aria-label="AI assistant"
                    aria-pressed=move || crate::ai_panel::is_open().to_string()
                    on:click=move |_| crate::ai_panel::toggle_panel(store)>{icon_view("sparkle", "")}</button>
            })}
            <button class="pill-btn tb-note-btn" id="tb-notes" title=move || store.tip("Companion note and file information", "companion-note")
                class:active=move || store.notes_visible() class:has-note=move || store.meta.with(|m| m.has_note)
                on:click=move |_| store.toggle_notes(None)>
                <span>"Info"</span><span class="note-dot"></span>
            </button>
            <div class="tb-action-group">
                <button class="icon-btn" id="tb-fav" hidden=loose title=move || if store.meta.with(|m| m.favorite) { "Remove from favorites" } else { "Add to favorites" } aria-label="Favorite" aria-pressed=move || store.meta.with(|m| m.favorite).to_string() class:fav-on=move || store.meta.with(|m| m.favorite)
                    on:click=move |_| spawn(async move { store.toggle_favorite_current().await })>{icon_view("star", "")}</button>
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

/// The tags of the open file: the first `inline` ones as chips, all of them in a popover.
#[component]
fn Tags(inline: usize) -> impl IntoView {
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
                {move || tags.get().into_iter().take(inline).map(|t| {
                    let tag = t.clone();
                    view! {
                        <button class="tag" title=format!("Show everything tagged #{t}") on:click=move |_| {
                            let tag = tag.clone();
                            spawn(async move { store.open_tag(&tag).await });
                        }>{format!("#{t}")}</button>
                    }
                }).collect_view()}
            </span>
            <button class="tag-add" id="tb-tags" title="Edit tags" aria-label="Edit tags" aria-haspopup="dialog"
                aria-expanded=move || store.tags_open.get().to_string() class:active=move || store.tags_open.get()
                on:click=move |_| store.tags_open.update(|o| *o = !*o)>
                {move || match tags.with(|t| t.len()) {
                    n if n > inline => format!("+{} more", n - inline),
                    _ => "+ tag".to_string(),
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
