//! Settings › Google: sign in to Google Tasks and Calendar, which is optional. The backend
//! does everything with Google; no token or secret ever reaches this side.

use std::cell::Cell;

use leptos::prelude::*;
use notedeck_types::google::{GoogleAccount, GoogleDisconnected, GoogleParts, GoogleStatus};
use serde_json::json;

use crate::dialogs::confirm_safe;
use crate::settings::SetRow;
use crate::tauri::{invoke, invoke_unit, listen, NoArgs};
use crate::util::{spawn, toast_err};

thread_local! {
    // Reference-counted signals: they outlive the settings panel that first made them.
    static STATUS: ArcRwSignal<Option<GoogleStatus>> = ArcRwSignal::new(None);
    /// What a disconnect left for the user to do.
    static WARNING: ArcRwSignal<Option<String>> = ArcRwSignal::new(None);
    static LISTENING: Cell<bool> = const { Cell::new(false) };
}

pub fn status() -> ArcRwSignal<Option<GoogleStatus>> {
    STATUS.with(Clone::clone)
}

fn warning() -> ArcRwSignal<Option<String>> {
    WARNING.with(Clone::clone)
}

pub async fn reload() {
    match invoke::<_, GoogleStatus>("google_status", &NoArgs {}).await {
        Ok(s) => status().set(Some(s)),
        Err(e) => toast_err(e),
    }
}

/// Keep `status()` current from now on.
fn watch() {
    if !LISTENING.with(|l| l.replace(true)) {
        spawn(async {
            let _ = listen("google-changed", |_| spawn(reload())).await;
        });
    }
    spawn(reload());
}

fn connect(parts: GoogleParts) {
    warning().set(None);
    spawn(async move {
        // The reason for a failed sign-in is also in the status, which the page shows.
        if let Err(e) = invoke_unit("google_connect", &json!({ "parts": parts })).await {
            if !crate::settings::is_open() {
                toast_err(e);
            }
        }
        reload().await;
    });
}

fn call(command: &'static str, args: serde_json::Value, done: impl FnOnce() + 'static) {
    spawn(async move {
        match invoke_unit(command, &args).await {
            Ok(()) => done(),
            Err(e) => toast_err(e),
        }
        reload().await;
    });
}

fn disconnect() {
    spawn(async {
        // The count of this moment.
        reload().await;
        let unsent = match status().with_untracked(|s| s.as_ref().map_or(0, |s| s.waiting)) {
            0 => String::new(),
            1 => "1 change is not sent to Google yet and will be lost. ".to_string(),
            n => format!("{n} changes are not sent to Google yet and will be lost. "),
        };
        remove(
            "Disconnect from Google?",
            format!(
                "{unsent}NoteDeck withdraws its access and deletes what it stored about your Google account. \
                 This can also sign out NoteDeck on your other computers. Your notes are not changed."
            ),
            "Disconnect",
        );
    });
}

/// Delete the Google data after asking.
fn remove(title: &'static str, ask: String, ok: &'static str) {
    spawn(async move {
        if !confirm_safe(title, &ask, ok).await {
            return;
        }
        match invoke::<_, GoogleDisconnected>("google_disconnect", &NoArgs {}).await {
            Ok(done) => warning().set(done.warning),
            Err(e) => toast_err(e),
        }
        reload().await;
    });
}

#[component]
pub fn GooglePage() -> impl IntoView {
    watch();
    let advanced = RwSignal::new(false);
    let need_client = RwSignal::new(false);
    let tasks = RwSignal::new(true);
    let calendar = RwSignal::new(true);
    // Parts of the status, so that a change rebuilds only what it affects.
    let read = move |f: fn(&GoogleStatus) -> String| status().with(|s| s.as_ref().map(f).unwrap_or_default());
    let account = Memo::new(move |_| status().with(|s| s.as_ref().and_then(|s| s.account.clone())));
    let connecting = Memo::new(move |_| status().with(|s| s.as_ref().is_some_and(|s| s.connecting)));
    let loaded = Memo::new(move |_| status().with(Option::is_some));
    let secret_saved = Memo::new(move |_| status().with(|s| s.as_ref().is_some_and(|s| s.own_secret_saved)));
    let error = move || read(|s| s.error.clone().unwrap_or_default());
    let unreadable = Memo::new(move |_| status().with(|s| s.as_ref().is_some_and(|s| s.unreadable)));
    view! {
        <p class="set-intro">"Google Tasks and Calendar are optional. Nothing is sent to Google until you choose to."</p>
        {move || Some(error()).filter(|e| !e.is_empty()).map(|e| view! { <p class="google-notice error" id="google-error" role="alert">{e}</p> })}
        {move || status().with(|s| s.as_ref().map(|s| s.calendar_blocked)).filter(|n| *n > 0).map(|n| view! {
            <p class="google-notice error" id="google-blocked" role="alert">{crate::google_tasks::blocked_notice(n)}</p>
        })}
        {move || {
            if !loaded.get() {
                return ().into_any();
            }
            if connecting.get() {
                return view! {
                    <div class="google-box" role="status">
                        <p>"Finish signing in in your browser."</p>
                        <button class="btn" id="google-cancel" on:click=move |_| call("google_cancel_connect", json!({}), || {})>"Cancel"</button>
                    </div>
                }.into_any();
            }
            if unreadable.get() {
                return view! {
                    <div class="google-box">
                        <p>"What NoteDeck stored about your Google account can't be read."</p>
                        <button class="btn" id="google-remove-data" on:click=move |_| remove(
                            "Remove Google data?",
                            "NoteDeck deletes what it stored about your Google account. Google may not be told, and an entry \
                             may remain in your system keyring. Your notes are not changed.".to_string(),
                            "Remove",
                        )>"Remove Google data\u{2026}"</button>
                    </div>
                }.into_any();
            }
            match account.get() {
                Some(a) => connected(a, secret_saved.get()).into_any(),
                None => view! {
                    <div class="google-box">
                        <div class="google-parts">
                            <label><input type="checkbox" id="google-tasks" prop:checked=move || tasks.get()
                                on:change=move |ev| tasks.set(event_target_checked(&ev))/>"Tasks"</label>
                            <label><input type="checkbox" id="google-calendar" prop:checked=move || calendar.get()
                                on:change=move |ev| calendar.set(event_target_checked(&ev))/>"Calendar"</label>
                        </div>
                        <button class="btn primary big" id="google-sign-in" disabled=move || !tasks.get() && !calendar.get()
                            on:click=move |_| {
                                let no_client = status().with_untracked(|s| {
                                    s.as_ref().is_some_and(|s| !s.builtin_client && s.own_client_id.is_empty())
                                });
                                need_client.set(no_client);
                                if no_client {
                                    advanced.set(true);
                                } else {
                                    connect(GoogleParts { tasks: tasks.get_untracked(), calendar: calendar.get_untracked() });
                                }
                            }>"Sign in with Google"</button>
                    </div>
                }.into_any(),
            }
        }}
        {move || need_client.get().then(|| view! {
            <p class="google-notice" id="google-need-client" role="alert">"This build of NoteDeck has no Google client of its own. Add your own client ID below, then sign in."</p>
        })}
        {move || warning().get().map(|w| view! { <p class="google-notice" id="google-warning" role="alert">{w}</p> })}
        <button class="btn small google-advanced" id="google-advanced" aria-expanded=move || advanced.get().to_string()
            on:click=move |_| advanced.update(|a| *a = !*a)>"Advanced: use my own client ID"</button>
        {move || advanced.get().then(|| view! { <OwnClient need_client=need_client/> })}
    }
}

fn connected(a: GoogleAccount, secret_saved: bool) -> impl IntoView {
    let wanted = a.wanted;
    let part = |name: &'static str, asked: bool, allowed: bool| {
        let state = match (asked, allowed) {
            (_, true) => "Allowed",
            (true, false) => "Not allowed",
            (false, false) => "Not chosen",
        };
        view! { <div class="set-item"><div class="set-text"><span class="set-label">{name}</span></div><small>{state}</small></div> }
    };
    let refused: Vec<&str> = [("Tasks", wanted.tasks && !a.granted.tasks), ("Calendar", wanted.calendar && !a.granted.calendar)]
        .into_iter()
        .filter_map(|(name, refused)| refused.then_some(name))
        .collect();
    let again = a.needs_reconnect || !refused.is_empty();
    view! {
        <SetRow label="Signed in">
            <span class="google-email" id="google-email">{a.email.clone()}</span>
        </SetRow>
        <div class="set-list">
            {part("Tasks", wanted.tasks, a.granted.tasks)}
            {part("Calendar", wanted.calendar, a.granted.calendar)}
        </div>
        {a.needs_reconnect.then(|| view! {
            <p class="google-notice error" id="google-reconnect-notice" role="alert">"Google no longer accepts this sign-in. Sign in again to carry on; nothing stored is lost."</p>
        })}
        {(a.needs_reconnect && !a.uses_builtin && !secret_saved).then(|| view! {
            <p class="google-notice" id="google-need-secret">"If your client has a secret, enter it again under Advanced before you reconnect."</p>
        })}
        {(!refused.is_empty()).then(|| view! {
            <p class="google-notice" id="google-refused" role="alert">{format!(
                "Access to {} was not allowed. To use it, sign in again and leave its box ticked.", refused.join(" and "))}</p>
        })}
        {a.session_only.then(|| view! {
            <p class="google-notice" id="google-session">"No system keyring could be used, so this sign-in is kept only until you close NoteDeck."</p>
        })}
        {(a.granted.tasks || a.granted.calendar).then(|| view! { <div class="g-settings-line"><crate::google_tasks::SyncLine calendar=true/></div> })}
        {a.granted.tasks.then(|| view! { <crate::google_tasks::TasksSettings/> })}
        {a.granted.calendar.then(|| view! { <crate::calendar::CalendarSettings/> <crate::daily::MeetingSettings/> })}
        <div class="set-actions">
            {again.then(|| view! {
                <button class="btn primary" id="google-reconnect" on:click=move |_| connect(wanted)>"Reconnect"</button>
            })}
            <button class="btn" id="google-disconnect" on:click=move |_| disconnect()>"Disconnect\u{2026}"</button>
        </div>
    }
}

#[component]
fn OwnClient(need_client: RwSignal<bool>) -> impl IntoView {
    let id = RwSignal::new(status().with_untracked(|s| s.as_ref().map(|s| s.own_client_id.clone()).unwrap_or_default()));
    let secret = RwSignal::new(String::new());
    let read = move |f: fn(&GoogleStatus) -> bool| status().with(|s| s.as_ref().is_some_and(f));
    // The sign-in belongs to the client it was made with: with an account only that client's
    // secret can be replaced, and its ID entered again if the settings lost it.
    let account = move |f: fn(&GoogleStatus, &GoogleAccount) -> bool| {
        status().with(|s| s.as_ref().is_some_and(|s| s.account.as_ref().is_some_and(|a| f(s, a))))
    };
    let locked = move || read(|s| s.connecting) || account(|_, a| a.uses_builtin);
    let id_locked = move || locked() || account(|s, a| s.own_client_id == a.client_id);
    let signed_in = move || read(|s| s.account.is_some());
    let has_own = move || read(|s| !s.own_client_id.is_empty());
    let secret_saved = move || read(|s| s.own_secret_saved);
    let save = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let args = json!({ "clientId": id.get_untracked(), "clientSecret": secret.get_untracked() });
        call("google_save_client", args, move || {
            need_client.set(false);
            let _ = secret.try_set(String::new());
        });
    };
    view! {
        <form on:submit=save>
            <SetRow label="Client ID">
                <input type="text" id="google-client-id" aria-label="Client ID" autocomplete="off" spellcheck="false" disabled=id_locked
                    prop:value=move || id.get() on:input=move |ev| id.set(event_target_value(&ev))/>
            </SetRow>
            <SetRow label="Client secret" hint="Kept in the system keyring and never shown again.">
                <input type="password" id="google-client-secret" aria-label="Client secret" autocomplete="off" disabled=locked
                    placeholder=move || if secret_saved() { "A secret is saved" } else { "" }
                    prop:value=move || secret.get() on:input=move |ev| secret.set(event_target_value(&ev))/>
            </SetRow>
            {move || read(|s| s.own_secret_session_only).then(|| view! {
                <p class="google-notice" id="google-secret-session">"No system keyring could be used, so the client secret is kept only until you close NoteDeck."</p>
            })}
            <div class="set-actions">
                <button type="submit" class="btn small" id="google-client-save"
                    disabled=move || locked() || id.with(|i| i.trim().is_empty()) || (signed_in() && secret.with(|s| s.trim().is_empty()))>"Save"</button>
                <button type="button" class="btn small" id="google-client-remove" disabled=move || locked() || signed_in() || !has_own()
                    on:click=move |_| call("google_remove_client", json!({}), move || {
                        let _ = id.try_set(String::new());
                    })>"Remove"</button>
                {move || signed_in().then(|| view! { <small>"Disconnect to change the client ID."</small> })}
            </div>
        </form>
        <h4>"How to get a client ID"</h4>
        <ol class="google-guide">
            <li>"At console.cloud.google.com, create a project and keep it selected."</li>
            <li>"Under APIs & Services > Library, enable the Google Tasks API and the Google Calendar API."</li>
            <li>"Open Google Auth platform > Branding > Get Started. Enter an app name and your email, choose External, and press Create."</li>
            <li>"Under Google Auth platform > Audience, press Publish app, so that it says \"In production\". In \"Testing\" the sign-in ends after 7 days."</li>
            <li>"Under Google Auth platform > Clients, press Create Client and choose the type \"Desktop app\"."</li>
            <li>"Copy the client ID and secret at once (Google may show the secret only then), paste them above and press Save."</li>
        </ol>
    }
}
