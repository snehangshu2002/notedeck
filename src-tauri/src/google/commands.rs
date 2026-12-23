//! The commands of the Tasks sync, and how the running app drives it.

use notedeck_types::daily::NoteRef;
use notedeck_types::google::{
    Answer, GoogleTask, GoogleTaskChange, GoogleTaskList, Question, SendResult, SendState, SyncStatus, TaskListInfo,
};
use notedeck_types::{TaskFilter, TaskItem, TaskRef};
use tauri::{AppHandle, Manager};

use super::calendar_sync::Gate;
use super::calendar_view::local_offset;
use super::engine::Engine;
use super::store::Store;
use super::tasks_ops;
use super::tasks_sync::{Env, Round};
use super::{Google, Managed};
use crate::state::AppState;
use crate::{db, desktop, unsaved};

type R<T> = Result<T, String>;

fn with_env<T>(app: &AppHandle, google: &Google, work: impl FnOnce(&Env) -> T) -> T {
    let state = app.state::<AppState>();
    let engine = app.state::<Engine>();
    let indexed = |root| engine.is_indexed(root);
    let busy = |file: &std::path::Path| unsaved::paths(app).contains(file);
    let told = |keeper: &crate::history::Keeper| crate::commands::tell_history(app, keeper);
    work(&Env {
        google,
        state: &state,
        indexed: &indexed,
        busy: &busy,
        told: &told,
        #[cfg(test)]
        hook: &|_| false,
    })
}

fn round<'a>(env: &'a Env<'a>) -> R<Round<'a>> {
    Round::new(env).map_err(|e| e.to_string())?.ok_or_else(|| "Sign in to Google and allow Tasks first".to_string())
}

/// Sync now, if this is the NoteDeck that does that.
fn sync(app: &AppHandle, env: &Env) {
    if desktop::holds_app_lock(app) {
        // What went wrong is in the status.
        let _ = app.state::<Engine>().sync(env);
    } else {
        env.google.notify();
    }
}

/// One turn of the calendar's own thread.
pub(super) fn calendar_step(engine: &Engine, google: &Google, holds: &dyn Fn() -> bool) {
    if engine.wait_calendar(|| google.has_data(), holds) {
        if let Err(e) = engine.sync_calendar(google, false) {
            eprintln!("google calendar: {e}");
        }
    }
}

/// Run the sync in the background. Called once from `setup`.
///
/// What is asked of the calendar alone (a month that was opened, a change to send) has its own
/// thread, so that it does not wait behind a round of Tasks that Google asks to slow down.
pub fn start(app: AppHandle) {
    let Ok(google) = app.state::<Managed>().get() else { return };
    app.state::<Engine>().start_plan(db::now() as u64);
    let (handle, calendar) = (app.clone(), google.clone());
    std::thread::spawn(move || loop {
        let engine = handle.state::<Engine>();
        calendar_step(&engine, &calendar, &|| desktop::holds_app_lock(&handle));
    });
    std::thread::spawn(move || loop {
        let engine = app.state::<Engine>();
        // A library folder that was missing at start and is there now.
        for root in engine.take_returned(&app.state::<AppState>()) {
            crate::commands::activate_root(&app, &root);
        }
        if engine.wait(&app.state::<AppState>(), || db::now() as u64, || google.has_data(), || desktop::holds_app_lock(&app)) {
            with_env(&app, &google, |env| {
                if let Err(e) = engine.sync_all(env) {
                    eprintln!("google sync: {e}");
                }
            });
        }
    });
}

/// Whether somebody is connected, or was. One look at the disk.
pub fn has_account(app: &AppHandle) -> bool {
    app.state::<Managed>().get().is_ok_and(|g| g.has_data())
}

/// Mark the linked tasks of a list. For someone who never connected this is one file check.
pub fn mark_linked<'a>(app: &AppHandle, items: impl Iterator<Item = &'a mut TaskItem>) {
    let Ok(google) = app.state::<Managed>().get() else { return };
    let Ok(Some(account)) = google.account() else { return };
    let Ok(Some(store)) = Store::existing(google.dir()) else { return };
    if let Err(e) = tasks_ops::mark_linked(&store, &account.sub, &app.state::<AppState>().roots(), items) {
        eprintln!("google: {e}");
    }
}

/// Run `work` off the main thread.
async fn blocking<T: Send + 'static>(app: AppHandle, work: impl FnOnce(&AppHandle, &Google) -> R<T> + Send + 'static) -> R<T> {
    let google = app.state::<Managed>().get()?;
    tauri::async_runtime::spawn_blocking(move || work(&app, &google)).await.map_err(|e| e.to_string())?
}

/// The stored data and whose it is, for reading only. `None` while nobody is connected.
fn stored(google: &Google) -> R<Option<(Store, String)>> {
    let Some(account) = google.account().map_err(|e| e.to_string())? else { return Ok(None) };
    Ok(Store::existing(google.dir())?.map(|s| (s, account.sub)))
}

#[tauri::command]
pub async fn google_sync_status(app: AppHandle) -> R<SyncStatus> {
    blocking(app, |app, g| Ok(app.state::<Engine>().status(g, &app.state::<AppState>()))).await
}

#[tauri::command]
pub async fn google_sync_now(app: AppHandle) -> R<SyncStatus> {
    blocking(app, |app, g| {
        if !desktop::holds_app_lock(app) {
            return Err("Another NoteDeck that is running does the syncing".into());
        }
        // Asked by hand: the list of calendars is read again too.
        if let Ok(Some(gate)) = Gate::new(g) {
            let _ = gate.local(|s| s.set_value(&gate.sub, "cal-list-at", Some("0")));
        }
        // "Sync now" is for both parts.
        with_env(app, g, |env| {
            let _ = app.state::<Engine>().sync_all(env);
        });
        Ok(app.state::<Engine>().status(g, &app.state::<AppState>()))
    })
    .await
}

#[tauri::command]
pub async fn google_lists(app: AppHandle) -> R<Vec<TaskListInfo>> {
    // No turn: it must not wait for a running round.
    blocking(app, |app, g| with_env(app, g, |env| round(env)?.lists())).await
}

#[tauri::command]
pub async fn google_set_lists(app: AppHandle, target: Option<String>, shown: Vec<String>) -> R<()> {
    blocking(app, move |app, g| {
        with_env(app, g, |env| {
            round(env)?.set_lists(target, &shown)?;
            app.state::<Engine>().request();
            env.google.notify();
            Ok(())
        })
    })
    .await
}

/// Link tasks to Google and send them. One result for each, in order.
#[tauri::command]
pub async fn google_send_tasks(app: AppHandle, tasks: Vec<TaskRef>) -> R<Vec<SendResult>> {
    blocking(app, move |app, g| {
        with_env(app, g, |env| {
            let engine = app.state::<Engine>();
            let made = engine.exclusive(|| {
                let round = round(env)?;
                let made = round.prepare_send_all(&tasks);
                engine.watch(&round);
                Ok::<_, String>(made)
            })?;
            sync(app, env);
            let (store, sub) = stored(g)?.ok_or("Google was disconnected meanwhile")?;
            let failed = store.value(&sub, "last-error")?;
            made.into_iter()
                .map(|made| {
                    Ok(match made {
                        Err(e) => SendResult { state: SendState::Failed, message: Some(e) },
                        Ok(n) => match store.link(&sub, n)? {
                            Some(l) if !l.task_id.is_empty() => SendResult { state: SendState::Sent, message: None },
                            Some(l) => {
                                let problem = Some(l.problem).filter(|p| !p.is_empty()).or_else(|| failed.clone());
                                SendResult { state: SendState::Waiting, message: problem.or_else(|| Some("It is sent at the next sync".into())) }
                            }
                            None => SendResult { state: SendState::Failed, message: Some("The line changed meanwhile".into()) },
                        },
                    })
                })
                .collect()
        })
    })
    .await
}

#[tauri::command]
pub async fn google_unlink(app: AppHandle, task: TaskRef) -> R<()> {
    blocking(app, move |app, g| {
        with_env(app, g, |env| {
            app.state::<Engine>().exclusive(|| round(env)?.unlink(&task))?;
            env.google.notify();
            Ok(())
        })
    })
    .await
}

#[tauri::command]
pub async fn google_only_tasks(app: AppHandle, filter: TaskFilter) -> R<GoogleTaskList> {
    blocking(app, move |_, g| match stored(g)? {
        Some((store, sub)) => tasks_ops::google_only(&store, &sub, &filter),
        None => Ok(GoogleTaskList::default()),
    })
    .await
}

/// Google-only tasks with a due date in the range the calendar shows.
#[tauri::command]
pub async fn google_calendar_tasks(app: AppHandle, from: String, to: String) -> R<Vec<GoogleTask>> {
    blocking(app, move |_, g| match stored(g)? {
        Some((store, sub)) => tasks_ops::google_between(&store, &sub, &from, &to),
        None => Ok(Vec::new()),
    })
    .await
}

#[tauri::command]
pub async fn google_task_edit(app: AppHandle, id: String, change: GoogleTaskChange) -> R<()> {
    blocking(app, move |app, g| {
        with_env(app, g, |env| {
            round(env)?.edit_google(&id, &change)?;
            env.google.notify();
            app.state::<Engine>().request();
            Ok(())
        })
    })
    .await
}

#[tauri::command]
pub async fn google_add_to_note(app: AppHandle, id: String, note: Option<(u32, String)>) -> R<NoteRef> {
    blocking(app, move |app, g| {
        with_env(app, g, |env| {
            let engine = app.state::<Engine>();
            let done = engine.exclusive(|| {
                let round = round(env)?;
                let done = round.add_to_note(&id, note);
                engine.watch(&round);
                done
            })?;
            env.google.notify();
            engine.request();
            Ok(done)
        })
    })
    .await
}

#[tauri::command]
pub async fn google_questions(app: AppHandle) -> R<Vec<Question>> {
    blocking(app, |app, g| {
        let Some((store, sub)) = stored(g)? else { return Ok(Vec::new()) };
        // The same conditions as the count in the status.
        let tasks = g.account().map_err(|e| e.to_string())?.is_some_and(|a| super::oauth::granted(&a.scope).tasks);
        let mut all = if tasks { tasks_ops::questions(&store, &sub, &app.state::<AppState>().roots())? } else { Vec::new() };
        if let Some(gate) = Gate::new(g).map_err(|e| e.to_string())? {
            all.extend(gate.event_questions(&local_offset)?);
        }
        Ok(all)
    })
    .await
}

/// `revision` is the question's, as shown. The answer is stored and the next round, asked for
/// at once, carries it out: nothing waits for Google here.
#[tauri::command]
pub async fn google_answer(app: AppHandle, id: i64, revision: String, answer: Answer) -> R<()> {
    blocking(app, move |app, g| {
        // An event's question (their numbers are negative).
        if id < 0 {
            let gate = Gate::new(g).map_err(|e| e.to_string())?.ok_or("Google Calendar is not connected")?;
            gate.answer_event(id, &revision, &answer)?;
            app.state::<Engine>().request_calendar();
            g.notify();
            return Ok(());
        }
        with_env(app, g, |env| {
            round(env)?.answer(id, &revision, &answer)?;
            app.state::<Engine>().request();
            env.google.notify();
            Ok(())
        })
    })
    .await
}
