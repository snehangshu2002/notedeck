//! Settings › AI access: which libraries AI clients (MCP) may use, and how to connect one.
//! Changes show at once; when one can't be saved the page goes back to what the backend has.

use leptos::prelude::*;
use notedeck_types::{Config, McpAccess, McpSetup, Root};
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::dialogs::confirm_box;
use crate::settings::{choice_seg, toggle, SetRow};
use crate::state::{use_store, Store};
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::util::{icon_view, js_call, spawn, toast};

const LEVELS: &[(&str, &str)] = &[("none", "No access"), ("read", "Read only"), ("write", "Read and write")];

fn level(c: &Config, root: u32) -> &'static str {
    match c.mcp_access.iter().find(|a| a.root == root) {
        None => "none",
        Some(a) if a.write => "write",
        Some(_) => "read",
    }
}

fn set_level(c: &mut Config, root: u32, level: &str) {
    c.mcp_access.retain(|a| a.root != root);
    if level != "none" {
        c.mcp_access.push(McpAccess { root, write: level == "write" });
    }
}

/// Show a change and save it (`patch`: the arguments of `set_mcp`).
fn change(store: Store, patch: serde_json::Value, apply: impl FnOnce(&mut Config)) {
    let part = |c: &Config| (c.mcp_enabled, c.mcp_access.clone(), c.mcp_run_code);
    let before = store.config.with_untracked(part);
    store.config.update(apply);
    spawn(async move {
        let Err(e) = invoke_unit("set_mcp", &patch).await else { return };
        // Another change may have been saved meanwhile, so ask what is saved now.
        let saved = invoke::<_, Config>("get_config", &NoArgs {}).await.map_or(before, |c| part(&c));
        store.config.update(|c| (c.mcp_enabled, c.mcp_access, c.mcp_run_code) = saved);
        toast(format!("Could not save the setting: {e}"), "error");
    });
}

async fn copy(text: String, done: &str) {
    let write = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w.navigator(), &"clipboard".into()).ok())
        .and_then(|cb| js_call(&cb, "writeText", &[text.into()]))
        .and_then(|p| p.dyn_into::<js_sys::Promise>().ok());
    let ok = match write {
        Some(p) => wasm_bindgen_futures::JsFuture::from(p).await.is_ok(),
        None => false,
    };
    if ok {
        toast(done, "info");
    } else {
        toast("The clipboard is not available. Select the text and copy it with Ctrl+C.", "error");
    }
}

#[component]
pub fn AiPage() -> impl IntoView {
    let store = use_store();
    let enabled = Memo::new(move |_| store.config.with(|c| c.mcp_enabled));
    view! {
        <p class="set-intro">"AI clients on this computer, such as Claude Desktop, Claude Code, Cursor and VS Code, can use your libraries through NoteDeck. This is off until you switch it on."</p>
        <SetRow label="Let AI clients use NoteDeck" hint="They can only use the libraries you open to them.">
            {toggle("Let AI clients use NoteDeck", move || enabled.get(), move |on| {
                change(store, json!({"enabled": on}), move |c| c.mcp_enabled = on);
            })}
        </SetRow>
        {move || enabled.get().then(|| view! { <Libraries/> <RunCode/> <Connect/> })}
    }
}

#[component]
fn Libraries() -> impl IntoView {
    let store = use_store();
    // Only a change of the libraries rebuilds the rows, so the button just pressed keeps the focus.
    let roots = Memo::new(move |_| store.config.with(|c| c.roots.clone()));
    let row = move |r: Root| {
        let id = r.id;
        let icon = if r.path.starts_with("ssh://") { "server" } else { "library" };
        view! {
            <div class="set-item ai-library">
                {icon_view(icon, "")}
                <div class="set-text"><span class="set-label">{r.name.clone()}</span><small class="set-path" title=r.path.clone()>{r.path.clone()}</small></div>
                {choice_seg(
                    format!("Access to {}", r.name),
                    LEVELS,
                    move || store.config.with(|c| level(c, id).to_string()),
                    move |v| {
                        if store.config.with_untracked(|c| level(c, id) != v) {
                            change(store, json!({"access": {"root": id, "level": v}}), move |c| set_level(c, id, v));
                        }
                    },
                )}
            </div>
        }
    };
    view! {
        <h4>"Libraries"</h4>
        <p class="set-intro">"When a client changes a file, the earlier version stays in the version history. Files it deletes go to the system trash. SSH libraries work only while NoteDeck is open."</p>
        <div class="set-list">
            {move || roots.get().into_iter().map(row).collect_view()}
            {move || roots.with(Vec::is_empty).then(|| view! { <p class="set-empty">"No libraries yet. Add one under Libraries, then choose its access here."</p> })}
        </div>
    }
}

#[component]
fn RunCode() -> impl IntoView {
    let store = use_store();
    // The switch is already on while the question is open; "Cancel" turns it off again.
    let asking = RwSignal::new(false);
    let set = move |on: bool| {
        if !on {
            return change(store, json!({"runCode": false}), |c| c.mcp_run_code = false);
        }
        asking.set(true);
        spawn(async move {
            let ask = "Notebook cells and LaTeX documents run as programs with your user account. They can read and change \
                       files outside your libraries, whatever access you chose above. The version history and the trash do \
                       not cover what they do.";
            if confirm_box("Let AI clients run code?", ask, "Let them run code", true).await {
                change(store, json!({"runCode": true}), |c| c.mcp_run_code = true);
            }
            let _ = asking.try_set(false);
        });
    };
    view! {
        <h4>"Code"</h4>
        <SetRow label="Let AI clients run code" hint="Runs notebook cells and compiles LaTeX. Both can read and change files outside your libraries, so switch this on only for clients you trust.">
            {toggle("Let AI clients run code", move || asking.get() || store.config.with(|c| c.mcp_run_code), set)}
        </SetRow>
    }
}

#[component]
fn Connect() -> impl IntoView {
    let setup = RwSignal::new(None::<Result<McpSetup, String>>);
    let load = move || {
        setup.set(None);
        spawn(async move {
            let found = invoke::<_, McpSetup>("mcp_setup", &NoArgs {}).await;
            let _ = setup.try_set(Some(found));
        });
    };
    load();
    view! {
        <h4>"Connect a client"</h4>
        <p class="set-intro">"Add NoteDeck to the client as an MCP server, then restart the client."</p>
        {move || match setup.get() {
            None => view! { <p class="set-empty" role="status">"Loading\u{2026}"</p> }.into_any(),
            Some(Err(e)) => view! {
                <p class="google-notice error" role="alert">{format!("Could not get the setup for clients: {e}")}</p>
                <button class="btn small" on:click=move |_| load()>"Try again"</button>
            }.into_any(),
            Some(Ok(s)) => view! {
                {code_box("Configuration", "For the MCP configuration file of the client. VS Code calls the outer key \"servers\".", "Copy the configuration", "Configuration copied", s.json)}
                {code_box("Claude Code", "Run this command in a terminal.", "Copy the Claude Code command", "Command copied", s.claude_code)}
            }.into_any(),
        }}
    }
}

pub(crate) fn code_box(label: &'static str, hint: &'static str, copy_label: &'static str, done: &'static str, text: String) -> impl IntoView {
    let shown = text.clone();
    view! {
        <div class="ai-setup">
            <div>
                <div class="set-text"><span class="set-label">{label}</span><small>{hint}</small></div>
                <button class="btn small" aria-label=copy_label on:click=move |_| spawn(copy(text.clone(), done))>{icon_view("copy", "")}"Copy"</button>
            </div>
            <pre>{shown}</pre>
        </div>
    }
}
