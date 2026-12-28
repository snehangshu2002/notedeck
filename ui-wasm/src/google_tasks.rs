//! What the Tasks sync adds to the screens: its status line, the questions, sending tasks, the
//! tasks that are only in Google and the lists in Settings. Nothing of it shows, and nothing is
//! asked about syncing, until Google Tasks is connected.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use leptos::prelude::*;
use notedeck_types::daily::NoteRef;
use notedeck_types::google::{
    Answer, GoogleTask, GoogleTaskChange, Question, QuestionKind, SendResult, SendState, SyncStatus, TaskListInfo,
};
use notedeck_types::{Node, TaskRef};
use serde_json::json;

use crate::dialogs::{confirm_box, confirm_safe, context_menu, modal, prompt_try, toast_action, Btn, Choice, CtxItem, Field, ModalRow, ModalSpec};
use crate::settings::SetRow;
use crate::state::{use_store, Store};
use crate::tauri::{invoke, invoke_unit, listen, NoArgs};
use crate::util::{esc, sleep, spawn, storage_get, storage_set, timeout, toast, toast_err};

/// Set once the user has read what sending a task does.
const EXPLAINED: &str = "ndGoogleSendExplained";
/// The answer of a waiting task that has nothing more to say.
const NEXT_SYNC: &str = "It is sent at the next sync";

thread_local! {
    // Reference-counted signals: they outlive the page that first made them.
    static SYNC: ArcRwSignal<SyncStatus> = ArcRwSignal::new(SyncStatus::default());
    /// Goes up when something about Google changed.
    static REV: ArcRwSignal<u64> = ArcRwSignal::new(0);
    static PENDING: RefCell<Option<leptos::leptos_dom::helpers::TimeoutHandle>> = const { RefCell::new(None) };
    static LISTENING: Cell<bool> = const { Cell::new(false) };
    /// A send is under way.
    static SENDING: ArcRwSignal<bool> = ArcRwSignal::new(false);
}

pub fn rev() -> ArcRwSignal<u64> {
    REV.with(Clone::clone)
}

pub fn sending() -> ArcRwSignal<bool> {
    SENDING.with(Clone::clone)
}

fn sync_signal() -> ArcRwSignal<SyncStatus> {
    SYNC.with(Clone::clone)
}

/// Google Tasks is connected. Reactive.
pub fn tasks_on() -> bool {
    crate::google::status().with(|s| s.as_ref().and_then(|s| s.account.as_ref()).is_some_and(|a| a.granted.tasks))
}

fn tasks_on_now() -> bool {
    crate::google::status().with_untracked(|s| s.as_ref().and_then(|s| s.account.as_ref()).is_some_and(|a| a.granted.tasks))
}

fn calendar_on_now() -> bool {
    crate::google::status().with_untracked(|s| s.as_ref().and_then(|s| s.account.as_ref()).is_some_and(|a| a.granted.calendar))
}

pub async fn reload_sync() {
    if !tasks_on_now() && !calendar_on_now() {
        return;
    }
    if let Ok(s) = invoke::<_, SyncStatus>("google_sync_status", &NoArgs {}).await {
        let now = sync_signal();
        if now.with_untracked(|n| *n != s) {
            now.set(s);
        }
    }
}

/// Ask everything again and tell the pages.
pub async fn refresh() {
    crate::google::reload().await;
    reload_sync().await;
    rev().update(|r| *r += 1);
}

/// Keep the status current from now on. Several changes in a row are one refresh.
pub fn watch() {
    if !LISTENING.with(|l| l.replace(true)) {
        spawn(async {
            let _ = listen("google-changed", |_| {
                if let Some(h) = PENDING.with(|p| p.borrow_mut().take()) {
                    h.clear();
                }
                let h = timeout(250, || spawn(refresh()));
                PENDING.with(|p| *p.borrow_mut() = h);
            })
            .await;
        });
    }
    spawn(async {
        crate::google::reload().await;
        reload_sync().await;
    });
}

fn count(n: u32, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

fn ago(then: u64) -> String {
    let secs = ((js_sys::Date::now() / 1000.0) as u64).saturating_sub(then);
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} ago", count((secs / 86_400) as u32, "day", "days")),
    }
}

/// Of the waiting changes, those of events when Calendar is not allowed any more.
pub fn blocked_notice(n: u32) -> String {
    let what = count(n, "change of an event is", "changes of events are");
    format!("{what} not sent: NoteDeck may not use Google Calendar now. Sign in again and allow Calendar.")
}

/// Last sync, what waits, the questions and "Sync now". `calendar`: the page shows events, so
/// the line is about Google Calendar too, when that is connected.
#[component]
pub fn SyncLine(#[prop(default = false)] calendar: bool) -> impl IntoView {
    let status = sync_signal();
    let tick = RwSignal::new(0u32);
    spawn(async move {
        loop {
            sleep(30_000).await;
            if tick.try_update(|t| *t += 1).is_none() {
                break; // the line is gone
            }
        }
    });
    let store = use_store();
    let asking = RwSignal::new(false);
    let reconnect = Memo::new(move |_| {
        crate::google::status().with(|s| s.as_ref().and_then(|s| s.account.as_ref()).is_some_and(|a| a.needs_reconnect))
    });
    let sync_now = move |_| {
        asking.set(true);
        spawn(async move {
            match invoke::<_, SyncStatus>("google_sync_now", &NoArgs {}).await {
                Ok(s) => sync_signal().set(s),
                Err(e) => toast_err(e),
            }
            let _ = asking.try_set(false);
            refresh().await;
        });
    };
    let all = StoredValue::new(status);
    // Which parts the line speaks for.
    let tasks = Memo::new(move |_| tasks_on());
    let events = Memo::new(move |_| calendar && crate::calendar::calendar_on());
    // With both, the older of the two.
    let last = Memo::new(move |_| {
        let (tasks, events) = (tasks.get(), events.get());
        all.with_value(|s| {
            s.with(|s| match (tasks, events) {
                (true, true) => s.last_sync.zip(s.calendar_last_sync).map(|(a, b)| a.min(b)),
                (false, true) => s.calendar_last_sync,
                _ => s.last_sync,
            })
        })
    });
    let running = Memo::new(move |_| asking.get() || all.with_value(|s| s.with(|s| s.running)));
    // The counts are of both parts: a change of an event can wait while the Tasks page is shown.
    let waiting = Memo::new(move |_| if tasks.get() || events.get() { all.with_value(|s| s.with(|s| s.waiting)) } else { 0 });
    let questions = Memo::new(move |_| if tasks.get() || events.get() { all.with_value(|s| s.with(|s| s.questions)) } else { 0 });
    let blocked = Memo::new(move |_| all.with_value(|s| s.with(|s| s.calendar_blocked)));
    let errors = Memo::new(move |_| {
        let (tasks, events) = (tasks.get(), events.get());
        let (a, b) = all.with_value(|s| s.with(|s| (s.error.clone().filter(|_| tasks), s.calendar_error.clone().filter(|_| events))));
        let named = |part: &str, e: String| if tasks && events { format!("{part}: {e}") } else { e };
        [a.map(|e| named("Tasks", e)), b.map(|e| named("Calendar", e))].into_iter().flatten().collect::<Vec<_>>()
    });
    view! {
        <div class="g-line" id="google-line">
            <span class="g-mark" aria-hidden="true">"G"</span>
            <span role="status">{move || {
                tick.track();
                if running.get() {
                    "Syncing with Google\u{2026}".to_string()
                } else {
                    match last.get() {
                        Some(t) => format!("Last sync {}", ago(t)),
                        None => "Not synced with Google yet".to_string(),
                    }
                }
            }}</span>
            {move || (waiting.get() > 0).then(|| view! {
                <span class="g-waiting">{count(waiting.get(), "change waiting", "changes waiting")}</span>
            })}
            {move || (blocked.get() > 0).then(|| view! { <span class="g-error" role="alert">{blocked_notice(blocked.get())}</span> })}
            {move || (questions.get() > 0).then(|| view! {
                <button class="btn small g-questions" id="google-questions" on:click=move |_| spawn(answer_questions())>
                    {count(questions.get(), "question to answer", "questions to answer")}
                </button>
            })}
            <button class="btn small" id="google-sync-now" disabled=move || running.get() || reconnect.get() on:click=sync_now>"Sync now"</button>
            {move || reconnect.get().then(|| view! {
                <span class="g-error" role="alert">"Google needs you to sign in again."</span>
                <button class="btn small" on:click=move |_| store.open_settings_at("google")>"Open settings"</button>
            })}
            {move || (!reconnect.get()).then(|| errors.get()).map(|all| {
                all.into_iter().map(|e| view! { <span class="g-error" role="alert">{e}</span> }).collect_view()
            })}
        </div>
    }
}

// ------------------------------------------------------------------ questions

fn value_text(field: &str, value: &str) -> String {
    match (field, value) {
        ("done", "true") => "Done".into(),
        ("done", _) => "Not done".into(),
        ("due", "") => "No date".into(),
        _ => value.to_string(),
    }
}

fn two_values(left: &str, left_value: &str, right: &str, right_value: &str) -> String {
    let side = |label: &str, value: &str| format!("<span class=\"q-value\"><small>{}</small>{}</span>", esc(label), esc(value));
    format!("<span class=\"q-values\">{}{}</span>", side(left, left_value), side(right, right_value))
}

/// The dialog of one question, and the answer each button value stands for.
fn question_spec(q: &Question, at: usize, total: usize, note: Option<&str>) -> ModalSpec {
    let answer = |label: &str, value: &str| Btn::plain(label, value);
    let delete = Btn { label: "Delete in Google".into(), value: Some("delete".into()), danger: true, ..Default::default() };
    let unlink = answer("Stop syncing", "unlink");
    let mut buttons = vec![Btn { label: "Later".into(), start: true, ..Default::default() }];
    if total > at {
        buttons.push(answer("Skip", "skip"));
    }
    let mut body = String::new();
    let mut rows = Vec::new();
    match q.kind {
        QuestionKind::Conflict => {
            let what = match q.field.as_str() {
                "title" => "title",
                "due" => "due date",
                _ => "done mark",
            };
            // `root` is `None` for a task only in Google: the other side is the change made here.
            let (left, keep) = if q.path.is_empty() { ("Your change", "Use my change") } else { ("In your note", "Use note") };
            body.push_str(&format!("<span class=\"q-text\">The {what} changed in two places. Which one do you want to keep?</span>"));
            body.push_str(&two_values(left, &value_text(&q.field, &q.note_value), "In Google", &value_text(&q.field, &q.google_value)));
            if !q.detail.is_empty() {
                body.push_str(&format!("<span class=\"q-text\">{}</span>", esc(&q.detail)));
            }
            if q.can_use_note {
                buttons.push(answer(keep, "note"));
            }
            if q.can_use_google {
                buttons.push(answer("Use Google", "google"));
            }
        }
        QuestionKind::Gone => {
            body.push_str(
                "<span class=\"q-text\">The line of this task is no longer in your notes.</span>\
                 <span class=\"q-text\"><b>Delete in Google</b> removes the task from Google too.</span>\
                 <span class=\"q-text\"><b>Keep in Google</b> leaves the task in Google and stops syncing it.</span>",
            );
            buttons.push(answer("Keep in Google", "unlink"));
            buttons.push(delete);
        }
        QuestionKind::Duplicate => {
            body.push_str("<span class=\"q-text\">Two lines have the same ID, so this task is not synced until you choose.</span>");
            if q.choose_line {
                body.push_str("<span class=\"q-text\"><b>Keep this one</b> syncs that line with Google.</span>");
                rows = q
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| ModalRow {
                        label: l.text.clone(),
                        hint: format!("{}:{}", l.path, l.line),
                        actions: vec![answer("Keep this one", &format!("line:{i}"))],
                        dim: false,
                    })
                    .collect();
            } else {
                body.push_str("<span class=\"q-text\">Remove the ID from the line that should not have it.</span>");
            }
            body.push_str("<span class=\"q-text\"><b>Stop syncing</b> keeps your notes and the Google task, and copies no more changes.</span>");
            buttons.push(unlink);
        }
        QuestionKind::NotFound => {
            body.push_str(
                "<span class=\"q-text\">NoteDeck can\u{2019}t find the line that is linked to this task.</span>\
                 <span class=\"q-text\"><b>Stop syncing</b> forgets the link. The task stays in Google.</span>",
            );
            buttons.push(unlink);
        }
        QuestionKind::IdRemoved => {
            body.push_str("<span class=\"q-text\">The ID was taken off the line of this task, but the line is still in your note. This happens when the notes are shared and someone stops syncing the task.</span>");
            if q.choose_line {
                body.push_str("<span class=\"q-text\"><b>Link this line again</b> puts the ID back and keeps the line and the Google task the same.</span>");
                rows = q
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| ModalRow {
                        label: l.text.clone(),
                        hint: format!("{}:{}", l.path, l.line),
                        actions: vec![answer("Link this line again", &format!("line:{i}"))],
                        dim: false,
                    })
                    .collect();
            }
            body.push_str("<span class=\"q-text\"><b>Stop syncing</b> keeps your note and the Google task, and copies no more changes.</span>");
            buttons.push(unlink);
        }
        QuestionKind::DeleteChanged => {
            body.push_str("<span class=\"q-text\">You chose to delete this task, but it changed in Google since then.</span>");
            body.push_str(&two_values("When you chose", &q.note_value, "In Google now", &q.google_value));
            body.push_str(
                "<span class=\"q-text\"><b>Delete in Google</b> deletes it anyway.</span>\
                 <span class=\"q-text\"><b>Keep it</b> leaves the changed task in Google.</span>",
            );
            buttons.push(answer("Keep it", "google"));
            buttons.push(delete);
        }
        QuestionKind::EventConflict => {
            body.push_str("<span class=\"q-text\">This event changed both here and in Google Calendar. Which do you want to keep?</span>");
            for d in &q.fields {
                body.push_str(&format!("<span class=\"q-field\">{}</span>", esc(&d.field)));
                body.push_str(&two_values("Your change", &d.mine, "In Google", &d.google));
            }
            buttons.push(answer("Use Google", "google"));
            buttons.push(answer("Use my change", "note"));
        }
        QuestionKind::EventDeleted => {
            body.push_str(if q.can_create_again {
                "<span class=\"q-text\">This event was deleted in Google Calendar, and you have a change of it that was not sent.</span>"
            } else {
                "<span class=\"q-text\">Google Calendar no longer has this as it was, and you have a change of it that was not sent.</span>"
            });
            body.push_str("<span class=\"q-text\"><b>Let go</b> drops your change.</span>");
            buttons.push(answer("Let go of the change", "letgo"));
            if q.can_create_again {
                body.push_str("<span class=\"q-text\"><b>Create it again</b> makes a new event, without guests or a video link.</span>");
                buttons.push(answer("Create it again", "again"));
            }
        }
        QuestionKind::EventGuests => {
            body.push_str(
                "<span class=\"q-text\">This event has guests you were not asked about. Email the guests about this change?</span>",
            );
            buttons.push(answer("Drop change", "letgo"));
            buttons.push(answer("Don\u{2019}t email", "quiet"));
            buttons.push(answer("Email guests", "email"));
        }
        QuestionKind::EventDeleteChanged => {
            body.push_str("<span class=\"q-text\">You chose to delete this event, but it changed in Google since then.</span>");
            body.push_str("<span class=\"q-text\">The title and time above are what Google has now.</span>");
            buttons.push(answer("Keep it", "google"));
            buttons.push(delete);
        }
        QuestionKind::EventRepeatChanged => {
            buttons.push(answer("Drop change", "letgo"));
            // A change of a whole series can still be made to the series as it is now.
            if q.can_use_note {
                if q.field == "delete" {
                    buttons.push(Btn { label: "Delete it".into(), value: Some("note".into()), danger: true, ..Default::default() });
                } else {
                    buttons.push(answer("Apply to the series", "note"));
                }
            }
        }
        QuestionKind::EventFailed => {
            buttons.push(answer("Let go of the change", "letgo"));
            buttons.push(answer("Try again", "retry"));
        }
    }
    let event = q.id < 0;
    if event && !q.detail.is_empty() {
        body.push_str(&format!("<span class=\"q-text\">{}</span>", esc(&q.detail)));
    }
    let title = if q.title.is_empty() { "(task without a title)" } else { &q.title };
    let mut message = String::new();
    if let Some(n) = note {
        message.push_str(&format!("<span class=\"q-note\" role=\"alert\">{}</span>", esc(n)));
    }
    message.push_str(&format!("<span class=\"q-title\">{}</span>", esc(title)));
    if !q.path.is_empty() {
        message.push_str(&format!("<span class=\"q-place\">{}</span>", esc(&q.path)));
    }
    message.push_str(&body);

    let head = if total > 1 { format!("Google question {at} of {total}") } else { "Google question".to_string() };
    let mut spec = ModalSpec::new(&head);
    spec.message = message;
    spec.buttons = buttons;
    spec.rows = rows;
    spec
}

fn answer_of(q: &Question, button: &str) -> Option<Answer> {
    match button {
        "note" => Some(Answer::UseNote),
        "google" => Some(Answer::UseGoogle),
        "delete" => Some(Answer::DeleteInGoogle),
        "unlink" => Some(Answer::Unlink),
        "letgo" => Some(Answer::LetGo),
        "again" => Some(Answer::CreateAgain),
        "quiet" => Some(Answer::Email(false)),
        "email" => Some(Answer::Email(true)),
        "retry" => Some(Answer::Retry),
        other => {
            let line = q.lines.get(other.strip_prefix("line:")?.parse::<usize>().ok()?)?;
            Some(Answer::Line { root: line.root, path: line.path.clone(), line: line.line })
        }
    }
}

/// Ask the open questions one after another. Closing a dialog leaves the rest for later.
pub async fn answer_questions() {
    let mut skipped = HashSet::new();
    // Why the same question is shown again.
    let mut note: Option<String> = None;
    loop {
        let list = match invoke::<_, Vec<Question>>("google_questions", &NoArgs {}).await {
            Ok(l) => l,
            Err(e) => {
                toast_err(e);
                break;
            }
        };
        let total = list.len();
        let Some(q) = list.iter().find(|q| !skipped.contains(&q.id)).cloned() else { break };
        let Some(result) = modal(question_spec(&q, (skipped.len() + 1).min(total), total, note.take().as_deref())).await else { break };
        if result.button == "skip" {
            skipped.insert(q.id);
            continue;
        }
        let Some(answer) = answer_of(&q, &result.button) else { break };
        let args = json!({ "id": q.id, "revision": q.revision, "answer": answer });
        if let Err(e) = invoke_unit("google_answer", &args).await {
            let now = invoke::<_, Vec<Question>>("google_questions", &NoArgs {}).await.unwrap_or_default();
            match now.iter().find(|n| n.id == q.id) {
                Some(n) if n.revision == q.revision => note = Some(e),
                Some(_) => note = Some("This changed since you looked at it. Here it is again.".into()),
                None => toast("That question is settled already.", "info"),
            }
        }
    }
    refresh().await;
}

// ------------------------------------------------------------------ sending

/// The list that sent tasks go to, asked for when there is none yet.
async fn have_target() -> bool {
    let lists = match invoke::<_, Vec<TaskListInfo>>("google_lists", &NoArgs {}).await {
        Ok(l) => l,
        Err(e) => {
            toast_err(e);
            return false;
        }
    };
    if lists.iter().any(|l| l.target) {
        return true;
    }
    let Some(first) = lists.first() else {
        toast_err("Your Google account has no task list. Make one in Google Tasks first.");
        return false;
    };
    let mut spec = ModalSpec::new("Which Google list?");
    spec.message = "Tasks you send to Google go into this list. You can change it in Settings.".into();
    spec.fields = vec![Field::select("list", "Google list", &first.id, lists.iter().map(|l| (l.id.clone(), l.title.clone())).collect())];
    spec.buttons = vec![Btn::cancel(), Btn::primary("Continue", "ok")];
    let Some(chosen) = modal(spec).await else { return false };
    let shown: Vec<&String> = lists.iter().filter(|l| l.shown).map(|l| &l.id).collect();
    match invoke_unit("google_set_lists", &json!({ "target": chosen.text("list"), "shown": shown })).await {
        Ok(()) => true,
        Err(e) => {
            toast_err(e);
            false
        }
    }
}

/// Send tasks to Google; `labels` are their texts, in the same order. Says whether it was
/// done, so that a selection stays when it was not.
pub async fn send(tasks: Vec<TaskRef>, labels: Vec<String>) -> bool {
    let busy = sending();
    if tasks.is_empty() || busy.get_untracked() {
        return false;
    }
    // Before anything is waited for: a second click must find it set.
    busy.set(true);
    let got = try_send(&tasks).await;
    busy.set(false);
    let Some(got) = got else { return false };
    spawn(refresh());
    match got {
        // Not waited for: the page can drop its selection while the results are read.
        Ok(results) => {
            spawn(async move { report(&results, &labels).await });
            true
        }
        Err(e) => {
            toast_err(e);
            false
        }
    }
}

/// `None`: the user stopped before anything was asked for.
async fn try_send(tasks: &[TaskRef]) -> Option<Result<Vec<SendResult>, String>> {
    if storage_get(EXPLAINED).is_none() {
        let ok = confirm_box(
            "Send to Google",
            "Google Tasks keeps only a date, no time. A short ID, such as ^gt-ab12cd, is added to the end of the line in your note.",
            "Send",
            false,
        )
        .await;
        if !ok {
            return None;
        }
        storage_set(EXPLAINED, "1");
    }
    if !have_target().await {
        return None;
    }
    Some(invoke::<_, Vec<SendResult>>("google_send_tasks", &json!({ "tasks": tasks })).await)
}

/// The start of a long task text, enough to know which one it is.
fn short(text: &str) -> String {
    match text.char_indices().nth(90) {
        Some((i, _)) => format!("{}\u{2026}", &text[..i]),
        None => text.to_string(),
    }
}

async fn report(results: &[SendResult], labels: &[String]) {
    let of = |state| results.iter().filter(|r| r.state == state).count() as u32;
    let (sent, waiting, failed) = (of(SendState::Sent), of(SendState::Waiting), of(SendState::Failed));
    let mut summary = Vec::new();
    if sent > 0 {
        summary.push(format!("{} sent to Google.", count(sent, "task", "tasks")));
    }
    if waiting > 0 {
        summary.push(format!("{} sent at the next sync.", count(waiting, "task is", "tasks are")));
    }
    let explained = |r: &SendResult| r.state == SendState::Waiting && r.message.as_deref().is_some_and(|m| m != NEXT_SYNC);
    if failed == 0 && !results.iter().any(explained) {
        toast(summary.join(" "), "info");
        return;
    }
    if failed > 0 {
        summary.push(format!("{} not sent.", count(failed, "task was", "tasks were")));
    }
    let mut spec = ModalSpec::new(if failed > 0 { "Some tasks were not sent" } else { "Some tasks are waiting" });
    spec.message = esc(&summary.join(" "));
    spec.rows = results
        .iter()
        .zip(labels)
        .filter(|(r, _)| r.state == SendState::Failed || explained(r))
        .map(|(r, label)| ModalRow { label: short(label), hint: r.message.clone().unwrap_or_default(), actions: Vec::new(), dim: false })
        .collect();
    spec.buttons = vec![Btn::primary("OK", "ok")];
    modal(spec).await;
}

pub async fn stop_syncing(task: TaskRef) {
    let ok = confirm_box(
        "Stop syncing this task?",
        "The task stays in Google, and the text stays in your note. Changes are no longer copied between them, \
         so NoteDeck lists them as two tasks. \
         An ID that NoteDeck added to the line is removed.",
        "Stop syncing",
        false,
    )
    .await;
    if !ok {
        return;
    }
    if let Err(e) = invoke_unit("google_unlink", &json!({ "task": task })).await {
        toast_err(e);
    }
    refresh().await;
}

// ------------------------------------------------------------------ tasks only in Google

async fn edit(id: &str, change: GoogleTaskChange) -> bool {
    let done = invoke_unit("google_task_edit", &json!({ "id": id, "change": change })).await;
    let ok = done.is_ok();
    if let Err(e) = done {
        toast_err(e);
    }
    refresh().await;
    ok
}

/// Tick or untick from its checkbox.
pub fn tick(id: String, input: web_sys::HtmlInputElement) {
    let on = input.checked();
    spawn(async move {
        // The row may stay as it is, so the box is put back by hand.
        if !edit(&id, GoogleTaskChange::Checked(on)).await {
            input.set_checked(!on);
        }
    });
}

pub fn change_date(t: GoogleTask) {
    spawn(async move {
        let mut field = Field::text("v", "Due date", t.due.as_deref().unwrap_or(""));
        field.placeholder = "YYYY-MM-DD".into();
        field.hint = "Leave empty to remove the date.".into();
        let (id, due) = (t.id.clone(), t.due.clone());
        prompt_try::<(), _>("Change the due date", field, "Save", move |text| {
            let (id, due) = (id.clone(), due.clone());
            async move {
                let new = (!text.is_empty()).then_some(text);
                if new == due {
                    return Ok(());
                }
                let done = invoke_unit("google_task_edit", &json!({ "id": id, "change": GoogleTaskChange::Due(new) })).await;
                refresh().await;
                done
            }
        })
        .await;
    });
}

fn delete(t: GoogleTask) {
    spawn(async move {
        let ask = format!("\u{201c}{}\u{201d} is deleted from Google Tasks. NoteDeck can\u{2019}t bring it back.", t.title);
        if confirm_safe("Delete in Google?", &ask, "Delete in Google").await {
            edit(&t.id, GoogleTaskChange::Delete).await;
        }
    });
}

fn markdown_files(nodes: &[Node], out: &mut Vec<String>) {
    for n in nodes {
        match n.children.as_deref() {
            Some(c) => markdown_files(c, out),
            None if n.kind == "markdown" => out.push(n.path.clone()),
            None => {}
        }
    }
}

/// Let the user pick a Markdown note of a local library.
async fn pick_note(store: Store) -> Option<(u32, String)> {
    let mut choices = Vec::new();
    for root in store.config.get_untracked().roots.iter().filter(|r| !r.is_ssh()) {
        let mut paths = Vec::new();
        store.trees.with_untracked(|t| markdown_files(t.get(&root.id).map(Vec::as_slice).unwrap_or_default(), &mut paths));
        choices.extend(paths.into_iter().map(|p| Choice { value: format!("{}:{p}", root.id), label: p, hint: root.name.clone() }));
    }
    if choices.is_empty() {
        toast_err("There is no Markdown note yet. Make one first.");
        return None;
    }
    let mut spec = ModalSpec::new("Add to which note?");
    spec.choices = choices;
    spec.choice_icon = "note";
    spec.filter = Some("Find a note");
    spec.buttons = vec![Btn::cancel()];
    let picked = modal(spec).await?.button;
    let (root, path) = picked.split_once(':')?;
    Some((root.parse().ok()?, path.to_string()))
}

/// Write the task into today's daily note, or into a note the user picks.
fn add_to_note(store: Store, id: String, pick: bool) {
    spawn(async move {
        let mut note = None;
        if pick {
            note = pick_note(store).await;
            if note.is_none() {
                return;
            }
        }
        loop {
            let got = invoke::<_, NoteRef>("google_add_to_note", &json!({ "id": id, "note": note })).await;
            refresh().await;
            match got {
                Ok(n) => {
                    let text = format!("Added to {}", n.path);
                    toast_action(text, "Open note", move || store.open_note(n.root, n.path.clone()));
                }
                // No daily notes library, for one: any other note will do.
                Err(e) if note.is_none() => {
                    let mut spec = ModalSpec::new("Not added to today\u{2019}s note");
                    spec.message = esc(&e);
                    spec.buttons = vec![Btn::cancel(), Btn::primary("Choose a note\u{2026}", "pick")];
                    if modal(spec).await.is_some() {
                        note = pick_note(store).await;
                        if note.is_some() {
                            continue;
                        }
                    }
                }
                Err(e) => toast_err(e),
            }
            break;
        }
    });
}

/// The actions of a task that is only in Google, at the pointer or below the button.
pub fn task_menu(store: Store, t: GoogleTask, ev: &web_sys::MouseEvent) {
    ev.prevent_default();
    let (mut x, mut y) = (f64::from(ev.client_x()), f64::from(ev.client_y()));
    // A key press has no place of its own.
    if x == 0.0 && y == 0.0 {
        if let Some(el) = crate::dialogs::focused() {
            let r = el.get_bounding_client_rect();
            (x, y) = (r.left(), r.bottom());
        }
    }
    let (date, today, other, gone) = (t.clone(), t.id.clone(), t.id.clone(), t);
    context_menu(
        x,
        y,
        vec![
            CtxItem::new("Add to today\u{2019}s note", "note", move || add_to_note(store, today.clone(), false)),
            CtxItem::new("Add to another note\u{2026}", "file", move || add_to_note(store, other.clone(), true)),
            CtxItem::new("Change date\u{2026}", "calendar", move || change_date(date.clone())),
            CtxItem::sep(),
            CtxItem::new("Delete in Google\u{2026}", "trash", move || delete(gone.clone())).danger(),
        ],
    );
}

pub fn add_to_today(store: Store, id: String) {
    add_to_note(store, id, false);
}

// ------------------------------------------------------------------ Settings

/// Settings > Google, once Tasks is allowed: the lists and the state of the sync.
#[component]
pub fn TasksSettings() -> impl IntoView {
    watch();
    let lists = RwSignal::new(None::<Result<Vec<TaskListInfo>, String>>);
    let rev = rev();
    Effect::new(move |_| {
        rev.track();
        spawn(async move {
            let got = invoke::<_, Vec<TaskListInfo>>("google_lists", &NoArgs {}).await;
            if lists.try_with_untracked(|l| l.as_ref() != Some(&got)) == Some(true) {
                lists.set(Some(got));
            }
        });
    });
    // Both choices are stored together, so both are always sent.
    let save = move |change: &dyn Fn(&mut Vec<TaskListInfo>)| {
        let Some(Ok(mut now)) = lists.get_untracked() else { return };
        change(&mut now);
        let target = now.iter().find(|l| l.target).map(|l| l.id.clone());
        let shown: Vec<String> = now.iter().filter(|l| l.shown).map(|l| l.id.clone()).collect();
        lists.set(Some(Ok(now)));
        spawn(async move {
            if let Err(e) = invoke_unit("google_set_lists", &json!({ "target": target, "shown": shown })).await {
                toast_err(e);
            }
            refresh().await;
        });
    };
    view! {
        <h4>"Tasks"</h4>
        {move || match lists.get() {
            None => view! { <p class="muted">"Loading your Google lists\u{2026}"</p> }.into_any(),
            Some(Err(e)) => view! {
                <p class="google-notice error" role="alert">{format!("Your Google lists could not be read. {e}")}</p>
                <button class="btn small" on:click=move |_| spawn(refresh())>"Try again"</button>
            }.into_any(),
            Some(Ok(all)) => {
                let none = !all.iter().any(|l| l.target);
                let options = all
                    .iter()
                    .map(|l| view! { <option value=l.id.clone() selected=l.target>{l.title.clone()}</option> })
                    .collect_view();
                view! {
                    <SetRow label="Send tasks to" hint="The Google list that gets the tasks you send.">
                        <select id="google-target" aria-label="Send tasks to" on:change=move |ev| {
                            let id = event_target_value(&ev);
                            save(&|l| l.iter_mut().for_each(|l| l.target = l.id == id));
                        }>
                            {none.then(|| view! { <option value="" selected=true disabled=true>"Choose a list"</option> })}
                            {options}
                        </select>
                    </SetRow>
                    <div class="g-lists" role="group" aria-label="Lists shown in NoteDeck">
                        <span class="set-label">"Show these lists in NoteDeck"</span>
                        {all.into_iter().map(|l| {
                            let id = l.id.clone();
                            view! {
                                <label><input type="checkbox" checked=l.shown on:change=move |ev| {
                                    let on = event_target_checked(&ev);
                                    save(&|all| all.iter_mut().filter(|l| l.id == id).for_each(|l| l.shown = on));
                                }/><span>{l.title}</span></label>
                            }
                        }).collect_view()}
                    </div>
                }.into_any()
            }
        }}
    }
}
