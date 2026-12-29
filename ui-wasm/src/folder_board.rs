//! The Board and List folder views: files grouped by one property.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::prelude::*;
use notedeck_types::FolderViewRow;
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::actions::free_name;
use crate::folder::{fmt_full, fmt_when};
use crate::folder_groups::{groups, is_compound, is_locked, row_value, value_label, Group};
use crate::folder_views::{card_body, group_control, row_title, ViewCtx};
use crate::state::Store;
use crate::tauri::{invoke, update_note_property};
use crate::util::{add_listener, attr, body_class, closest, document, kind_icon_static, spawn, timeout, toast, toast_err, Listener};

/// What moving a card needs to know about its file.
#[derive(Clone)]
struct Card {
    path: String,
    title: String,
    value: String,
    locked: bool,
    compound: bool,
}

fn refuse(text: &str) {
    toast(text.to_string(), "info");
}

/// Write the column's value to the file. The board is read again whatever happens, so a card
/// is only ever where its file says it is.
fn move_card(ctx: ViewCtx, prop: &str, card: &Card, value: String, compound: bool) {
    if value == card.value {
        return;
    }
    if card.locked {
        return refuse("This page is locked, so it was not moved.");
    }
    if card.compound {
        return refuse("This file has several values here, so it was not moved. Change them in the table.");
    }
    if compound {
        return refuse("That column stands for several values, so a card can't be moved into it.");
    }
    let (path, prop) = (card.path.clone(), prop.to_string());
    // Keep grouping by this even if it was only the default.
    ctx.remember(|c| c.group_by = prop.clone());
    spawn(async move {
        if let Err(e) = update_note_property(ctx.root, &path, &prop, &value).await {
            toast_err(format!("Could not move the card: {e}"));
        }
        ctx.reload();
    });
}

/// A new page in this folder with the column's value, opened.
fn new_in_column(ctx: ViewCtx, prop: String, value: String) {
    let store: Store = ctx.store;
    let root = ctx.root;
    let dir = ctx.folder.get_value();
    spawn(async move {
        crate::typeahead::start();
        store.need_tree(root).await;
        let name = free_name("Untitled", &store.names_in(root, &dir));
        let args = json!({"root": root, "parent": dir, "name": name, "kind": "page"});
        let path = match invoke::<_, String>("create_note", &args).await {
            Ok(path) => path,
            Err(e) => {
                crate::typeahead::cancel();
                return toast_err(e);
            }
        };
        if !value.is_empty() {
            if let Err(e) = update_note_property(root, &path, &prop, &value).await {
                toast_err(format!("The page was created, but its {prop} could not be set: {e}"));
            }
        }
        // An earlier "Untitled" may have had this name: its cursor is not this one's.
        crate::viewstate::forget(root, &path);
        crate::viewers::text_util::forget_line(root, &path);
        crate::typeahead::page(root, &path);
        store.load_tree(root).await;
        store.reveal_in_tree(root, &path);
        store.pin_tab(root, &path);
        store.open_entry(root, &path, Some(true)).await;
    });
}

#[derive(Default)]
struct Drag {
    ghost: Option<web_sys::HtmlElement>,
    target: Option<web_sys::Element>,
    cancelled: bool,
}

/// Take down the ghost and the highlight.
fn clear(drag: &mut Drag) -> Option<web_sys::Element> {
    if let Some(g) = drag.ghost.take() {
        g.remove();
        body_class("is-dragging", false);
    }
    let target = drag.target.take();
    if let Some(t) = &target {
        let _ = t.class_list().remove_1("fdb-drop");
    }
    target
}

/// Dragging by pointer events: HTML5 drag and drop does not reach the page on Windows.
/// `dropped` gets the column the card was let go over.
fn drag_card(store: Store, ev: web_sys::PointerEvent, title: String, dropped: impl Fn(web_sys::Element) + 'static) {
    let e: web_sys::Event = ev.clone().into();
    if ev.button() != 0 || closest(&e, "select").is_some() {
        return;
    }
    let Some(board) = closest(&e, ".fdb-board") else { return };
    let Some(win) = web_sys::window() else { return };
    let win: web_sys::EventTarget = win.into();
    let (sx, sy) = (ev.client_x() as f64, ev.client_y() as f64);
    let drag = Rc::new(RefCell::new(Drag::default()));
    let handles: Rc<RefCell<Vec<Listener>>> = Rc::new(RefCell::new(Vec::new()));
    let done = Rc::new(Cell::new(false));

    // Ends the drag; `drop` says whether the card was let go on purpose.
    let finish = {
        let (drag, handles) = (drag.clone(), handles.clone());
        Rc::new(move |drop: bool| {
            if done.replace(true) {
                return;
            }
            for h in handles.borrow_mut().drain(..) {
                h.remove();
            }
            let (moved, cancelled, target) = {
                let mut d = drag.borrow_mut();
                let moved = d.ghost.is_some() || d.cancelled;
                let cancelled = d.cancelled;
                (moved, cancelled, clear(&mut d))
            };
            if !moved {
                return;
            }
            // The click that follows must not open the card.
            store.just_dragged.set_value(true);
            timeout(50, move || store.just_dragged.set_value(false));
            if drop && !cancelled {
                if let Some(t) = target {
                    dropped(t);
                }
            }
        })
    };

    let mv = {
        let (drag, finish) = (drag.clone(), finish.clone());
        add_listener(&win, "pointermove", move |e| {
            let Ok(pe) = e.dyn_into::<web_sys::PointerEvent>() else { return };
            // The button was let go where no event reached us.
            if pe.buttons() == 0 {
                return finish(false);
            }
            let (x, y) = (pe.client_x() as f64, pe.client_y() as f64);
            let mut d = drag.borrow_mut();
            if d.cancelled {
                return;
            }
            if d.ghost.is_none() {
                if (x - sx).hypot(y - sy) < 6.0 {
                    return;
                }
                let ghost = document().create_element("div").ok().and_then(|g| g.dyn_into::<web_sys::HtmlElement>().ok());
                let (Some(g), Some(body)) = (ghost, document().body()) else { return };
                g.set_class_name("drag-ghost");
                g.set_text_content(Some(&title));
                let _ = body.append_child(&g);
                body_class("is-dragging", true);
                d.ghost = Some(g);
            }
            if let Some(g) = &d.ghost {
                let _ = g.style().set_property("transform", &format!("translate({}px, {}px)", x + 14.0, y + 10.0));
            }
            // Scroll the board when the card is near one of its sides.
            let rect = board.get_bounding_client_rect();
            if x < rect.left() + 40.0 {
                board.set_scroll_left(board.scroll_left() - 16);
            } else if x > rect.right() - 40.0 {
                board.set_scroll_left(board.scroll_left() + 16);
            }
            let next = document().element_from_point(x as f32, y as f32).and_then(|el| el.closest("[data-board-col]").ok().flatten());
            if next != d.target {
                if let Some(t) = &d.target {
                    let _ = t.class_list().remove_1("fdb-drop");
                }
                if let Some(t) = &next {
                    let _ = t.class_list().add_1("fdb-drop");
                }
                d.target = next;
            }
        })
    };
    let up = {
        let finish = finish.clone();
        add_listener(&win, "pointerup", move |_| finish(true))
    };
    let cancel = {
        let finish = finish.clone();
        add_listener(&win, "pointercancel", move |_| finish(false))
    };
    let blur = {
        let finish = finish.clone();
        add_listener(&win, "blur", move |_| finish(false))
    };
    // Escape drops the drag but keeps listening, so letting go does not count as a click.
    let key = add_listener(&win, "keydown", move |e| {
        let Ok(k) = e.dyn_into::<web_sys::KeyboardEvent>() else { return };
        let mut d = drag.borrow_mut();
        if k.key() == "Escape" && d.ghost.is_some() {
            k.prevent_default();
            k.stop_propagation();
            clear(&mut d);
            d.cancelled = true;
        }
    });
    handles.borrow_mut().extend([mv, up, cancel, blur, key]);
}

#[component]
pub fn BoardView(ctx: ViewCtx, rows: Vec<FolderViewRow>, keys: Vec<String>, prop: String) -> impl IntoView {
    let cfg = ctx.cfg.get_untracked();
    let added = cfg.columns.get(&prop).cloned().unwrap_or_default();
    let columns = groups(&rows, &prop, &added, cfg.empty_last, true);
    let some_without = columns.iter().any(|g| g.value.is_empty() && !g.rows.is_empty());
    // What the "Move to" menus offer: every column a card can go into.
    let targets: Vec<(String, String)> =
        columns.iter().filter(|g| !g.compound).map(|g| (g.value.clone(), value_label(&prop, &g.value))).collect();

    let draft = RwSignal::new(String::new());
    let add_prop = prop.clone();
    let add_column = move || {
        let value = draft.get_untracked().trim().to_string();
        if value.is_empty() {
            return;
        }
        let prop = add_prop.clone();
        ctx.update(|c| {
            c.group_by = prop.clone();
            let list = c.columns.entry(prop).or_default();
            if !list.contains(&value) {
                list.push(value);
            }
        });
    };
    let add_column_key = add_column.clone();

    let board = NodeRef::<leptos::html::Div>::new();
    Effect::new(move |_| {
        if let Some(el) = board.get() {
            let left = ctx.scroll.get_value().0;
            crate::util::request_frame(move || el.set_scroll_left(left));
        }
    });

    let column = |g: &Group| {
        let label = value_label(&prop, &g.value);
        let removable = g.rows.is_empty() && added.iter().any(|v| v.trim() == g.value);
        let (value, value_new, value_rm) = (g.value.clone(), g.value.clone(), g.value.clone());
        let (prop_new, prop_rm) = (prop.clone(), prop.clone());
        let cards = g
            .rows
            .iter()
            .map(|&i| {
                let row = rows[i].clone();
                let card = Card {
                    path: row.path.clone(),
                    title: row_title(&row),
                    value: row_value(&row, &prop),
                    locked: is_locked(&row),
                    compound: is_compound(&row, &prop),
                };
                let (c_drag, c_menu) = (card.clone(), card.clone());
                let (prop_drag, prop_menu) = (prop.clone(), prop.clone());
                let p_open = card.path.clone();
                let options = targets
                    .iter()
                    .map(|(v, l)| view! { <option value=v.clone() selected=*v == card.value>{l.clone()}</option> })
                    .collect_view();
                let aria = format!("Move {} to", card.title);
                let current = card.value.clone();
                view! {
                    <div class="fdb-gcard fdb-bcard" class:fdb-locked=card.locked
                        on:pointerdown=move |ev: web_sys::PointerEvent| {
                            let (card, prop) = (c_drag.clone(), prop_drag.clone());
                            drag_card(ctx.store, ev, c_drag.title.clone(), move |col| {
                                move_card(ctx, &prop, &card, attr(&col, "data-value"), attr(&col, "data-compound") == "1");
                            });
                        }>
                        <button class="fdb-bcard-open" title=row.path.clone()
                            on:click=move |_| if !ctx.store.just_dragged.get_value() { ctx.open(p_open.clone()) }>
                            {card_body(row.clone())}
                        </button>
                        <select class="fdb-select fdb-move" aria-label=aria title="Move to another column"
                            on:change=move |ev| {
                                let next = event_target_value(&ev);
                                // The menu shows where the card is, not where it was asked to go.
                                if let Some(s) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlSelectElement>().ok()) {
                                    s.set_value(&current);
                                }
                                move_card(ctx, &prop_menu, &c_menu, next, false);
                            }>
                            {options}
                        </select>
                    </div>
                }
            })
            .collect_view();
        view! {
            <section class="fdb-col" class:fdb-col-none=g.value.is_empty() && g.rows.is_empty() data-board-col="" data-value=value data-compound=if g.compound { "1" } else { "0" } aria-label=label.clone()>
                <header class="fdb-col-head">
                    <span class="fdb-col-name" title=label.clone()>{label.clone()}</span>
                    <span class="fdb-count">{g.rows.len()}</span>
                    {removable.then(|| view! {
                        <button class="fdb-col-remove" title="Remove this empty column" aria-label="Remove this empty column"
                            on:click=move |_| {
                                let (prop, value) = (prop_rm.clone(), value_rm.clone());
                                ctx.update(|c| {
                                    if let Some(list) = c.columns.get_mut(&prop) {
                                        list.retain(|v| v.trim() != value);
                                    }
                                });
                            }>{crate::util::icon_view("x", "")}</button>
                    })}
                </header>
                <div class="fdb-col-cards">{cards}</div>
                {(!g.compound).then(|| view! {
                    <button class="fdb-col-new" title=format!("New page in {label}")
                        on:click=move |_| new_in_column(ctx, prop_new.clone(), value_new.clone())>
                        {crate::util::icon_view("plus", "")}<span>"New"</span>
                    </button>
                })}
            </section>
        }
    };
    let columns_view = columns.iter().map(column).collect_view();

    view! {
        <div class="fdb-toolbar">
            {group_control(ctx, &keys, &prop)}
            // Empty, that column is always last.
            {some_without.then(|| view! {
                <label class="fdb-check">
                    <input type="checkbox" prop:checked=cfg.empty_last
                        on:change=move |ev| {
                            let last = event_target_checked(&ev);
                            ctx.update(|c| c.empty_last = last);
                        }/>
                    <span>{format!("\u{201c}No {prop}\u{201d} column last")}</span>
                </label>
            })}
        </div>
        <div class="fdb-board" node_ref=board
            on:scroll=move |_| if let Some(el) = board.get_untracked() {
                ctx.scroll.update_value(|s| s.0 = el.scroll_left());
            }>
            {columns_view}
            <div class="fdb-col fdb-col-add">
                <input class="fdb-input" placeholder="New column" aria-label="Value for a new column"
                    prop:value=move || draft.get()
                    on:input=move |ev| draft.set(event_target_value(&ev))
                    on:keydown=move |ev: web_sys::KeyboardEvent| if ev.key() == "Enter" { add_column_key() }/>
                <button class="btn small" on:click=move |_| add_column()>"Add column"</button>
            </div>
        </div>
    }
}

#[component]
pub fn ListView(ctx: ViewCtx, rows: Vec<FolderViewRow>, keys: Vec<String>, prop: String) -> impl IntoView {
    let cfg = ctx.cfg.get_untracked();
    let added = cfg.columns.get(&prop).cloned().unwrap_or_default();
    let list = groups(&rows, &prop, &added, cfg.empty_last, false)
        .into_iter()
        .filter(|g| !g.rows.is_empty())
        .map(|g| {
            let label = value_label(&prop, &g.value);
            let fold = format!("{prop}\u{1f}{}", g.value);
            let open = RwSignal::new(!cfg.collapsed.contains(&fold));
            let items = StoredValue::new(g.rows.iter().map(|&i| rows[i].clone()).collect::<Vec<_>>());
            let count = g.rows.len();
            view! {
                <section class="fdb-group">
                    <button class="fdb-group-head" aria-expanded=move || open.get().to_string()
                        on:click=move |_| {
                            let now = !open.get_untracked();
                            open.set(now);
                            // Remembered without reading the view again.
                            ctx.remember(|c| {
                                if now {
                                    c.collapsed.remove(&fold);
                                } else {
                                    c.collapsed.insert(fold.clone());
                                }
                            });
                        }>
                        <span class="fdb-group-arrow" aria-hidden="true">{move || if open.get() { "\u{25be}" } else { "\u{25b8}" }}</span>
                        <span class="fdb-col-name">{label}</span>
                        <span class="fdb-count">{count}</span>
                    </button>
                    {move || open.get().then(|| items.get_value().into_iter().map(|row| {
                        let p_open = row.path.clone();
                        view! {
                            <button class="fdb-row" title=row.path.clone() on:click=move |_| ctx.open(p_open.clone())>
                                {kind_icon_static(&row.kind)}
                                <span class="fdb-row-title">{row_title(&row)}</span>
                                {row.tags.iter().take(4).map(|t| view! { <span class="fdb-tag">{format!("#{t}")}</span> }).collect_view()}
                                <span class="fdb-row-date muted" title=fmt_full(row.modified)>{fmt_when(row.modified)}</span>
                            </button>
                        }
                    }).collect_view())}
                </section>
            }
        })
        .collect_view();
    view! {
        <div class="fdb-toolbar">{group_control(ctx, &keys, &prop)}</div>
        <div class="fdb-list">{list}</div>
    }
}
