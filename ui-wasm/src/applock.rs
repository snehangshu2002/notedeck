//! In-app App Lock UI: full-viewport lock overlay, idle auto-lock tracker, manual lock helper,
//! and Settings panel section (`AppLockSettings`).

use std::cell::Cell;

use leptos::prelude::*;
use serde::{Deserialize, Serialize};

use crate::settings::SetRow;
use crate::tauri::{invoke, NoArgs};
use crate::util::{add_listener, body_class, by_id, spawn, timeout, toast, toast_err};

/// Mirror of `applock::AppLockStatus` from `src-tauri`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppLockStatus {
    pub enabled: bool,
    pub locked: bool,
    pub auto_lock_minutes: u32,
    pub retry_after_secs: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SetPasscodeArgs<'a> {
    current: Option<&'a str>,
    new_code: &'a str,
    auto_lock_minutes: Option<u32>,
}

#[derive(Serialize)]
struct CodeArgs<'a> {
    code: &'a str,
}

#[derive(Serialize)]
struct CurrentArgs<'a> {
    current: &'a str,
}

#[derive(Serialize)]
struct TimeoutArgs {
    minutes: u32,
}

const TIMEOUT_OPTIONS: &[(u32, &str)] = &[
    (0, "Never (manual only)"),
    (1, "1 minute"),
    (5, "5 minutes"),
    (15, "15 minutes"),
    (30, "30 minutes"),
    (60, "60 minutes"),
];

const ACTIVITY_THROTTLE_MS: f64 = 1_000.0;
const IDLE_CHECK_MS: u64 = 10_000;
const MIN_PASSCODE_LEN: usize = 4;

thread_local! {
    static STATUS: std::cell::RefCell<Option<RwSignal<AppLockStatus>>> = const { std::cell::RefCell::new(None) };
    static RETRY_SECS: std::cell::RefCell<Option<RwSignal<u64>>> = const { std::cell::RefCell::new(None) };
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    static LAST_ACTIVITY_MS: Cell<f64> = const { Cell::new(0.0) };
    static COUNTDOWN_RUNNING: Cell<bool> = const { Cell::new(false) };
}

/// Global reactive signal holding the latest App Lock status.
pub fn status_signal() -> RwSignal<AppLockStatus> {
    STATUS.with(|slot| {
        if let Some(sig) = *slot.borrow() {
            return sig;
        }
        let sig = RwSignal::new(AppLockStatus::default());
        *slot.borrow_mut() = Some(sig);
        sig
    })
}

fn retry_signal() -> RwSignal<u64> {
    RETRY_SECS.with(|slot| {
        if let Some(sig) = *slot.borrow() {
            return sig;
        }
        let sig = RwSignal::new(0);
        *slot.borrow_mut() = Some(sig);
        sig
    })
}

fn now_ms() -> f64 {
    js_sys::Date::now()
}

fn touch_activity(force: bool) {
    let now = now_ms();
    LAST_ACTIVITY_MS.with(|last| {
        if force || now - last.get() >= ACTIVITY_THROTTLE_MS {
            last.set(now);
        }
    });
}

fn apply_status(st: AppLockStatus) {
    let was_locked = status_signal().get_untracked().locked;
    let wait = st.retry_after_secs;
    status_signal().set(st.clone());
    if wait > 0 {
        set_retry_countdown(wait);
    } else if !st.locked {
        retry_signal().set(0);
    }
    if was_locked && !st.locked {
        touch_activity(true);
    }
}

fn set_retry_countdown(secs: u64) {
    retry_signal().set(secs);
    if secs == 0 {
        return;
    }
    let already = COUNTDOWN_RUNNING.with(|r| {
        if r.get() {
            true
        } else {
            r.set(true);
            false
        }
    });
    if !already {
        tick_countdown();
    }
}

fn tick_countdown() {
    timeout(1_000, || {
        let cur = retry_signal().get_untracked();
        if cur <= 1 {
            retry_signal().set(0);
            COUNTDOWN_RUNNING.with(|r| r.set(false));
        } else {
            retry_signal().set(cur - 1);
            tick_countdown();
        }
    });
}

fn parse_retry_from_err(err: &str) -> Option<u64> {
    let marker = "Try again in ";
    let start = err.find(marker)? + marker.len();
    let digits: String = err[start..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok().filter(|&n| n > 0)
}

/// True while NoteDeck is currently locked behind the overlay.
pub fn is_locked() -> bool {
    status_signal().get_untracked().locked
}

/// Fetch the current status from the backend.
pub async fn refresh_status() {
    if let Ok(st) = invoke::<_, AppLockStatus>("applock_status", &NoArgs {}).await {
        apply_status(st);
    }
}

/// Manually lock NoteDeck (used by `Ctrl+Alt+L`, Command Palette, and Settings "Lock now").
pub fn lock_now() {
    spawn(async move {
        let current = status_signal().get_untracked();
        if !current.enabled {
            // Re-check backend once in case status was stale.
            refresh_status().await;
            if !status_signal().get_untracked().enabled {
                toast("App Lock is not enabled. Set it up in Settings \u{2192} Security.", "info");
                return;
            }
        }
        match invoke::<_, AppLockStatus>("applock_lock", &NoArgs {}).await {
            Ok(st) => apply_status(st),
            Err(e) => toast_err(e),
        }
    });
}

fn lock_silent() {
    spawn(async move {
        if let Ok(st) = invoke::<_, AppLockStatus>("applock_lock", &NoArgs {}).await {
            apply_status(st);
        }
    });
}

fn set_shell_inert(locked: bool) {
    body_class("nd-app-locked", locked);
    if let Some(app) = by_id("app") {
        if locked {
            let _ = app.set_attribute("inert", "");
            let _ = app.set_attribute("aria-hidden", "true");
        } else {
            let _ = app.remove_attribute("inert");
            let _ = app.remove_attribute("aria-hidden");
        }
    }
}

fn schedule_idle_check() {
    timeout(IDLE_CHECK_MS, || {
        let st = status_signal().get_untracked();
        if st.enabled && !st.locked && st.auto_lock_minutes > 0 {
            let elapsed_ms = now_ms() - LAST_ACTIVITY_MS.with(|c| c.get());
            let limit_ms = (st.auto_lock_minutes as f64) * 60_000.0;
            if elapsed_ms >= limit_ms {
                lock_silent();
            }
        }
        schedule_idle_check();
    });
}

/// Install global App Lock status sync, inert shell effect, and throttled idle tracker.
/// Safe to call once from `App()`.
pub fn install() {
    let first = INSTALLED.with(|flag| {
        if flag.get() {
            false
        } else {
            flag.set(true);
            true
        }
    });
    if !first {
        return;
    }

    let sig = status_signal();
    touch_activity(true);

    // Keep `#app` inert and body class in sync whenever lock state changes.
    Effect::new(move |_| {
        let locked = sig.get().locked;
        set_shell_inert(locked);
    });

    // Fetch initial lock state (starts locked if enabled on disk).
    spawn(refresh_status());

    // Listen to user activity on `window` (throttled to at most once per second).
    if let Some(win) = web_sys::window() {
        let target: web_sys::EventTarget = win.clone().into();
        for event_name in ["pointerdown", "keydown", "wheel", "mousemove"] {
            let listener = add_listener(&target, event_name, |_| {
                if !is_locked() {
                    touch_activity(false);
                }
            });
            // App-lifetime listener.
            std::mem::forget(listener);
        }
        if let Some(doc) = win.document() {
            let doc_target: web_sys::EventTarget = doc.into();
            let vis = add_listener(&doc_target, "visibilitychange", |_| {
                let st = status_signal().get_untracked();
                if st.enabled && !st.locked && st.auto_lock_minutes > 0 {
                    let elapsed_ms = now_ms() - LAST_ACTIVITY_MS.with(|c| c.get());
                    if elapsed_ms >= (st.auto_lock_minutes as f64) * 60_000.0 {
                        lock_silent();
                    }
                }
            });
            std::mem::forget(vis);
        }
    }

    schedule_idle_check();
}

/// Crisp padlock SVG (self-contained so `util.rs` needs no edits).
fn padlock_icon(cls: &str) -> impl IntoView {
    view! {
        <svg class=format!("ic {cls}") viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <rect x="3" y="11" width="18" height="11" rx="2" ry="2"/>
            <path d="M7 11V7a5 5 0 0 1 10 0v4"/>
        </svg>
    }
}

/// Full-screen blurred lock overlay shown whenever `status.locked == true`.
#[component]
pub fn AppLockOverlay() -> impl IntoView {
    let status = status_signal();
    let retry = retry_signal();
    let code = RwSignal::new(String::new());
    let error = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let show_pw = RwSignal::new(false);
    let input_ref = NodeRef::<leptos::html::Input>::new();

    // Auto-focus the password input whenever the overlay becomes active.
    Effect::new(move |_| {
        if status.get().locked {
            error.set(String::new());
            code.set(String::new());
            show_pw.set(false);
            timeout(30, move || {
                if let Some(el) = input_ref.get_untracked() {
                    let _ = el.focus();
                }
            });
        }
    });

    let on_submit = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() || retry.get_untracked() > 0 {
            return;
        }
        let entered = code.get_untracked();
        if entered.is_empty() {
            error.set("Enter your PIN or password.".into());
            return;
        }
        busy.set(true);
        error.set(String::new());
        spawn(async move {
            let res = invoke::<_, AppLockStatus>("applock_unlock", &CodeArgs { code: &entered }).await;
            match res {
                Ok(st) => {
                    if code.try_get_untracked().is_some() {
                        code.set(String::new());
                        error.set(String::new());
                    }
                    apply_status(st);
                }
                Err(e) => {
                    if let Some(secs) = parse_retry_from_err(&e) {
                        set_retry_countdown(secs);
                    }
                    if error.try_get_untracked().is_some() {
                        error.set(e);
                        if let Some(el) = input_ref.get_untracked() {
                            let _ = el.focus();
                            el.select();
                        }
                    }
                }
            }
            if busy.try_get_untracked().is_some() {
                busy.set(false);
            }
        });
    };

    let on_keydown = move |ev: web_sys::KeyboardEvent| {
        // Keep keystrokes trapped inside the lock screen overlay.
        ev.stop_propagation();
    };

    move || {
        status.get().locked.then(|| {
            view! {
                <div
                    class="nd-lock-overlay"
                    role="dialog"
                    aria-modal="true"
                    aria-label="NoteDeck is locked"
                    on:keydown=on_keydown
                >
                    <div class="nd-lock-card">
                        <div class="nd-lock-icon-wrap">{padlock_icon("nd-lock-icon")}</div>
                        <h2 class="nd-lock-title">"NoteDeck is locked"</h2>
                        <p class="nd-lock-subtitle">"Enter your PIN or password to continue."</p>

                        <form class="nd-lock-form" on:submit=on_submit autocomplete="off">
                            <div class="nd-lock-input-row">
                                <input
                                    node_ref=input_ref
                                    class="nd-lock-input"
                                    type=move || if show_pw.get() { "text" } else { "password" }
                                    placeholder="PIN or password"
                                    aria-label="PIN or password"
                                    autocomplete="current-password"
                                    disabled=move || busy.get()
                                    prop:value=code
                                    on:input=move |ev| {
                                        code.set(event_target_value(&ev));
                                        if !error.get_untracked().is_empty() {
                                            error.set(String::new());
                                        }
                                    }
                                />
                                <button
                                    type="button"
                                    class="btn small nd-lock-toggle-vis"
                                    aria-label=move || if show_pw.get() { "Hide PIN or password" } else { "Show PIN or password" }
                                    on:click=move |_| show_pw.update(|v| *v = !*v)
                                >
                                    {move || if show_pw.get() { "Hide" } else { "Show" }}
                                </button>
                            </div>

                            {move || {
                                let wait = retry.get();
                                let msg = error.get();
                                if wait > 0 {
                                    Some(view! {
                                        <p class="nd-lock-error" role="alert">
                                            {format!("Too many failed attempts. Try again in {wait} second{}.", if wait == 1 { "" } else { "s" })}
                                        </p>
                                    }.into_any())
                                } else if !msg.is_empty() {
                                    Some(view! {
                                        <p class="nd-lock-error" role="alert">{msg}</p>
                                    }.into_any())
                                } else {
                                    None
                                }
                            }}

                            <button
                                type="submit"
                                class="btn primary nd-lock-submit"
                                disabled={move || busy.get() || retry.get() > 0}
                            >
                                {move || if busy.get() { "Unlocking\u{2026}" } else { "Unlock" }}
                            </button>
                        </form>
                    </div>
                </div>
            }
        })
    }
}

/// Settings panel section for configuring App Lock.
#[component]
pub fn AppLockSettings() -> impl IntoView {
    let status = status_signal();
    let retry = retry_signal();
    let mode = RwSignal::new("none"); // "none" | "change" | "disable"
    let current_code = RwSignal::new(String::new());
    let new_code = RwSignal::new(String::new());
    let confirm_code = RwSignal::new(String::new());
    let setup_timeout = RwSignal::new(15u32);
    let feedback = RwSignal::new(String::new());
    let feedback_err = RwSignal::new(false);
    let busy = RwSignal::new(false);

    // Sync status whenever the settings section is opened.
    spawn(refresh_status());

    let clear_fields = move || {
        current_code.set(String::new());
        new_code.set(String::new());
        confirm_code.set(String::new());
    };

    let set_msg = move |msg: String, is_err: bool| {
        feedback.set(msg);
        feedback_err.set(is_err);
    };

    let on_timeout_change = move |ev: web_sys::Event| {
        let minutes: u32 = event_target_value(&ev).parse().unwrap_or(0);
        spawn(async move {
            match invoke::<_, AppLockStatus>("applock_set_timeout", &TimeoutArgs { minutes }).await {
                Ok(st) => {
                    apply_status(st);
                    toast("Auto-lock timeout updated", "info");
                }
                Err(e) => toast_err(e),
            }
        });
    };

    view! {
        <div class="nd-lock-settings">
            <p class="set-intro">
                "Protects NoteDeck on screen; files remain plain on disk for external editors and Git."
            </p>

            {move || {
                let sc = crate::keys::shown("Ctrl+Alt+L");
                let enabled = status.with(|s| s.enabled);
                if enabled {
                    view! {
                        <SetRow label="App Lock" hint=format!("Press {sc} anytime to lock NoteDeck.")>
                            <span class="nd-lock-badge">"Enabled"</span>
                            <button class="btn small" type="button" on:click=move |_| lock_now()>
                                {padlock_icon("nd-lock-btn-icon")}
                                "Lock now"
                            </button>
                        </SetRow>

                        <SetRow label="Auto-lock after inactivity" hint="Automatically lock when NoteDeck has been idle.">
                            <select
                                aria-label="Auto-lock timeout"
                                on:change=on_timeout_change
                            >
                                {TIMEOUT_OPTIONS.iter().map(|&(mins, label)| {
                                    view! { <option value=mins.to_string() selected=move || status.with(|s| s.auto_lock_minutes) == mins>{label}</option> }
                                }).collect_view()}
                            </select>
                        </SetRow>

                        <div class="set-actions">
                            <button
                                class="btn small"
                                type="button"
                                on:click=move |_| {
                                    clear_fields();
                                    set_msg(String::new(), false);
                                    mode.set(if mode.get_untracked() == "change" { "none" } else { "change" });
                                }
                            >
                                "Change PIN / password"
                            </button>
                            <button
                                class="btn small danger"
                                type="button"
                                on:click=move |_| {
                                    clear_fields();
                                    set_msg(String::new(), false);
                                    mode.set(if mode.get_untracked() == "disable" { "none" } else { "disable" });
                                }
                            >
                                "Disable App Lock"
                            </button>
                        </div>

                        {move || match mode.get() {
                            "change" => {
                                let on_change = move |ev: web_sys::SubmitEvent| {
                                    ev.prevent_default();
                                    if busy.get_untracked() || retry.get_untracked() > 0 {
                                        return;
                                    }
                                    let cur = current_code.get_untracked();
                                    let pw = new_code.get_untracked();
                                    let conf = confirm_code.get_untracked();
                                    if cur.is_empty() {
                                        set_msg("Enter your current PIN or password.".into(), true);
                                        return;
                                    }
                                    if pw.chars().count() < MIN_PASSCODE_LEN {
                                        set_msg(format!("New PIN or password must be at least {MIN_PASSCODE_LEN} characters long."), true);
                                        return;
                                    }
                                    if pw != conf {
                                        set_msg("The new entries do not match.".into(), true);
                                        return;
                                    }
                                    busy.set(true);
                                    set_msg(String::new(), false);
                                    spawn(async move {
                                        let args = SetPasscodeArgs {
                                            current: Some(&cur),
                                            new_code: &pw,
                                            auto_lock_minutes: None,
                                        };
                                        match invoke::<_, AppLockStatus>("applock_set_passcode", &args).await {
                                            Ok(st) => {
                                                apply_status(st);
                                                if busy.try_get_untracked().is_some() {
                                                    clear_fields();
                                                    mode.set("none");
                                                    set_msg("PIN or password updated.".into(), false);
                                                    toast("App Lock PIN / password updated", "info");
                                                }
                                            }
                                            Err(e) => {
                                                if let Some(secs) = parse_retry_from_err(&e) {
                                                    set_retry_countdown(secs);
                                                }
                                                if feedback.try_get_untracked().is_some() {
                                                    set_msg(e, true);
                                                }
                                            }
                                        }
                                        if busy.try_get_untracked().is_some() {
                                            busy.set(false);
                                        }
                                    });
                                };
                                Some(view! {
                                    <form class="nd-lock-settings-form" on:submit=on_change autocomplete="off">
                                        <h4>"Change PIN / password"</h4>
                                        <label class="nd-lock-field">
                                            <span>"Current PIN or password"</span>
                                            <input
                                                type="password"
                                                autocomplete="current-password"
                                                disabled=move || busy.get()
                                                prop:value=current_code
                                                on:input=move |ev| current_code.set(event_target_value(&ev))
                                            />
                                        </label>
                                        <label class="nd-lock-field">
                                            <span>"New PIN or password"</span>
                                            <input
                                                type="password"
                                                autocomplete="new-password"
                                                placeholder="At least 4 characters"
                                                disabled=move || busy.get()
                                                prop:value=new_code
                                                on:input=move |ev| new_code.set(event_target_value(&ev))
                                            />
                                        </label>
                                        <label class="nd-lock-field">
                                            <span>"Confirm new PIN or password"</span>
                                            <input
                                                type="password"
                                                autocomplete="new-password"
                                                disabled=move || busy.get()
                                                prop:value=confirm_code
                                                on:input=move |ev| confirm_code.set(event_target_value(&ev))
                                            />
                                        </label>
                                        <div class="set-actions">
                                            <button type="submit" class="btn small primary" disabled={move || busy.get() || retry.get() > 0}>
                                                {move || if busy.get() { "Saving\u{2026}" } else { "Save new PIN / password" }}
                                            </button>
                                            <button type="button" class="btn small" on:click=move |_| { clear_fields(); set_msg(String::new(), false); mode.set("none"); }>
                                                "Cancel"
                                            </button>
                                        </div>
                                    </form>
                                }.into_any())
                            }
                            "disable" => {
                                let on_disable = move |ev: web_sys::SubmitEvent| {
                                    ev.prevent_default();
                                    if busy.get_untracked() || retry.get_untracked() > 0 {
                                        return;
                                    }
                                    let cur = current_code.get_untracked();
                                    if cur.is_empty() {
                                        set_msg("Enter your current PIN or password to disable App Lock.".into(), true);
                                        return;
                                    }
                                    busy.set(true);
                                    set_msg(String::new(), false);
                                    spawn(async move {
                                        match invoke::<_, AppLockStatus>("applock_disable", &CurrentArgs { current: &cur }).await {
                                            Ok(st) => {
                                                apply_status(st);
                                                if busy.try_get_untracked().is_some() {
                                                    clear_fields();
                                                    mode.set("none");
                                                    set_msg("App Lock disabled.".into(), false);
                                                    toast("App Lock disabled", "info");
                                                }
                                            }
                                            Err(e) => {
                                                if let Some(secs) = parse_retry_from_err(&e) {
                                                    set_retry_countdown(secs);
                                                }
                                                if feedback.try_get_untracked().is_some() {
                                                    set_msg(e, true);
                                                }
                                            }
                                        }
                                        if busy.try_get_untracked().is_some() {
                                            busy.set(false);
                                        }
                                    });
                                };
                                Some(view! {
                                    <form class="nd-lock-settings-form" on:submit=on_disable autocomplete="off">
                                        <h4>"Disable App Lock"</h4>
                                        <p class="set-intro">"Enter your current PIN or password to remove the lock screen."</p>
                                        <label class="nd-lock-field">
                                            <span>"Current PIN or password"</span>
                                            <input
                                                type="password"
                                                autocomplete="current-password"
                                                disabled=move || busy.get()
                                                prop:value=current_code
                                                on:input=move |ev| current_code.set(event_target_value(&ev))
                                            />
                                        </label>
                                        <div class="set-actions">
                                            <button type="submit" class="btn small danger" disabled={move || busy.get() || retry.get() > 0}>
                                                {move || if busy.get() { "Disabling\u{2026}" } else { "Disable App Lock" }}
                                            </button>
                                            <button type="button" class="btn small" on:click=move |_| { clear_fields(); set_msg(String::new(), false); mode.set("none"); }>
                                                "Cancel"
                                            </button>
                                        </div>
                                    </form>
                                }.into_any())
                            }
                            _ => None,
                        }}
                    }.into_any()
                } else {
                    let on_enable = move |ev: web_sys::SubmitEvent| {
                        ev.prevent_default();
                        if busy.get_untracked() {
                            return;
                        }
                        let pw = new_code.get_untracked();
                        let conf = confirm_code.get_untracked();
                        let mins = setup_timeout.get_untracked();
                        if pw.chars().count() < MIN_PASSCODE_LEN {
                            set_msg(format!("PIN or password must be at least {MIN_PASSCODE_LEN} characters long."), true);
                            return;
                        }
                        if pw != conf {
                            set_msg("The two entries do not match.".into(), true);
                            return;
                        }
                        busy.set(true);
                        set_msg(String::new(), false);
                        spawn(async move {
                            let args = SetPasscodeArgs {
                                current: None,
                                new_code: &pw,
                                auto_lock_minutes: Some(mins),
                            };
                            match invoke::<_, AppLockStatus>("applock_set_passcode", &args).await {
                                Ok(st) => {
                                    apply_status(st);
                                    if busy.try_get_untracked().is_some() {
                                        clear_fields();
                                        set_msg("App Lock enabled.".into(), false);
                                        toast("App Lock enabled", "info");
                                    }
                                }
                                Err(e) => {
                                    if feedback.try_get_untracked().is_some() {
                                        set_msg(e, true);
                                    }
                                }
                            }
                            if busy.try_get_untracked().is_some() {
                                busy.set(false);
                            }
                        });
                    };
                    view! {
                        <form class="nd-lock-settings-form" on:submit=on_enable autocomplete="off">
                            <h4>"Enable App Lock"</h4>
                            <p class="set-intro">
                                {format!("Require a PIN or password when NoteDeck opens, after inactivity, or when you press {sc}.")}
                            </p>
                            <label class="nd-lock-field">
                                <span>"PIN or password"</span>
                                <input
                                    type="password"
                                    autocomplete="new-password"
                                    placeholder="At least 4 characters"
                                    disabled=move || busy.get()
                                    prop:value=new_code
                                    on:input=move |ev| new_code.set(event_target_value(&ev))
                                />
                            </label>
                            <label class="nd-lock-field">
                                <span>"Confirm PIN or password"</span>
                                <input
                                    type="password"
                                    autocomplete="new-password"
                                    placeholder="Re-enter PIN or password"
                                    disabled=move || busy.get()
                                    prop:value=confirm_code
                                    on:input=move |ev| confirm_code.set(event_target_value(&ev))
                                />
                            </label>
                            <SetRow label="Auto-lock after inactivity">
                                <select
                                    aria-label="Auto-lock timeout"
                                    on:change=move |ev| {
                                        if let Ok(m) = event_target_value(&ev).parse::<u32>() {
                                            setup_timeout.set(m);
                                        }
                                    }
                                >
                                    {TIMEOUT_OPTIONS.iter().map(|&(mins, label)| {
                                        view! { <option value=mins.to_string() selected=move || setup_timeout.get() == mins>{label}</option> }
                                    }).collect_view()}
                                </select>
                            </SetRow>
                            <div class="set-actions">
                                <button type="submit" class="btn small primary" disabled=move || busy.get()>
                                    {move || if busy.get() { "Enabling\u{2026}" } else { "Enable App Lock" }}
                                </button>
                            </div>
                        </form>
                    }.into_any()
                }
            }}

            {move || {
                let msg = feedback.get();
                (!msg.is_empty()).then(|| view! {
                    <p
                        class=move || if feedback_err.get() { "nd-lock-feedback is-error" } else { "nd-lock-feedback is-ok" }
                        role=move || if feedback_err.get() { "alert" } else { "status" }
                    >
                        {msg}
                    </p>
                })
            }}
        </div>
    }
}
