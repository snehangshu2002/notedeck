//! Settings > Keyboard shortcuts: change, add and remove the keys of commands.
//! Every change applies and is saved right away, like the rest of the settings.

use leptos::prelude::*;
use serde_json::json;
use wasm_bindgen::JsCast;

use notedeck_types::shortcuts::{
    command, effective, fixed_use, keys_of, owner, reset, set_keys, taken_defaults, Combo, Overrides, When, GROUPS, MAX_KEYS, TAB_GROUP, VIEWER_KEYS,
};
use notedeck_types::Config;

use crate::dialogs::confirm_box;
use crate::keys::{key_caps, key_name, shown};
use crate::state::{use_store, Store};
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::util::{query, spawn, timeout, toast};

/// The command a new key is being recorded for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Recording {
    id: &'static str,
    /// Add to the keys it has, instead of replacing them.
    add: bool,
    /// Why the last press was refused.
    refused: Option<&'static str>,
}

/// Apply new changes here, save them, and let the backend tell the other windows.
fn save(store: Store, mut changes: Overrides) {
    // A hand-edited entry must not make the backend refuse every later change.
    for keys in changes.values_mut() {
        keys.retain(|k| Combo::parse(k).is_some_and(|c| c.refusal().is_none()));
        keys.truncate(MAX_KEYS);
    }
    store.config.update(|c| c.shortcuts = changes.clone());
    spawn(async move {
        if let Err(e) = invoke_unit("set_settings", &json!({ "shortcuts": changes })).await {
            toast(format!("Could not save the shortcuts: {e}"), "error");
            if let Ok(cfg) = invoke::<_, Config>("get_config", &NoArgs {}).await {
                store.config.set(cfg);
            }
        }
    });
}

fn changes_now(store: Store) -> Overrides {
    store.config.with_untracked(|c| c.shortcuts.clone())
}

/// The key press while recording. Nothing else sees it (`keys::install`).
pub fn record_key(store: Store, e: &web_sys::KeyboardEvent) {
    e.prevent_default();
    e.stop_immediate_propagation();
    let Some(rec) = store.recording.get_untracked() else { return };
    let key = e.key();
    if e.repeat() || matches!(key.as_str(), "Control" | "Shift" | "Alt" | "Meta" | "AltGraph") {
        return;
    }
    if key == "Escape" {
        store.recording.set(None);
        focus_row(rec.id);
        return;
    }
    let ctrl = e.ctrl_key() || e.meta_key();
    let combo = if e.get_modifier_state("AltGraph") {
        Err("AltGr types characters, so it can\u{2019}t be used in a shortcut.")
    } else {
        Combo::from_press(&key_name(&key, &e.code(), e.alt_key()), &e.code(), ctrl, e.shift_key(), e.alt_key())
    };
    match combo {
        Err(why) => store.recording.set(Some(Recording { refused: Some(why), ..rec })),
        Ok(combo) => {
            store.recording.set(None);
            spawn(async move { assign(store, rec, combo).await });
        }
    }
}

/// Give the key to the command, after asking when it is in use.
async fn assign(store: Store, rec: Recording, combo: Combo) {
    let Some(target) = command(rec.id) else { return };
    let changes = changes_now(store);
    let have = keys_of(&changes, rec.id);
    if rec.add && have.contains(&combo) {
        focus_row(rec.id);
        return;
    }
    let name = shown(&combo.format());
    let other = owner(&changes, &combo).filter(|o| o.id != rec.id);
    let mut message: Vec<String> = Vec::new();
    if let Some(o) = other {
        message.push(format!("{name} is used by \u{201c}{}\u{201d}. Move it to \u{201c}{}\u{201d}?", o.label, target.label));
    }
    if let Some(what) = fixed_use(rec.id, &combo).filter(|_| !have.contains(&combo)) {
        message.push(if target.when == When::First {
            format!("{name} is also a fixed key ({what}). Your command takes it first, so that use stops working.")
        } else {
            format!("{name} is also a fixed key ({what}). Where that applies, it does that, and your command does not run.")
        });
    }
    if !message.is_empty() {
        let (title, ok) = if other.is_some() { ("Key already in use", "Move") } else { ("This key has another use", "Use it anyway") };
        if !confirm_box(title, &message.join(" "), ok, false).await {
            focus_row(rec.id);
            return;
        }
    }
    // Read again: the dialog took a while.
    let mut changes = changes_now(store);
    let mut keys = if rec.add { keys_of(&changes, rec.id) } else { Vec::new() };
    if !keys.contains(&combo) && keys.len() < MAX_KEYS {
        keys.push(combo);
    }
    set_keys(&mut changes, rec.id, &keys);
    save(store, changes);
    focus_row(rec.id);
}

async fn reset_one(store: Store, id: &'static str) {
    let taken = taken_defaults(&changes_now(store), id);
    if !taken.is_empty() {
        let list: Vec<String> = taken.iter().map(|(k, o)| format!("{} is used by \u{201c}{}\u{201d}.", shown(&k.format()), o.label)).collect();
        if !confirm_box("Key already in use", &format!("{} Move it back?", list.join(" ")), "Move back", false).await {
            return;
        }
    }
    let mut changes = changes_now(store);
    reset(&mut changes, id);
    save(store, changes);
    focus_row(id);
}

async fn reset_all(store: Store) {
    if confirm_box("Reset all shortcuts?", "Every command gets its default keys again. Keys you created are removed.", "Reset all", true).await {
        save(store, Overrides::new());
    }
}

/// Keep the keyboard on the command after its buttons changed.
fn focus_row(id: &'static str) {
    timeout(0, move || {
        if let Some(b) = query(&format!("[data-command=\"{id}\"] button")).and_then(|b| b.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = b.focus();
        }
    });
}

fn caps(keys: &[String]) -> impl IntoView {
    keys.iter().enumerate().map(|(i, k)| view! {
        {(i > 0).then(|| view! { <span class="or">"or"</span> })}
        <span class="combo">{key_caps(k)}</span>
    }).collect_view()
}

fn matches_filter(filter: &str, label: &str, keys: &[String]) -> bool {
    let text = format!("{label} {}", keys.join(" ")).to_lowercase();
    filter.to_lowercase().split_whitespace().all(|w| text.contains(w))
}

#[component]
pub fn ShortcutsPage() -> impl IntoView {
    let store = use_store();
    let filter = RwSignal::new(String::new());
    let changes = Memo::new(move |_| store.config.with(|c| c.shortcuts.clone()));
    // Recording ends with the page, with a click and when the window loses the focus.
    let stop = move || {
        if store.recording.try_get_untracked().flatten().is_some() {
            store.recording.set(None);
        }
    };
    let click = leptos::leptos_dom::helpers::window_event_listener_untyped("mousedown", move |_| stop());
    let blur = leptos::leptos_dom::helpers::window_event_listener_untyped("blur", move |_| stop());
    on_cleanup(move || {
        click.remove();
        blur.remove();
        stop();
    });
    let list = move || {
        let keys = changes.with(effective);
        let wanted = filter.get();
        let mut shown = false;
        let groups = GROUPS.iter().map(|&group| {
            let rows: Vec<_> = keys.iter()
                .filter(|(c, _)| c.group == group)
                .map(|(c, k)| (*c, k.iter().map(Combo::format).collect::<Vec<_>>()))
                .filter(|(c, k)| matches_filter(&wanted, c.label, k))
                .collect();
            let digits = group == TAB_GROUP && matches_filter(&wanted, "Go to a tab", &["Ctrl+1 to 9".to_string()]);
            if rows.is_empty() && !digits {
                return None;
            }
            shown = true;
            Some(view! {
                <h4>{group}</h4>
                <div class="set-list">
                    {rows.into_iter().map(|(c, k)| row(store, c.id, c.label, k, changes.with_untracked(|m| m.contains_key(c.id)))).collect_view()}
                    {digits.then(|| view! {
                        <div class="set-item key-row">
                            <div class="set-text"><span class="set-label">"Go to a tab (9: the last one)"</span><small>"Fixed"</small></div>
                            <span class="key-list"><span class="combo">{key_caps("Ctrl+1 to 9")}</span></span>
                        </div>
                    })}
                </div>
            })
        }).collect_view();
        let fixed: Vec<_> = VIEWER_KEYS.iter()
            .filter(|(_, k, label)| matches_filter(&wanted, label, &[k.to_string()]))
            .collect();
        let empty = !shown && fixed.is_empty();
        view! {
            {groups}
            {(!fixed.is_empty()).then(|| view! {
                <h4>"Fixed keys"</h4>
                <p class="set-intro">"These keys belong to the editor and the viewers. You cannot change them."</p>
                <div class="set-list">
                    {fixed.into_iter().map(|&(_, k, label)| view! {
                        <div class="set-item key-row">
                            <div class="set-text"><span class="set-label">{label}</span></div>
                            <span class="key-list">{caps(&k.split(" / ").map(String::from).collect::<Vec<_>>())}</span>
                        </div>
                    }).collect_view()}
                </div>
            })}
            {empty.then(|| view! { <p class="set-empty">"Nothing matches."</p> })}
        }
    };
    view! {
        <p class="set-intro">"Press Change, then the new keys. Use Ctrl or Alt, or F1 to F12. Escape cancels."</p>
        <div class="key-tools">
            <input type="text" class="key-filter" placeholder="Filter by name or key" aria-label="Filter shortcuts"
                prop:value=filter on:input=move |ev| filter.set(event_target_value(&ev))/>
            <button class="btn small" disabled=move || changes.with(|m| m.is_empty())
                on:click=move |_| spawn(async move { reset_all(store).await })>"Reset all\u{2026}"</button>
        </div>
        {list}
    }
}

/// One command: its keys and what can be done with them.
fn row(store: Store, id: &'static str, label: &'static str, keys: Vec<String>, changed: bool) -> impl IntoView {
    let recording = Memo::new(move |_| store.recording.get().filter(|r| r.id == id));
    let set = !keys.is_empty();
    let full = keys.len() >= MAX_KEYS;
    let start = move |add: bool| store.recording.set(Some(Recording { id, add, refused: None }));
    let button = move |text: &'static str, what: &str, act: Box<dyn Fn()>| {
        let aria = format!("{what}: {label}");
        view! { <button class="btn small" aria-label=aria on:click=move |_| act()>{text}</button> }
    };
    view! {
        <div class="set-item key-row" data-command=id>
            <div class="set-text">
                <span class="set-label">{label}</span>
                <small class="key-note" role="status">{move || recording.get().map(|r| match r.refused {
                    Some(why) => format!("{why} Try again, or press Escape."),
                    None => "Press the keys now. Escape cancels.".to_string(),
                })}</small>
            </div>
            <span class="key-list">
                {if set { caps(&keys).into_any() } else { view! { <span class="or">"Not set"</span> }.into_any() }}
            </span>
            <span class="key-actions">
                {button(if set { "Change" } else { "Set key" }, "Change the key", Box::new(move || start(false)))}
                {(set && !full).then(|| button("Add", "Add another key", Box::new(move || start(true))))}
                {set.then(|| button("Remove", "Remove the keys", Box::new(move || {
                    let mut changes = changes_now(store);
                    set_keys(&mut changes, id, &[]);
                    save(store, changes);
                    focus_row(id);
                })))}
                {changed.then(|| button("Reset", "Reset to the default", Box::new(move || spawn(async move { reset_one(store, id).await }))))}
            </span>
        </div>
    }
}
