//! The AI assistant: the panel on the right and its page in Settings (the backend is `ai.rs`
//! there). Answers are shown as text; the note only changes when the user presses a button.

use std::cell::{Cell, RefCell};

use leptos::html;
use leptos::prelude::*;
use notedeck_types::ai::{AiAction, AiAnswer, AiEvent, AiRequest, AiSettings, AiSource, AiStatus, ANTHROPIC, CLAUDE_MODELS, COMPATIBLE};
use notedeck_types::{page, McpAccess};
use serde_json::json;
use wasm_bindgen::prelude::*;

use crate::dialogs::{confirm_box, focused, refocus};
use crate::settings::{choice_seg, toggle, SetRow};
use crate::state::{use_store, Current, Store};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{base_name, icon_view, spawn, timeout, toast, toast_err};
use crate::viewers::editor_bridge::EditorHandle;

#[wasm_bindgen]
extern "C" {
    type Channel;

    #[wasm_bindgen(constructor, js_namespace = ["__TAURI__", "core"])]
    fn new() -> Channel;

    #[wasm_bindgen(method, setter, js_name = onmessage)]
    fn set_onmessage(this: &Channel, f: &Closure<dyn FnMut(JsValue)>);

    #[wasm_bindgen(js_namespace = ["__TAURI__", "core"], js_name = invoke, catch)]
    async fn invoke_with_channel(cmd: &str, args: &JsValue) -> Result<JsValue, JsValue>;
}

/// Where a question came from, so that the answer only goes back there.
#[derive(Clone)]
struct Origin {
    root: u32,
    path: String,
    /// Start, end (in the editor's counting) and text of the selection that was sent.
    selection: Option<(u64, u64, String)>,
}

#[derive(Clone, Copy)]
struct Ai {
    open: RwSignal<bool>,
    status: RwSignal<AiStatus>,
    running: RwSignal<Option<String>>,
    answer: RwSignal<String>,
    notice: RwSignal<String>,
    error: RwSignal<String>,
    sources: RwSignal<Vec<AiSource>>,
    origin: RwSignal<Option<Origin>>,
    /// Extra wish for the selection, and the language to translate into.
    how: RwSignal<String>,
    language: RwSignal<String>,
    question: RwSignal<String>,
    here_only: RwSignal<bool>,
}

thread_local! {
    static AI: Cell<Option<Ai>> = const { Cell::new(None) };
    static OPENER: RefCell<Option<web_sys::HtmlElement>> = const { RefCell::new(None) };
    /// The message handler of the newest request; kept until the next one.
    static HANDLER: RefCell<Option<Closure<dyn FnMut(JsValue)>>> = const { RefCell::new(None) };
}

/// Called once by the shell, before anything that uses the assistant.
pub fn install(store: Store) {
    let ai = Ai {
        open: RwSignal::new(false),
        status: RwSignal::new(AiStatus::default()),
        running: RwSignal::new(None),
        answer: RwSignal::new(String::new()),
        notice: RwSignal::new(String::new()),
        error: RwSignal::new(String::new()),
        sources: RwSignal::new(Vec::new()),
        origin: RwSignal::new(None),
        how: RwSignal::new(String::new()),
        language: RwSignal::new(String::new()),
        question: RwSignal::new(String::new()),
        here_only: RwSignal::new(false),
    };
    AI.with(|a| a.set(Some(ai)));
    // The companion note and the comments take the place of the panel.
    Effect::new(move |_| {
        if (store.notes_open.get() || store.comments.open.get()) && ai.open.get_untracked() {
            stop(ai);
            ai.open.set(false);
        }
    });
    spawn(refresh(ai, false));
}

fn state() -> Option<Ai> {
    AI.with(Cell::get)
}

async fn refresh(ai: Ai, check_key: bool) {
    match invoke::<_, AiStatus>("ai_status", &json!({ "checkKey": check_key })).await {
        Ok(s) => ai.status.set(s),
        Err(e) => toast_err(e),
    }
}

/// Whether the assistant is set up, for the toolbar button.
pub fn enabled() -> bool {
    state().is_some_and(|ai| ai.status.with(|s| s.settings.enabled))
}

pub fn is_open() -> bool {
    state().is_some_and(|ai| ai.open.get())
}

pub fn toggle_panel(store: Store) {
    let Some(ai) = state() else { return };
    if ai.open.get_untracked() {
        close();
    } else {
        open(store);
    }
}

pub fn open(store: Store) {
    let Some(ai) = state() else { return };
    OPENER.with(|o| *o.borrow_mut() = focused());
    if store.notes_open.get_untracked() {
        store.toggle_notes(Some(false));
    }
    store.show_comments(false);
    ai.open.set(true);
    spawn(refresh(ai, false));
    timeout(30, || {
        if let Some(el) = crate::util::query("#ai-panel .ai-body button").and_then(|e| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(e).ok()) {
            let _ = el.focus();
        }
    });
}

pub fn close() {
    let Some(ai) = state() else { return };
    stop(ai);
    ai.open.set(false);
    refocus(OPENER.with(|o| o.borrow_mut().take()));
}

fn stop(ai: Ai) {
    if let Some(id) = ai.running.get_untracked() {
        spawn(async move {
            if let Err(e) = invoke_unit("ai_cancel", &json!({ "id": id })).await {
                toast_err(e);
            }
        });
    }
}

fn open_note(store: Store) -> Option<(u32, String, String)> {
    store.current.with_untracked(|c| match c {
        Some(Current::Entry { root, path, kind, is_dir: false, .. }) => Some((*root, path.clone(), kind.clone())),
        _ => None,
    })
}

/// The editor of the open note.
fn editor(store: Store) -> Option<(EditorHandle, u32, String)> {
    let (ed, path) = crate::daily::active_editor(store)?;
    let (root, open, _) = open_note(store)?;
    (open == path).then_some((ed, root, path))
}

fn selection(ed: &EditorHandle) -> Option<(u64, u64, String)> {
    let view = ed.view_state()?;
    let (a, h) = (view.get("anchor")?.as_u64()?, view.get("head")?.as_u64()?);
    let text = ed.get_selection_text();
    (!text.trim().is_empty()).then(|| (a.min(h), a.max(h), text))
}

/// The text to send and where it came from. `Ask` sends no text from here.
async fn gather(store: Store, action: AiAction) -> Result<(String, Option<Origin>), String> {
    match action {
        AiAction::Ask => Ok((String::new(), open_note(store).map(|(root, path, _)| Origin { root, path, selection: None }))),
        AiAction::Summarize => {
            let (root, path, kind) = open_note(store).ok_or("Open a note first.")?;
            if !matches!(kind.as_str(), "markdown" | "text" | "latex" | "html") {
                return Err("Summarize works on Markdown, text, LaTeX and HTML notes.".into());
            }
            // What is being typed, else the file.
            let text = match editor(store) {
                Some((ed, ..)) => ed.get_value(),
                None => crate::viewers::text_util::read_text(root, &path).await?,
            };
            Ok((text, Some(Origin { root, path, selection: None })))
        }
        _ => {
            let none = "Select some text in the editor first.";
            let (ed, root, path) = editor(store).ok_or(none)?;
            let sel = selection(&ed).ok_or(none)?;
            Ok((sel.2.clone(), Some(Origin { root, path, selection: Some(sel) })))
        }
    }
}

/// What a press of a button sends, in words.
fn what_is_sent(action: AiAction) -> &'static str {
    match action {
        AiAction::Summarize => "the whole text of the open note",
        AiAction::Ask => "your question and matching passages from up to 8 notes in folders with AI access",
        _ => "the selected text and what you typed beside the buttons",
    }
}

fn start(store: Store, action: AiAction) {
    let Some(ai) = state() else { return };
    if ai.running.get_untracked().is_some() {
        return;
    }
    let id = crate::viewers::common::next_token();
    // Set at once, so that a second press does nothing.
    ai.running.set(Some(id.clone()));
    spawn(async move {
        if let Err(e) = ask(store, ai, action, id).await {
            ai.error.set(e);
        }
        ai.running.set(None);
    });
}

async fn ask(store: Store, ai: Ai, action: AiAction, id: String) -> Result<(), String> {
    ai.error.set(String::new());
    let instruction = match action {
        AiAction::Translate => ai.language.get_untracked(),
        AiAction::Ask => String::new(),
        _ => ai.how.get_untracked(),
    };
    let question = ai.question.get_untracked();
    if action == AiAction::Ask && question.trim().is_empty() {
        return Err("Enter a question.".into());
    }
    let (text, origin) = gather(store, action).await?;
    refresh(ai, false).await;
    let status = ai.status.get_untracked();
    if !status.acknowledged {
        let message = format!(
            "This sends {} to {}. Nothing is sent until you press a button, and what you send is handled under that service's terms.",
            what_is_sent(action),
            status.host
        );
        if !confirm_box(&format!("Send text to {}?", status.host), &message, "Send", false).await {
            return Ok(());
        }
        invoke_unit("ai_acknowledge", &json!({ "host": status.host })).await?;
        refresh(ai, false).await;
    }
    let root = if action == AiAction::Ask && ai.here_only.get_untracked() {
        Some(open_note(store).map(|n| n.0).or_else(|| store.drop_target().map(|t| t.0)).ok_or("Open a folder first.")?)
    } else {
        None
    };
    let request = AiRequest { id: id.clone(), action, text, instruction, question, root };
    ai.answer.set(String::new());
    ai.notice.set(String::new());
    ai.sources.set(Vec::new());
    ai.origin.set(origin);
    send(ai, id, request).await
}

async fn send(ai: Ai, id: String, request: AiRequest) -> Result<(), String> {
    let channel = Channel::new();
    let handler = Closure::<dyn FnMut(JsValue)>::new(move |message: JsValue| {
        if ai.running.get_untracked().as_deref() != Some(id.as_str()) {
            return;
        }
        match serde_wasm_bindgen::from_value::<AiEvent>(message) {
            Ok(AiEvent::Delta { text }) => ai.answer.update(|a| a.push_str(&text)),
            Ok(AiEvent::Sources { sources }) => ai.sources.set(sources),
            Err(e) => web_sys::console::warn_1(&e.to_string().into()),
        }
    });
    channel.set_onmessage(&handler);
    HANDLER.with(|h| *h.borrow_mut() = Some(handler));

    let request = serde::Serialize::serialize(&request, &serde_wasm_bindgen::Serializer::json_compatible()).map_err(|e| e.to_string())?;
    let args = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&args, &"request".into(), &request);
    let _ = js_sys::Reflect::set(&args, &"onEvent".into(), channel.as_ref());
    let reply = invoke_with_channel("ai_ask", &args).await.map_err(|e| e.as_string().unwrap_or_else(|| format!("{e:?}")))?;
    let done: AiAnswer = serde_wasm_bindgen::from_value(reply).map_err(|e| e.to_string())?;
    // The whole answer again: a last piece may still be on its way.
    ai.answer.set(done.text);
    ai.notice.set(done.notice);
    Ok(())
}

/// Where the line holding position `at` ends, counted as the editor does (UTF-16 units).
fn line_end(text: &str, at: u64) -> u64 {
    let mut pos = 0;
    for c in text.chars() {
        if c == '\n' && pos >= at {
            break;
        }
        pos += c.len_utf16() as u64;
    }
    pos
}

/// Put the answer into the note: instead of the selection, or below it (else at the end).
fn apply(store: Store, replace: bool) {
    let Some(ai) = state() else { return };
    let Some(origin) = ai.origin.get_untracked() else { return };
    let text = ai.answer.get_untracked();
    let Some((ed, ..)) = editor(store).filter(|(_, root, path)| *root == origin.root && *path == origin.path) else {
        return toast(format!("Open \u{201c}{}\u{201d} in the editor to insert the answer, or copy it.", base_name(&origin.path)), "info");
    };
    let value = ed.get_value().replace("\r\n", "\n");
    if page::parse_settings(&value).locked {
        return toast("This page is locked. Unlock it to change it.", "error");
    }
    if let Some(sent) = &origin.selection {
        if selection(&ed).as_ref() != Some(sent) {
            return toast("The selection changed since you asked. Select the same text again, or copy the answer.", "info");
        }
    }
    if replace {
        if origin.selection.is_none() {
            return;
        }
        ed.replace_selection(&text);
    } else {
        let Some(mut view) = ed.view_state() else { return };
        let at = match &origin.selection {
            // Whole lines end after their line break.
            Some((_, to, sel)) => line_end(&value, to.saturating_sub(u64::from(sel.ends_with('\n')))),
            None => value.encode_utf16().count() as u64,
        };
        view["anchor"] = json!(at);
        view["head"] = json!(at);
        // Only the cursor moves here, not the view.
        if let Some(o) = view.as_object_mut() {
            o.remove("line");
        }
        ed.restore_view(&view);
        ed.replace_selection(&format!("\n\n{text}"));
    }
    ed.focus();
}

fn copy(text: String) {
    spawn(async move {
        if crate::util::write_clipboard(&text).await {
            toast("Copied", "info");
        } else {
            toast("The clipboard is not available. Select the text and copy it with Ctrl+C.", "error");
        }
    });
}

fn provider_line(s: &AiStatus) -> String {
    let model = if s.settings.provider == ANTHROPIC {
        CLAUDE_MODELS.iter().find(|m| m.0 == s.settings.model).map_or(s.settings.model.as_str(), |m| m.1)
    } else {
        &s.settings.compat_model
    };
    format!("{model} at {}", s.host)
}

#[component]
pub fn AiPanel() -> impl IntoView {
    let store = use_store();
    let Some(ai) = state() else { return ().into_any() };
    let set_up = Memo::new(move |_| ai.status.with(|s| s.settings.enabled));
    let keys = move |ev: web_sys::KeyboardEvent| {
        if ev.key() == "Escape" {
            ev.prevent_default();
            ev.stop_propagation();
            close();
        }
    };
    view! {
        <aside id="ai-panel" aria-label="AI assistant" hidden=move || !ai.open.get() on:keydown=keys>
            <div class="notes-head">
                <div class="notes-title">
                    <strong>"AI assistant"</strong>
                    <span>{move || if set_up.get() { ai.status.with(provider_line) } else { String::new() }}</span>
                </div>
                <button class="icon-btn small" title="Close the assistant" aria-label="Close the assistant" on:click=|_| close()>{icon_view("x", "")}</button>
            </div>
            <div class="ai-body">
                {move || if set_up.get() {
                    view! { <Work store=store ai=ai/> }.into_any()
                } else {
                    view! {
                        <p>"The assistant is off. It can summarize a note, rework selected text and answer questions about your notes, using Claude or a server of your own."</p>
                        <button class="btn primary small" on:click=move |_| store.open_settings_at("assistant")>"Set it up"</button>
                    }.into_any()
                }}
            </div>
        </aside>
    }
    .into_any()
}

#[component]
fn Work(store: Store, ai: Ai) -> impl IntoView {
    let busy = move || ai.running.with(Option::is_some);
    let button = move |label: &'static str, action: AiAction| {
        view! { <button class="btn small" disabled=busy on:click=move |_| start(store, action)>{label}</button> }
    };
    let question = NodeRef::<html::Textarea>::new();
    let can_replace = move || ai.origin.with(|o| o.as_ref().is_some_and(|o| o.selection.is_some()));
    let has_origin = move || ai.origin.with(Option::is_some);
    let has_answer = move || !busy() && ai.answer.with(|a| !a.is_empty());
    view! {
        <p class="ai-hint">{move || format!("Text goes to {} only when you press one of these buttons.", ai.status.with(|s| s.host.clone()))}</p>
        <section>
            <h4>"This note"</h4>
            <div class="ai-row">{button("Summarize", AiAction::Summarize)}</div>
        </section>
        <section>
            <h4>"Selected text"</h4>
            <input type="text" class="ai-input" aria-label="How to change it" placeholder="Optional: shorter, more formal\u{2026}" maxlength="500"
                prop:value=move || ai.how.get() on:input=move |ev| ai.how.set(event_target_value(&ev))/>
            <div class="ai-row">
                {button("Improve", AiAction::Improve)}
                {button("Rewrite", AiAction::Rewrite)}
                {button("Continue", AiAction::Continue)}
            </div>
            <div class="ai-row">
                <input type="text" class="ai-input" aria-label="Language to translate into" placeholder="Language, such as French" maxlength="40"
                    prop:value=move || ai.language.get() on:input=move |ev| ai.language.set(event_target_value(&ev))/>
                {button("Translate", AiAction::Translate)}
            </div>
        </section>
        <section>
            <h4>"Ask my notes"</h4>
            <textarea class="ai-input" rows="3" aria-label="Question about your notes" placeholder="Ask a question about your notes" node_ref=question
                prop:value=move || ai.question.get()
                on:input=move |ev| ai.question.set(event_target_value(&ev))
                on:keydown=move |ev| if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) {
                    ev.prevent_default();
                    start(store, AiAction::Ask);
                }></textarea>
            <label class="ai-check">
                <input type="checkbox" prop:checked=move || ai.here_only.get() on:change=move |ev| ai.here_only.set(event_target_checked(&ev))/>
                "Only the current folder"
            </label>
            <div class="ai-row">{button("Ask", AiAction::Ask)}</div>
        </section>
        <section aria-live="polite">
            {move || busy().then(|| view! {
                <div class="ai-row">
                    <span class="ai-hint" role="status">"Working\u{2026}"</span>
                    <button class="btn small" on:click=move |_| stop(ai)>"Stop"</button>
                </div>
            })}
            {move || ai.sources.with(|s| !s.is_empty()).then(|| view! {
                <div class="ai-sources">
                    <span class="ai-hint">"Passages sent from these notes:"</span>
                    <ol>
                        {ai.sources.get().into_iter().map(|s| {
                            let (root, path) = (s.root, s.path.clone());
                            view! {
                                <li><button class="ai-source" title=format!("{} / {}", s.library, s.path)
                                    on:click=move |_| { let path = path.clone(); spawn(async move { store.open_entry(root, &path, None).await; }); }>
                                    {base_name(&s.path).to_string()}
                                </button></li>
                            }
                        }).collect_view()}
                    </ol>
                </div>
            })}
            <div class="ai-answer" hidden=move || ai.answer.with(String::is_empty)>{move || ai.answer.get()}</div>
            {move || ai.notice.with(|n| !n.is_empty()).then(|| view! { <p class="ai-hint" role="status">{ai.notice.get()}</p> })}
            {move || ai.error.with(|n| !n.is_empty()).then(|| view! { <p class="ai-error" role="alert">{ai.error.get()}</p> })}
            {move || has_answer().then(|| view! {
                <div class="ai-row">
                    {has_origin().then(|| view! { <button class="btn small" title="Below the selection, or at the end of the note" on:click=move |_| apply(store, false)>"Insert below"</button> })}
                    {can_replace().then(|| view! { <button class="btn small" on:click=move |_| apply(store, true)>"Replace selection"</button> })}
                    <button class="btn small" on:click=move |_| copy(ai.answer.get_untracked())>"Copy"</button>
                </div>
            })}
        </section>
    }
}

// ------------------------------------------------------------------ settings

fn save(ai: Ai, f: impl FnOnce(&mut AiSettings)) {
    let mut settings = ai.status.with_untracked(|s| s.settings.clone());
    f(&mut settings);
    ai.status.update(|s| s.settings = settings.clone());
    spawn(async move {
        if let Err(e) = invoke_unit("ai_save_settings", &json!({ "settings": settings })).await {
            toast(format!("Could not save the setting: {e}"), "error");
        }
        refresh(ai, true).await;
    });
}

/// Settings, AI assistant.
#[component]
pub fn AiSettingsPage() -> impl IntoView {
    let Some(ai) = state() else { return ().into_any() };
    spawn(refresh(ai, true));
    let on = Memo::new(move |_| ai.status.with(|s| s.settings.enabled));
    let provider = Memo::new(move |_| ai.status.with(|s| s.settings.provider.clone()));
    let url = Memo::new(move |_| ai.status.with(|s| s.settings.compat_url.clone()));
    let model = Memo::new(move |_| ai.status.with(|s| s.settings.compat_model.clone()));
    view! {
        <p class="set-intro">"An assistant inside NoteDeck: summarize a note, rework selected text, or ask a question about your notes. It is separate from AI access, which is for AI programs outside NoteDeck."</p>
        <SetRow label="Use the AI assistant" hint="Nothing is sent until you press a button in the assistant.">
            {toggle("Use the AI assistant", move || on.get(), move |v| save(ai, move |s| s.enabled = v))}
        </SetRow>
        <SetRow label="Provider">
            {choice_seg(
                "Provider",
                &[(ANTHROPIC, "Anthropic"), (COMPATIBLE, "OpenAI-compatible server")],
                move || provider.get(),
                move |v| save(ai, move |s| s.provider = v.into()),
            )}
        </SetRow>
        {move || if provider.get() == ANTHROPIC {
            view! {
                <SetRow label="Model">
                    {choice_seg(
                        "Model",
                        CLAUDE_MODELS,
                        move || ai.status.with(|s| s.settings.model.clone()),
                        move |v| save(ai, move |s| s.model = v.into()),
                    )}
                </SetRow>
                <p class="set-intro">"If a safety check of Claude Opus or Sonnet declines a request, Anthropic may answer it with another Claude model."</p>
            }.into_any()
        } else {
            view! {
                <SetRow label="Server address" hint="Such as http://localhost:11434/v1 for Ollama. Plain http only for this computer.">
                    <input type="text" class="ai-input" aria-label="Server address" spellcheck="false" prop:value=move || url.get()
                        on:change=move |ev| { let v = event_target_value(&ev); save(ai, move |s| s.compat_url = v); }/>
                </SetRow>
                <SetRow label="Model name" hint="As the server calls it.">
                    <input type="text" class="ai-input" aria-label="Model name" spellcheck="false" prop:value=move || model.get()
                        on:change=move |ev| { let v = event_target_value(&ev); save(ai, move |s| s.compat_model = v); }/>
                </SetRow>
            }.into_any()
        }}
        <Key ai=ai/>
        <h4>"What is sent"</h4>
        <p class="set-intro">{move || {
            let host = ai.status.with(|s| s.host.clone());
            format!(
                "Everything goes to {host}. Summarize sends the open note's text. Improve, Rewrite, Continue and Translate send the selected text. \
                 Ask my notes sends your question and passages (at most 8 notes, 10,000 characters) with the notes' paths, \
                 found by searching folders that have AI access."
            )
        }}</p>
        <Folders/>
    }
    .into_any()
}

#[component]
fn Key(ai: Ai) -> impl IntoView {
    let typed = RwSignal::new(String::new());
    let state_text = move || {
        ai.status.with(|s| match (s.has_key, s.key_for_session) {
            (false, _) => "No key saved for this address",
            (true, false) => "Saved in the system keyring",
            (true, true) => "Kept until NoteDeck closes: the system keyring is not available",
        })
    };
    let store_key = move || {
        let key = typed.get_untracked();
        if key.trim().is_empty() {
            return;
        }
        typed.set(String::new());
        spawn(async move {
            match invoke::<_, bool>("ai_set_key", &json!({ "key": key })).await {
                Ok(true) => toast("Key saved", "info"),
                Ok(false) => toast("The system keyring is not available, so the key is kept until NoteDeck closes.", "info"),
                Err(e) => toast_err(e),
            }
            refresh(ai, true).await;
        });
    };
    let remove = move |_| {
        spawn(async move {
            if let Err(e) = invoke_unit("ai_remove_key", &json!({})).await {
                toast_err(e);
            }
            refresh(ai, true).await;
        });
    };
    view! {
        <SetRow label="API key" hint="Needed for Anthropic; many local servers need none. It is only ever sent to the address it was saved for.">
            <input type="password" class="ai-input" aria-label="API key" autocomplete="off" spellcheck="false"
                prop:value=move || typed.get() on:input=move |ev| typed.set(event_target_value(&ev))
                on:keydown=move |ev| if ev.key() == "Enter" { store_key() }/>
            <button class="btn small" disabled=move || typed.with(|t| t.trim().is_empty()) on:click=move |_| store_key()>"Save key"</button>
        </SetRow>
        <div class="ai-row">
            <span class="ai-hint" role="status">{state_text}</span>
            {move || ai.status.with(|s| s.has_key).then(|| view! { <button class="btn small" on:click=remove>"Remove key"</button> })}
        </div>
    }
}

const LEVELS: &[(&str, &str)] = &[("none", "No access"), ("read", "Read only"), ("write", "Read and write")];

/// The folders' AI access, the same setting as under AI access: shown here too, because that
/// page only lists it while outside clients are switched on.
#[component]
fn Folders() -> impl IntoView {
    let store = use_store();
    let roots = Memo::new(move |_| store.config.with(|c| c.roots.clone()));
    let level = move |id: u32| {
        store.config.with(|c| match c.mcp_access.iter().find(|a| a.root == id) {
            None => "none",
            Some(a) if a.write => "write",
            Some(_) => "read",
        })
    };
    let set = move |id: u32, v: &'static str| {
        let before = store.config.with_untracked(|c| c.mcp_access.clone());
        store.config.update(|c| {
            c.mcp_access.retain(|a| a.root != id);
            if v != "none" {
                c.mcp_access.push(McpAccess { root: id, write: v == "write" });
            }
        });
        spawn(async move {
            if let Err(e) = invoke_unit("set_mcp", &json!({ "access": { "root": id, "level": v } })).await {
                store.config.update(|c| c.mcp_access = before);
                toast(format!("Could not save the setting: {e}"), "error");
            }
        });
    };
    view! {
        <h4>"Folders that Ask my notes may search"</h4>
        <p class="set-intro">"This is the same access as under AI access, so outside AI clients get it too when you have switched them on. Read only is enough for the assistant."</p>
        <div class="set-list">
            {move || roots.get().into_iter().map(|r| {
                let id = r.id;
                view! {
                    <div class="set-item">
                        <div class="set-text"><span class="set-label">{r.name.clone()}</span></div>
                        {choice_seg(
                            format!("Access to {}", r.name),
                            LEVELS,
                            move || level(id).to_string(),
                            move |v| if level(id) != v { set(id, v) },
                        )}
                    </div>
                }
            }).collect_view()}
            {move || roots.with(Vec::is_empty).then(|| view! { <p class="set-empty">"No folder open."</p> })}
        </div>
    }
}
