//! Settings › Web clipper: switch the browser extension's way in on, and pair the extension.

use leptos::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::ai_access::code_box;
use crate::dialogs::confirm_box;
use crate::settings::{toggle, SetRow};
use crate::tauri::invoke;
use crate::util::{spawn, toast};

const HELP: &str = "https://github.com/snehangshu2002/notedeck/tree/main/clipper";

/// What `clipper_status` answers.
#[derive(Clone, Default, Deserialize)]
struct Status {
    enabled: bool,
    code: String,
    port: Option<u16>,
}

type Shown = RwSignal<Option<Result<Status, String>>>;

/// Run a clipper command and show what it answers.
async fn ask(shown: Shown, command: &str, args: serde_json::Value) {
    match invoke::<_, Status>(command, &args).await {
        Ok(s) => {
            let _ = shown.try_set(Some(Ok(s)));
        }
        Err(e) if command == "clipper_status" => {
            let _ = shown.try_set(Some(Err(e)));
        }
        Err(e) => {
            toast(format!("Could not save the setting: {e}"), "error");
            // Draws the switch again as it really is.
            let _ = shown.try_update(|_| ());
        }
    }
}

#[component]
pub fn ClipperPage() -> impl IntoView {
    let shown: Shown = RwSignal::new(None);
    let load = move || spawn(async move { ask(shown, "clipper_status", json!({})).await });
    load();
    let enabled = move || shown.with(|s| matches!(s, Some(Ok(s)) if s.enabled));
    view! {
        <p class="set-intro">"The web clipper is a browser extension for Chrome, Edge and Firefox. It saves the article, the selected text or a bookmark of the page you are reading as a Markdown note."</p>
        <SetRow label="Let the web clipper save notes" hint="Only on this computer, and only with the pairing code. This is off until you switch it on.">
            {toggle("Let the web clipper save notes", enabled, move |on| {
                spawn(async move { ask(shown, "clipper_set", json!({"enabled": on})).await });
            })}
        </SetRow>
        {move || match shown.get() {
            None => view! { <p class="set-empty" role="status">"Loading\u{2026}"</p> }.into_any(),
            Some(Err(e)) => view! {
                <p class="google-notice error" role="alert">{format!("Could not get the state of the web clipper: {e}")}</p>
                <button class="btn small" on:click=move |_| load()>"Try again"</button>
            }.into_any(),
            Some(Ok(s)) if !s.enabled => ().into_any(),
            Some(Ok(s)) => view! { <Pairing status=s shown=shown/> }.into_any(),
        }}
        <h4>"Add the extension to your browser"</h4>
        <p class="set-intro">"Get the \u{201c}clipper\u{201d} folder of NoteDeck and keep it where it can stay. In Chrome or Edge, open chrome://extensions or edge://extensions, switch on developer mode, choose \u{201c}Load unpacked\u{201d} and pick the folder. In Firefox, open about:debugging, choose \u{201c}This Firefox\u{201d}, then \u{201c}Load Temporary Add-on\u{201d} and pick manifest.json in the folder. Then click the extension's button and paste the pairing code."</p>
        <button class="btn small" on:click=move |_| crate::dialogs::open_help(HELP)>"Open the instructions"</button>
    }
}

#[component]
fn Pairing(status: Status, shown: Shown) -> impl IntoView {
    let renew = move |_| {
        spawn(async move {
            let ask_first = "The extension stops working until you paste the new code into it.";
            if confirm_box("Make a new pairing code?", ask_first, "New code", true).await {
                ask(shown, "clipper_new_code", json!({})).await;
            }
        });
    };
    let listening = match status.port {
        Some(port) => format!("Waiting for the extension on this computer, port {port}."),
        None => "Not listening. Another NoteDeck may be doing it, or other programs use the ports 47821 to 47825.".to_string(),
    };
    view! {
        <h4>"Pairing"</h4>
        <p class="set-intro" role="status">{listening}</p>
        {(!status.code.is_empty()).then(|| view! {
            {code_box("Pairing code", "Paste it into the extension. Anyone who has it can add notes and see the names of your folders.", "Copy the pairing code", "Pairing code copied", status.code)}
        })}
        <button class="btn small" on:click=renew>"New pairing code"</button>
    }
}
