//! Tab bar (port of `renderTabs` / `bindTabBar` in `ui/app.js`).

use leptos::prelude::*;
use serde_json::json;
use wasm_bindgen::JsCast;

use notedeck_types::Node;

use notedeck_types::shortcuts::names;

use crate::dialogs::{modal, Btn, CtxItem, Field, ModalSpec};
use crate::state::{key, use_store, Store, Target};
use crate::util::{
    attr, closest, context_menu, display_name, entry_display_name, icon_view, kind_icon_view, query, request_frame, scroll_nearest,
    spawn, timeout, toast, toast_err,
};
use leptos::leptos_dom::helpers::window_event_listener;

/// Close every tab `keep` says no to. The tab being shown is saved first; when it closes, the
/// tab at `next` takes over.
async fn close_where(store: Store, keep: impl Fn(usize) -> bool, next: usize) {
    let active = untrack(|| store.active_tab());
    let closing_active = active.is_some_and(|i| !keep(i));
    if closing_active && !store.confirm_leave().await {
        return;
    }
    let (mut kept, mut closed) = (Vec::new(), Vec::new());
    for (i, t) in store.tabs.get_untracked().into_iter().enumerate() {
        if keep(i) {
            kept.push(t);
        } else {
            closed.push((i, t));
        }
    }
    store.tabs.set(kept);
    // Reopening starts with the last one: put them back from left to right.
    closed.reverse();
    let roots: Vec<u32> = closed.iter().map(|(_, t)| t.root).collect();
    store.tabs_closed(closed);
    if closing_active {
        store.show_tab_or_home(next).await;
    }
    store.release_loose(roots).await;
}

fn reorder(store: Store, from: usize, to: usize) {
    store.tabs.update(|tabs| {
        if from < tabs.len() && to < tabs.len() {
            let t = tabs.remove(from);
            tabs.insert(to, t);
        }
    });
    store.persist_tabs();
}

/// Open the find bar once the tab's viewer is ready.
fn find_when_ready(store: Store, t: Target, tries: u32) {
    if !store.is_current(t.root, &t.path) || store.open_find() {
        return;
    }
    if tries == 0 {
        toast("This file can't be searched", "info");
        return;
    }
    timeout(150, move || find_when_ready(store, t.clone(), tries - 1));
}

async fn find_in_tab(store: Store, t: Target) {
    if !store.is_current(t.root, &t.path) {
        store.reveal_in_tree(t.root, &t.path);
        store.open_entry(t.root, &t.path, None).await;
    }
    find_when_ready(store, t, 20);
}

async fn move_to_window(store: Store, t: Target) {
    let active = store.is_current(t.root, &t.path);
    // Save first: the new window reads the file from disk.
    if active {
        if !store.confirm_leave().await {
            return;
        }
        store.flush_notes_save().await;
    }
    if let Err(e) = crate::tauri::invoke_unit("open_tab_window", &json!({"root": t.root, "path": t.path})).await {
        toast_err(e);
        return;
    }
    let idx = store.tabs.with_untracked(|v| v.iter().position(|x| x.root == t.root && x.path == t.path));
    if let Some(i) = idx {
        store.close_tab(i).await;
    }
}

/// Every folder below `nodes`, except `skip` and what is inside it.
fn folders(nodes: &[Node], skip: &str, out: &mut Vec<String>) {
    for n in nodes.iter().filter(|n| n.is_dir && n.path != skip) {
        out.push(n.path.clone());
        folders(n.children.as_deref().unwrap_or_default(), skip, out);
    }
}

/// Move the file or folder itself, chosen from a list of the open folders.
async fn move_to_folder(store: Store, t: Target) {
    let here = t.path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let mut roots: Vec<u32> = store.config.with_untracked(|c| c.roots.iter().map(|r| r.id).collect());
    roots.sort_by_key(|r| *r != t.root); // this folder first
    let mut dests: Vec<(u32, String)> = Vec::new();
    for r in roots {
        let mut dirs = vec![String::new()];
        store.trees.with_untracked(|trees| {
            if let Some(nodes) = trees.get(&r) {
                folders(nodes, if r == t.root { &t.path } else { "" }, &mut dirs);
            }
        });
        dests.extend(dirs.into_iter().filter(|d| r != t.root || d != here).map(|d| (r, d)));
    }
    if dests.is_empty() {
        toast("There is no other folder to move this to", "info");
        return;
    }
    let options = dests
        .iter()
        .enumerate()
        .map(|(i, (r, d))| {
            let lib = store.root_name(*r);
            (i.to_string(), if d.is_empty() { lib } else { format!("{lib} / {d}") })
        })
        .collect();
    let mut spec = ModalSpec::new(&format!("Move \u{201c}{}\u{201d}", entry_display_name(&t.path, t.is_dir)));
    spec.fields = vec![Field::select("dest", "To folder", "0", options)];
    spec.buttons = vec![Btn::cancel(), Btn::primary("Move", "move")];
    let Some(r) = modal(spec).await else { return };
    let Some((root, dir)) = r.text("dest").parse::<usize>().ok().and_then(|i| dests.get(i).cloned()) else { return };
    if root == t.root {
        store.move_entry(root, &t.path, &dir).await;
    } else {
        store.move_entry_cross_root(t.root, &t.path, root, &dir).await;
    }
}

/// What tells tabs with the same name apart: the nearest folder in which they differ, or the
/// library. `tabs` holds (library, path); None where the name is unique.
fn tab_hints(tabs: &[(String, String)]) -> Vec<Option<String>> {
    let dirs = |p: &str| -> Vec<String> { p.split('/').rev().skip(1).map(String::from).collect() };
    tabs.iter()
        .enumerate()
        .map(|(i, (lib, path))| {
            let twins: Vec<&(String, String)> = tabs
                .iter()
                .enumerate()
                .filter(|(j, (_, p))| *j != i && !p.is_empty() && display_name(p) == display_name(path))
                .map(|(_, t)| t)
                .collect();
            if twins.is_empty() || path.is_empty() {
                return None;
            }
            let mine = dirs(path);
            // The first folder upwards that no twin has at the same level, else the closest one.
            let level = (0..mine.len()).find(|l| twins.iter().all(|(_, p)| dirs(p).get(*l) != mine.get(*l)));
            Some(match level.or((!mine.is_empty()).then_some(0)) {
                Some(l) if twins.iter().any(|(_, p)| p != path) => mine[l].clone(),
                _ => lib.clone(),
            })
        })
        .collect()
}

fn open_tab_menu(store: Store, ev: web_sys::MouseEvent, idx: usize, t: Target) {
    let tabs = store.tabs.get_untracked();
    let last = tabs.len().saturating_sub(1);
    let rel_path = if t.path.is_empty() { store.root_name(t.root) } else { t.path.clone() };
    let (reveal_root, reveal_path) = (t.root, t.path.clone());
    let (fm_root, fm_path) = (t.root, t.path.clone());

    let mut items: Vec<CtxItem> = vec![CtxItem::new("Close", "x", move || {
        spawn(async move { store.close_tab(idx).await });
    })
    .hint(store.key_of_untracked("close-tab").unwrap_or_default())];

    if last > 0 {
        items.push(CtxItem::new("Close others", "", move || {
            spawn(async move { close_where(store, move |i| i == idx, 0).await });
        }));
    }
    if idx < last {
        items.push(CtxItem::new("Close to the right", "", move || {
            spawn(async move { close_where(store, move |i| i <= idx, idx).await });
        }));
    }
    if last > 0 {
        items.push(CtxItem::new("Close all", "", move || {
            spawn(async move { close_where(store, |_| false, 0).await });
        }));
    }
    if untrack(|| store.is_preview_tab(t.root, &t.path)) {
        let (root, p) = (t.root, t.path.clone());
        items.insert(0, CtxItem::new("Keep open", "", move || store.pin_tab(root, &p)).hint("Double-click"));
        items.insert(1, CtxItem::sep());
    }

    if store.closed_tabs.with_untracked(|c| !c.is_empty()) {
        items.push(reopen_item(store));
    }

    items.push(CtxItem::sep());
    // The library itself (empty path) is renamed from the sidebar.
    let loose = store.is_loose(t.root);
    if loose {
        let root = t.root;
        items.push(CtxItem::new(names::OPEN_ITS_FOLDER, "folderOpen", move || spawn(async move { store.open_its_folder(root).await })));
    } else if !t.path.is_empty() {
        let (root, p) = (t.root, t.path.clone());
        items.push(CtxItem::new("Rename\u{2026}", "edit", move || {
            let p = p.clone();
            spawn(async move { store.rename_entry(root, &p).await });
        }).hint(store.key_of_untracked("rename").unwrap_or_default()));
    }
    if !t.is_dir {
        let t = t.clone();
        items.push(CtxItem::new("Find in file", "search", move || {
            let t = t.clone();
            spawn(async move { find_in_tab(store, t).await });
        }).hint(store.key_of_untracked("find").unwrap_or_default()));
    }

    // SSH libraries stay in one window (see `open_tab_window`).
    let remote = store.config.with_untracked(|c| c.roots.iter().any(|r| r.id == t.root && r.is_ssh()));
    let has_new_window = !remote && (last > 0 || crate::tauri::window_target().is_none());
    // A library tab has nothing to rename or find: don't stack two separators.
    if (last > 0 || !t.path.is_empty() || has_new_window) && items.last().is_some_and(|i| !i.sep) {
        items.push(CtxItem::sep());
    }
    if last > 0 {
        let mut sub = Vec::new();
        if idx > 0 {
            sub.push(CtxItem::new("Move left", "arrowLeft", move || reorder(store, idx, idx - 1)));
        }
        if idx < last {
            sub.push(CtxItem::new("Move right", "arrowRight", move || reorder(store, idx, idx + 1)));
        }
        if idx > 0 {
            sub.push(CtxItem::new("Move to start", "", move || reorder(store, idx, 0)));
        }
        if idx < last {
            sub.push(CtxItem::new("Move to end", "", move || reorder(store, idx, last)));
        }
        items.push(CtxItem::submenu("Reorder", "list", sub));
    }
    if !t.path.is_empty() && !loose {
        let t = t.clone();
        items.push(CtxItem::new("Move to folder\u{2026}", "folder", move || {
            let t = t.clone();
            spawn(async move { move_to_folder(store, t).await });
        }));
    }
    if has_new_window {
        let t = t.clone();
        items.push(CtxItem::new("Move to new window", "external", move || {
            let t = t.clone();
            spawn(async move { move_to_window(store, t).await });
        }));
    }

    if items.last().is_some_and(|i| !i.sep) {
        items.push(CtxItem::sep());
    }
    items.push(CtxItem::new("Copy relative path", "file", move || {
        crate::util::copy_text(rel_path.clone(), "Copied relative path");
    }));
    items.push(CtxItem::new("Show in file manager", "folderOpen", move || {
        if store.sidebar_collapsed.get_untracked() {
            store.toggle_sidebar();
        }
        store.reveal_in_tree(reveal_root, &reveal_path);
        request_frame(|| {
            if let Some(el) = query("#trees .row.active") {
                scroll_nearest(&el);
            }
        });
        let p = fm_path.clone();
        spawn(async move {
            if let Err(e) = crate::tauri::invoke_unit("reveal", &json!({"root": fm_root, "path": p})).await {
                toast_err(e);
            }
        });
    }));

    let (x, y) = (ev.client_x() as f64, ev.client_y() as f64);
    if t.is_dir || t.kind != "markdown" {
        return context_menu(x, y, items);
    }
    spawn(async move {
        // Which of the two it offers takes reading the file.
        if let Some(item) = store.page_item(t.root, &t.path).await {
            let at = items.iter().position(|i| i.label == "Copy relative path").unwrap_or(items.len());
            items.insert(at, item);
        }
        context_menu(x, y, items);
    });
}

fn reopen_item(store: Store) -> CtxItem {
    CtxItem::new("Reopen closed tab", "", move || {
        spawn(async move { store.reopen_closed_tab().await });
    })
    .hint(store.key_of_untracked("reopen-tab").unwrap_or_default())
}

fn tab_label(store: Store, t: &Target) -> String {
    if t.path.is_empty() {
        store.root_name(t.root)
    } else {
        entry_display_name(&t.path, t.is_dir).to_string()
    }
}

/// All tabs in a menu, for when they do not fit.
fn open_tab_list(store: Store, ev: web_sys::MouseEvent, hints: Vec<Option<String>>) {
    let active = untrack(|| store.active_tab());
    let items = store
        .tabs
        .get_untracked()
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let mut label = tab_label(store, &t);
            if let Some(h) = hints.get(i).cloned().flatten() {
                label = format!("{label} \u{2014} {h}");
            }
            let icon = if active == Some(i) { "arrowRight" } else { "" };
            CtxItem::new(&label, icon, move || store.go_to_tab(i))
        })
        .collect();
    let Some(r) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).map(|e| e.get_bounding_client_rect()) else { return };
    context_menu(r.left(), r.bottom() + 4.0, items);
}

/// A tab being dragged to another place in the bar.
#[derive(Clone)]
struct TabDrag {
    key: String,
    start_x: f64,
    moving: bool,
}

fn tab_at(store: Store, e: &web_sys::Event) -> Option<(usize, Target)> {
    let k = attr(&closest(e, ".tab")?, "data-key");
    store.tabs.with_untracked(|v| v.iter().enumerate().find(|(_, t)| key(t.root, &t.path) == k).map(|(i, t)| (i, t.clone())))
}

/// While dragging, move the tab as soon as the pointer is past the middle of a neighbour.
fn drag_over(store: Store, k: &str, x: f64) {
    let Some(from) = store.tabs.with_untracked(|v| v.iter().position(|t| key(t.root, &t.path) == k)) else { return };
    let Ok(list) = crate::util::document().query_selector_all("#tab-bar .tab") else { return };
    let mid = |i: usize| {
        let r = list.item(i as u32)?.dyn_into::<web_sys::Element>().ok()?.get_bounding_client_rect();
        Some(r.left() + r.width() / 2.0)
    };
    let mut to = from;
    while to + 1 < list.length() as usize && mid(to + 1).is_some_and(|m| x > m) {
        to += 1;
    }
    while to > 0 && mid(to - 1).is_some_and(|m| x < m) {
        to -= 1;
    }
    if to != from {
        reorder(store, from, to);
    }
    if let Some(bar) = query("#tab-bar") {
        let r = bar.get_bounding_client_rect();
        let step = if x > r.right() - 24.0 { 12 } else if x < r.left() + 24.0 { -12 } else { 0 };
        if step != 0 {
            bar.set_scroll_left(bar.scroll_left() + step);
        }
    }
}

#[component]
pub fn TabBar() -> impl IntoView {
    let store = use_store();
    // Tabs hidden on the left / on the right.
    let hidden = RwSignal::new((false, false));
    let sync = move || {
        if let Some(el) = query("#tab-bar") {
            let (left, max) = (el.scroll_left(), el.scroll_width() - el.client_width());
            let now = (left > 1, left < max - 1);
            if now != hidden.get_untracked() {
                hidden.set(now);
            }
        }
    };
    let drag: StoredValue<Option<TabDrag>> = StoredValue::new(None);
    let dragged = RwSignal::new(String::new());

    let active = Memo::new(move |_| store.active_tab());
    let hints = Memo::new(move |_| {
        store.config.track();
        store.tabs.with(|v| tab_hints(&v.iter().map(|t| (store.root_name(t.root), t.path.clone())).collect::<Vec<_>>()))
    });

    // Keep the active tab in sight.
    Effect::new(move |_| {
        active.track();
        store.tabs.track();
        request_frame(move || {
            if let Some(el) = query("#tab-bar .tab.active").filter(|_| dragged.get_untracked().is_empty()) {
                scroll_nearest(&el);
            }
            sync();
        });
    });
    let on_resize = window_event_listener(leptos::ev::resize, move |_| sync());
    on_cleanup(move || on_resize.remove());

    let click = move |ev: web_sys::MouseEvent| {
        let e: web_sys::Event = ev.clone().into();
        let Some((i, _)) = tab_at(store, &e) else { return };
        if closest(&e, ".tab-close").is_some() {
            spawn(async move { store.close_tab(i).await });
        } else {
            store.go_to_tab(i);
        }
    };
    let dblclick = move |ev: web_sys::MouseEvent| {
        if let Some((_, t)) = tab_at(store, &ev.into()) {
            store.pin_tab(t.root, &t.path);
        }
    };
    let aux = move |ev: web_sys::MouseEvent| {
        let Some((i, _)) = tab_at(store, &ev.clone().into()).filter(|_| ev.button() == 1) else { return };
        ev.prevent_default();
        spawn(async move { store.close_tab(i).await });
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        let dy = ev.delta_y();
        if dy == 0.0 || ev.delta_x().abs() > dy.abs() {
            return;
        }
        let Some(el) = query("#tab-bar") else { return };
        if el.scroll_width() > el.client_width() {
            ev.prevent_default();
            el.set_scroll_left(el.scroll_left() + dy as i32);
        }
    };
    let on_ctx = move |ev: web_sys::MouseEvent| {
        ev.prevent_default();
        match tab_at(store, &ev.clone().into()) {
            Some((i, t)) => open_tab_menu(store, ev, i, t),
            None if store.closed_tabs.with_untracked(|c| !c.is_empty()) => {
                context_menu(ev.client_x() as f64, ev.client_y() as f64, vec![reopen_item(store)]);
            }
            None => {}
        }
    };
    let on_key = move |ev: web_sys::KeyboardEvent| {
        let e: web_sys::Event = ev.clone().into();
        let Some(tab) = closest(&e, ".tab").filter(|_| closest(&e, ".tab-close").is_none()) else { return };
        let Some((i, _)) = tab_at(store, &e) else { return };
        let focus = |el: Option<web_sys::Element>| {
            if let Some(h) = el.and_then(|x| x.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = h.focus();
            }
        };
        match ev.key().as_str() {
            "Enter" | " " => store.go_to_tab(i),
            "Delete" => spawn(async move { store.close_tab(i).await }),
            "ArrowRight" if !ev.alt_key() => focus(tab.next_element_sibling()),
            "ArrowLeft" if !ev.alt_key() => focus(tab.previous_element_sibling()),
            _ => return,
        }
        ev.prevent_default();
    };

    let down = move |ev: web_sys::PointerEvent| {
        let e: web_sys::Event = ev.clone().into();
        if ev.button() != 0 || closest(&e, ".tab-close").is_some() {
            return;
        }
        if let Some((_, t)) = tab_at(store, &e) {
            drag.set_value(Some(TabDrag { key: key(t.root, &t.path), start_x: ev.client_x() as f64, moving: false }));
        }
    };
    let moved = move |ev: web_sys::PointerEvent| {
        let Some(mut d) = drag.get_value() else { return };
        if ev.buttons() & 1 == 0 {
            drag.set_value(None);
            dragged.set(String::new());
            return;
        }
        let x = ev.client_x() as f64;
        if !d.moving {
            if (x - d.start_x).abs() < 6.0 {
                return;
            }
            d.moving = true;
            dragged.set(d.key.clone());
            // From here on the bar gets every pointer event, and no tab gets the click.
            if let Some(bar) = query("#tab-bar") {
                let _ = bar.set_pointer_capture(ev.pointer_id());
            }
            drag.set_value(Some(d.clone()));
        }
        drag_over(store, &d.key, x);
    };
    let up = move |_: web_sys::PointerEvent| {
        drag.set_value(None);
        dragged.set(String::new());
    };

    view! {
        <div id="tab-strip" hidden=move || store.tabs.with(|t| t.is_empty())>
            <div
                id="tab-bar"
                class:more-left=move || hidden.get().0
                class:more-right=move || hidden.get().1
                role="tablist"
                on:click=click
                on:dblclick=dblclick
                on:auxclick=aux
                on:wheel=on_wheel
                on:scroll=move |_| sync()
                on:contextmenu=on_ctx
                on:keydown=on_key
                on:pointerdown=down
                on:pointermove=moved
                on:pointerup=up
                on:pointercancel=up
            >
                <For each=move || store.tabs.get() key=|t| (t.root, t.path.clone(), t.kind.clone()) let:t>
                    {
                        let k = key(t.root, &t.path);
                        let (k1, k2, k3) = (k.clone(), k.clone(), k.clone());
                        let pos = Memo::new(move |_| store.tabs.with(|v| v.iter().position(|x| key(x.root, &x.path) == k1)));
                        let is_active = Memo::new(move |_| pos.get().is_some() && active.get() == pos.get());
                        let is_dirty = move || is_active.get() && store.dirty.get();
                        let preview = Memo::new(move |_| store.preview_tabs.with(|p| p.contains(&k2)));
                        let (root, path) = (t.root, t.path.clone());
                        let gone = Memo::new(move |_| store.is_gone(root, &path));
                        let hint = move || pos.get().and_then(|i| hints.with(|h| h.get(i).cloned().flatten()));
                        // A tab restored before its library was read gets its kind from the tree later.
                        let (kind, kind_path) = (t.kind.clone(), t.path.clone());
                        let kind = Memo::new(move |_| {
                            if !kind.is_empty() {
                                return kind.clone();
                            }
                            store.trees.track();
                            store.node_info(root, &kind_path).map_or("file".to_string(), |n| n.kind)
                        });
                        let path = t.path.clone();
                        let title = move || {
                            store.config.track();
                            let rname = store.root_name(root);
                            let mut s = match store.loose_path(root) {
                                Some(full) => full,
                                None if path.is_empty() => rname,
                                None => format!("{rname} / {path}"),
                            };
                            if gone.get() {
                                s.push_str("\nDeleted or moved");
                            } else if preview.get() {
                                s.push_str("\nPreview: the next file you open replaces it. Double-click to keep it open.");
                            }
                            s
                        };
                        let t2 = t.clone();
                        let label = move || {
                            store.config.track();
                            tab_label(store, &t2)
                        };
                        let icon_path = t.path.clone();
                        let is_dir = t.is_dir;
                        let page_icon = Memo::new(move |_| (!is_dir).then(|| store.page_icon(root, &icon_path)).flatten());
                        view! {
                            <div class="tab" class:active=is_active class:dirty=is_dirty class:preview=preview class:gone=gone
                                class:dragging=move || dragged.with(|d| *d == k3)
                                role="tab" aria-selected=move || is_active.get().to_string()
                                tabindex=move || if is_active.get() { "0" } else { "-1" }
                                data-key=k.clone() title=title>
                                {move || match page_icon.get() {
                                    Some(emoji) => view! { <span class="nd-page-icon-sm" aria-hidden="true">{emoji}</span> }.into_any(),
                                    None => kind_icon_view(kind.get(), || false).into_any(),
                                }}
                                <span class="tab-title">{label}</span>
                                {move || hint().map(|h| view! { <span class="tab-hint">{h}</span> })}
                                <span class="tab-end">
                                    <span class="tab-dirty" aria-label="Unsaved changes"></span>
                                    <button class="tab-close" tabindex="-1" title=move || store.tip("Close tab", "close-tab") aria-label="Close tab">{icon_view("x", "")}</button>
                                </span>
                            </div>
                        }
                    }
                </For>
            </div>
            <button class="pill-btn" id="tab-list" title="All tabs" aria-label="All tabs" aria-haspopup="menu"
                hidden=move || hidden.get() == (false, false)
                on:click=move |ev| open_tab_list(store, ev, hints.get_untracked())>{move || format!("{} open", store.tabs.with(|t| t.len()))}{icon_view("chevronDown", "")}</button>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::tab_hints;

    fn hints(tabs: &[(&str, &str)]) -> Vec<Option<String>> {
        tab_hints(&tabs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>())
    }

    #[test]
    fn hints_only_where_names_collide() {
        let h = hints(&[("L", "a/main.tex"), ("L", "b/main.tex"), ("L", "notes.md"), ("L", "")]);
        assert_eq!(h, [Some("a".into()), Some("b".into()), None, None]);
    }

    #[test]
    fn hints_go_up_to_the_folder_that_differs() {
        let h = hints(&[("L", "one/src/main.tex"), ("L", "two/src/main.tex")]);
        assert_eq!(h, [Some("one".into()), Some("two".into())]);
    }

    #[test]
    fn hints_fall_back_to_the_library() {
        // Same path in two libraries, and a file at the top of a library.
        let h = hints(&[("Work", "a.md"), ("Home", "a.md")]);
        assert_eq!(h, [Some("Work".into()), Some("Home".into())]);
        let h = hints(&[("Work", "a.md"), ("Work", "x/a.md")]);
        assert_eq!(h, [Some("Work".into()), Some("x".into())]);
    }
}
