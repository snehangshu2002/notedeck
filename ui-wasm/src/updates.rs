//! New versions of NoteDeck: the button at the bottom of the sidebar, "What's new", and the
//! settings page. The backend (`updates.rs`) looks for them and downloads them.

use std::cell::{Cell, RefCell};

use leptos::prelude::*;
use notedeck_types::updates::{blocks, Block, Span, UpdatePhase, UpdateStatus, UpdateWay};
use serde_json::json;
use wasm_bindgen::{JsCast, JsValue};

use crate::dialogs::{confirm_box, focused, refocus, trap_tab};
use crate::settings::{toggle, SetRow};
use crate::state::{use_store, Store};
use crate::tauri::{invoke, invoke_unit, listen, window_target, NoArgs};
use crate::util::{icon_view, is_mac, query, spawn, timeout, toast, toast_err};

#[derive(Clone, Copy)]
struct Ui {
    status: RwSignal<UpdateStatus>,
    news_open: RwSignal<bool>,
    relaunching: RwSignal<bool>,
}

thread_local! {
    static UI: Cell<Option<Ui>> = const { Cell::new(None) };
    static OPENER: RefCell<Option<web_sys::HtmlElement>> = const { RefCell::new(None) };
}

fn ui() -> Ui {
    UI.get().unwrap_or_else(|| {
        let new = Ui { status: RwSignal::new(UpdateStatus::default()), news_open: RwSignal::new(false), relaunching: RwSignal::new(false) };
        UI.set(Some(new));
        new
    })
}

/// Called once by `App`, which owns the signals.
pub fn install(store: Store) {
    let ui = ui();
    spawn(async move {
        let _ = listen("update-status", move |p: JsValue| {
            if let Ok(s) = serde_wasm_bindgen::from_value::<UpdateStatus>(p) {
                ui.status.set(s);
            }
        })
        .await;
        let _ = listen("update-settle", move |p: JsValue| {
            let me = window_target().map_or("main".to_string(), |t| t.label);
            if p.as_string().is_some_and(|asking| asking != me) {
                spawn(settle(store));
            }
        })
        .await;
        if let Ok(s) = invoke::<_, UpdateStatus>("update_status", &NoArgs {}).await {
            ui.status.set(s);
        }
    });
}

/// Another window is about to relaunch NoteDeck: save what can be saved without a question. What
/// is left stays unsaved, and the backend then refuses.
async fn settle(store: Store) {
    if store.dirty.get_untracked() && store.config.with_untracked(|c| c.autosave) {
        store.save(true).await;
    }
    store.flush_notes_save().await;
    crate::bulk::report_unsaved(store.dirty.get_untracked(), store.current.get_untracked()).await;
    let _ = invoke_unit("update_settled", &NoArgs {}).await;
}

async fn relaunch(store: Store) {
    let busy = ui().relaunching;
    if busy.get_untracked() {
        return;
    }
    if store.bulk_busy.get_untracked() {
        toast("Files are being changed. Try again in a moment.", "info");
        return;
    }
    busy.set(true);
    if let Err(e) = try_relaunch(store).await {
        toast_err(e);
    }
    busy.set(false);
}

async fn try_relaunch(store: Store) -> Result<(), String> {
    if !store.confirm_leave().await {
        return Ok(());
    }
    store.flush_notes_save().await;
    if store.notes_dirty.get_value() {
        return Err("The companion note could not be saved, so NoteDeck was not relaunched.".into());
    }
    crate::bulk::report_unsaved(store.dirty.get_untracked(), store.current.get_untracked()).await;
    if let Some(question) = invoke::<_, Option<String>>("update_relaunch", &json!({ "force": false })).await? {
        if confirm_box("Relaunch NoteDeck?", &question, "Relaunch", false).await {
            invoke::<_, Option<String>>("update_relaunch", &json!({ "force": true })).await?;
        }
    }
    Ok(())
}

/// The user can do something about a new version now.
fn waiting(s: &UpdateStatus) -> bool {
    matches!(s.phase, UpdatePhase::Available | UpdatePhase::Ready | UpdatePhase::Installed) && !(s.way == UpdateWay::Itself && s.checking)
}

fn starts(phase: UpdatePhase) -> bool {
    matches!(phase, UpdatePhase::Ready | UpdatePhase::Installed)
}

fn action_label(s: &UpdateStatus) -> &'static str {
    match s.phase {
        UpdatePhase::Ready => "Relaunch to update",
        UpdatePhase::Installed => "Relaunch",
        _ => "Update available",
    }
}

fn act(store: Store) {
    if starts(ui().status.with_untracked(|s| s.phase)) {
        spawn(relaunch(store));
    } else {
        spawn(async move {
            if let Err(e) = invoke_unit("update_page", &NoArgs {}).await {
                toast_err(e);
            }
        });
    }
}

fn hint(s: &UpdateStatus) -> String {
    match (s.phase, s.way) {
        (UpdatePhase::Ready, _) => format!("Saves your notes, installs version {} and opens NoteDeck again", s.version),
        (UpdatePhase::Installed, _) => format!("Version {} is installed. Saves your notes and starts it", s.version),
        (_, UpdateWay::Apt) => format!("Show how to update to version {}", s.version),
        _ => format!("Open the download page of version {}", s.version),
    }
}

/// At the bottom of the sidebar, whatever it shows.
#[component]
pub fn UpdateCard() -> impl IntoView {
    let store = use_store();
    let Ui { status, relaunching, .. } = ui();
    view! {
        <button id="update-card" hidden=move || !status.with(waiting) disabled=relaunching
            title=move || status.with(hint) on:click=move |_| act(store)>
            {move || icon_view(if starts(status.with(|s| s.phase)) { "sync" } else { "download" }, "")}
            <span class="update-text">
                <span>{move || if relaunching.get() { "Relaunching\u{2026}" } else { status.with(action_label) }}</span>
                <small>{move || status.with(|s| format!("NoteDeck {}", s.version))}</small>
            </span>
        </button>
    }
}

/// The same in the rail, while the sidebar is hidden.
#[component]
pub fn RailUpdate() -> impl IntoView {
    let store = use_store();
    let Ui { status, relaunching, .. } = ui();
    view! {
        <button class="rail-btn update" id="rail-update" hidden=move || !store.sidebar_collapsed.get() || !status.with(waiting)
            disabled=relaunching aria-label=move || status.with(action_label)
            title=move || status.with(|s| format!("{}: {}", action_label(s), hint(s))) on:click=move |_| act(store)>
            {move || icon_view(if starts(status.with(|s| s.phase)) { "sync" } else { "download" }, "")}
        </button>
    }
}

/// What "What's new" shows: the new version once it is known, else the one that was just
/// installed. (version, notes)
fn news(s: &UpdateStatus) -> Option<(String, String)> {
    if waiting(s) && !s.notes.trim().is_empty() {
        Some((s.version.clone(), s.notes.clone()))
    } else if !s.news.is_empty() {
        Some((s.current.clone(), s.news.clone()))
    } else {
        None
    }
}

pub fn is_open() -> bool {
    ui().news_open.get_untracked()
}

fn open_news() {
    OPENER.with(|o| *o.borrow_mut() = focused());
    ui().news_open.set(true);
    timeout(0, || {
        if let Some(b) = query(".news-panel .icon-btn").and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = b.focus();
        }
    });
}

pub fn close() {
    let Ui { status, news_open, .. } = ui();
    if !news_open.get_untracked() {
        return;
    }
    news_open.set(false);
    refocus(OPENER.with(|o| o.borrow_mut().take()));
    if status.with_untracked(|s| !s.news.is_empty()) {
        spawn(async {
            let _ = invoke_unit("update_news_seen", &NoArgs {}).await;
        });
    }
}

/// In the top bar while there is news.
#[component]
pub fn NewsButton() -> impl IntoView {
    let status = ui().status;
    view! {
        <button class="pill-btn" id="top-news" title="What's new in NoteDeck" aria-label="What's new" hidden=move || status.with(|s| news(s).is_none())
            on:click=move |_| open_news()>{icon_view("sparkle", "")}<span>"What's new"</span></button>
    }
}

fn line(spans: Vec<Span>) -> impl IntoView {
    spans
        .into_iter()
        .map(|s| match s {
            Span::Plain(t) => t.into_any(),
            Span::Bold(t) => view! { <b>{t}</b> }.into_any(),
            Span::Code(t) => view! { <code>{t}</code> }.into_any(),
        })
        .collect_view()
}

#[component]
pub fn NewsPanel() -> impl IntoView {
    let store = use_store();
    let Ui { status, news_open, .. } = ui();
    // What was opened stays while the status changes under it.
    move || {
        let (version, notes) = news_open.get().then(|| status.with_untracked(news)).flatten()?;
        let body = blocks(&notes)
            .into_iter()
            .map(|b| match b {
                Block::Heading(t) => view! { <h4>{t}</h4> }.into_any(),
                Block::Text(s) => view! { <p>{line(s)}</p> }.into_any(),
                Block::Items(items) => view! { <ul>{items.into_iter().map(|s| view! { <li>{line(s)}</li> }).collect_view()}</ul> }.into_any(),
            })
            .collect_view();
        Some(view! {
            <div class="settings-backdrop" on:mousedown=move |ev| if ev.target() == ev.current_target() { close() }>
                <div class="news-panel" role="dialog" aria-modal="true" aria-label="What's new" on:keydown=move |ev| trap_tab(&ev, ".news-panel")>
                    <header>
                        <img src="icon.png" alt="" draggable="false"/>
                        <div><h3>"What's new"</h3><small>{format!("NoteDeck {version}")}</small></div>
                        <button class="icon-btn" title="Close (Esc)" aria-label="Close" on:click=move |_| close()>{icon_view("x", "")}</button>
                    </header>
                    <div class="news-body" tabindex="0">{body}</div>
                    <footer hidden=move || !status.with(waiting)>
                        <button class="btn primary" title=move || status.with(hint) on:click=move |_| { close(); act(store) }>
                            {move || status.with(|s| if starts(s.phase) { action_label(s) } else if s.way == UpdateWay::Apt { "How to update" } else { "Download" })}
                        </button>
                    </footer>
                </div>
            </div>
        })
    }
}

/// Settings > Updates.
#[component]
pub fn UpdatesPage() -> impl IntoView {
    let store = use_store();
    let Ui { status, relaunching, .. } = ui();
    let busy = move || status.with(|s| s.checking || s.phase == UpdatePhase::Downloading);
    let state = move || {
        status.with(|s| match s.phase {
            UpdatePhase::Downloading => format!("Downloading version {}: {}%", s.version, s.percent),
            _ if s.checking => "Looking for a new version\u{2026}".into(),
            _ if !s.error.is_empty() => s.error.clone(),
            UpdatePhase::Available => format!("Version {} is available.", s.version),
            UpdatePhase::Ready => format!("Version {} is ready. Relaunch NoteDeck to install it.", s.version),
            UpdatePhase::Installed => format!("Version {} is installed. Relaunch NoteDeck to use it.", s.version),
            UpdatePhase::None if s.checked_at > 0 => "You have the newest version.".into(),
            UpdatePhase::None => "Not checked since NoteDeck was started.".into(),
        })
    };
    // The Mac beta is not part of the releases: there is nothing to check.
    let mac = is_mac();
    let how = move || match status.with(|s| s.way) {
        _ if mac => "This Mac version is a beta test build. It does not update itself: to get a newer build, quit NoteDeck and replace it in Applications.",
        UpdateWay::Itself => "New versions are downloaded in the background and installed when you relaunch NoteDeck.",
        UpdateWay::Apt => "This NoteDeck was installed with apt or a .deb. NoteDeck tells you about a new version, and apt installs it.",
        UpdateWay::Manual => "NoteDeck tells you about a new version. You install it the way you installed this one.",
    };
    let set = move |on: bool| {
        spawn(async move {
            if let Err(e) = invoke_unit("update_set_automatic", &json!({ "on": on })).await {
                toast(format!("Could not save the setting: {e}"), "error");
            }
        })
    };
    view! {
        <p class="set-intro">{how}</p>
        <div class="set-row">
            <div class="set-text">
                <span class="set-label">{move || status.with(|s| format!("NoteDeck {}", s.current))}</span>
                <small id="update-state" role="status" hidden=mac>{state}</small>
            </div>
            <div class="set-control" hidden=mac>
                <button class="btn small" id="update-check" disabled=busy
                    on:click=move |_| spawn(async { let _ = invoke_unit("update_check", &NoArgs {}).await; })>"Check now"</button>
            </div>
        </div>
        {(!mac).then(|| view! {
            <SetRow label="Check automatically" hint="Asks GitHub shortly after the start and every 12 hours. Nothing about you or your notes is sent.">
                {toggle("Check for updates automatically", move || status.with(|s| s.automatic), set)}
            </SetRow>
        })}
        <div class="set-actions" hidden=move || !status.with(waiting)>
            <button class="btn small primary" disabled=relaunching on:click=move |_| act(store)>
                {move || status.with(|s| if starts(s.phase) { action_label(s) } else if s.way == UpdateWay::Apt { "How to update" } else { "Download" })}
            </button>
            <button class="btn small" hidden=move || status.with(|s| news(s).is_none()) on:click=move |_| { crate::settings::close(); open_news() }>"What's new"</button>
        </div>
    }
}
