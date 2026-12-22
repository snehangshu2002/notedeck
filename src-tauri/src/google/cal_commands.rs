//! The commands of the Calendar pages. None of them waits for Google (but the form of a whole
//! series): what is missing is fetched, and a change is sent, in the background, and
//! `google-changed` says when to ask again.

use notedeck_types::calendar::{CalendarInfoList, EventDetail, EventDraft, EventList, EventSave, EventScope};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use super::calendar_sync::{base_window, covers, month_window, Gate, EXTRA_WINDOWS};
use super::calendar_view::{self, local_offset, wall};
use super::engine::Engine;
use super::store::Store;
use super::{Google, Managed};
use crate::desktop;

type R<T> = Result<T, String>;

/// Run `work` off the main thread with the account's calendar data; `None` while Google
/// Calendar is not connected.
async fn with_calendar<T: Send + 'static>(
    app: AppHandle,
    work: impl FnOnce(&AppHandle, &Gate, &Store) -> R<T> + Send + 'static,
) -> R<Option<T>> {
    let google = app.state::<Managed>().get()?;
    tauri::async_runtime::spawn_blocking(move || connected(&app, &google, work)).await.map_err(|e| e.to_string())?
}

fn connected<T>(app: &AppHandle, google: &Google, work: impl FnOnce(&AppHandle, &Gate, &Store) -> R<T>) -> R<Option<T>> {
    let Some(gate) = Gate::new(google).map_err(|e| e.to_string())? else { return Ok(None) };
    let Some(store) = Store::existing(google.dir())? else { return Ok(None) };
    work(app, &gate, &store).map(Some)
}

/// Something can still arrive: this NoteDeck syncs, and the sign-in works.
fn can_fetch(app: &AppHandle, gate: &Gate) -> bool {
    gate.online && desktop::holds_app_lock(app)
}

#[tauri::command]
pub async fn google_calendars(app: AppHandle) -> R<CalendarInfoList> {
    let got = with_calendar(app, |app, gate, store| {
        let listed = store.value(&gate.sub, "cal-list-at")?.is_some();
        let loading = !listed && can_fetch(app, gate) && store.value(&gate.sub, "cal-error")?.is_none();
        if loading {
            app.state::<Engine>().request_calendar();
        }
        Ok(CalendarInfoList { calendars: calendar_view::calendar_list(store, &gate.sub)?, loading })
    })
    .await?;
    Ok(got.unwrap_or_default())
}

#[tauri::command]
pub async fn google_set_calendars(app: AppHandle, shown: Vec<String>) -> R<()> {
    with_calendar(app, move |app, gate, _| {
        gate.local(|s| s.choose_calendars(&gate.sub, &shown)).map_err(|e| e.to_string())?;
        app.state::<Engine>().request_calendar();
        gate.google.notify();
        Ok(())
    })
    .await?;
    Ok(())
}

/// The events on the local days `from..=to`. `opened`: the user has just turned to these days,
/// so what is missing of them is asked for now.
#[tauri::command]
pub async fn google_events(app: AppHandle, from: String, to: String, opened: bool) -> R<EventList> {
    let got = with_calendar(app, move |app, gate, store| {
        let events = calendar_view::between(store, &gate.sub, &from, &to, &local_offset)?;
        let listed = store.value(&gate.sub, "cal-list-at")?.is_some();
        let mut covered = listed;
        for c in store.calendars(&gate.sub)?.into_iter().filter(|c| c.shown && c.error.is_empty()) {
            let windows = store.windows(&gate.sub, &c.id)?;
            covered &= covers(windows.iter().map(|w| (w.from.as_str(), w.to.as_str())), &from, &to);
        }
        let engine = app.state::<Engine>();
        if opened {
            let today = wall(gate.google.now() as i64, &local_offset).0;
            let base = base_window(&today);
            if from < base.0 || to >= base.1 {
                let (start, end) = month_window(&from, &to);
                gate.local(|s| s.use_extra_window(&gate.sub, (&start, &end), EXTRA_WINDOWS)).map_err(|e| e.to_string())?;
            }
            if !covered {
                engine.request_calendar();
            }
        }
        let loading = !covered && can_fetch(app, gate) && (opened || store.value(&gate.sub, "cal-error")?.is_none());
        Ok(EventList { events, loading, missing: !covered })
    })
    .await?;
    Ok(got.unwrap_or_default())
}

#[tauri::command]
pub async fn google_event(app: AppHandle, calendar: String, id: String) -> R<EventDetail> {
    let got = with_calendar(app, move |_, gate, store| calendar_view::detail(store, &gate.sub, &calendar, &id, &local_offset)).await?;
    got.flatten().ok_or_else(|| "The event is not there any more".to_string())
}

/// Open an event in Google Calendar. The address is the stored one, checked here.
#[tauri::command]
pub async fn google_open_event(app: AppHandle, calendar: String, id: String) -> R<()> {
    let handle = app.clone();
    let link = with_calendar(app, move |_, gate, store| {
        Ok(store.event(&gate.sub, &calendar, &id)?.and_then(|e| calendar_view::web_link(&e.html_link)))
    })
    .await?;
    let link = link.flatten().ok_or("This event has no address at Google")?;
    // A test server's events must not open the real Google.
    #[cfg(debug_assertions)]
    if super::fake_server().is_some() {
        println!("[ui] would open {link}");
        return Ok(());
    }
    handle.opener().open_url(link, None::<&str>).map_err(|e| e.to_string())
}

/// `work` on the account's calendar, off the main thread.
async fn changing<T: Send + 'static>(app: AppHandle, work: impl FnOnce(&AppHandle, &Gate) -> R<T> + Send + 'static) -> R<T> {
    let google = app.state::<Managed>().get()?;
    tauri::async_runtime::spawn_blocking(move || {
        let gate = Gate::new(&google).map_err(|e| e.to_string())?.ok_or("Google Calendar is not connected")?;
        work(&app, &gate)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Something was queued: send it, and show it.
fn queued(app: &AppHandle, gate: &Gate) {
    app.state::<Engine>().request_calendar();
    gate.google.notify();
}

/// The form of a new event on `date` (`times`: from and to, in minutes; none: all day), or of
/// the event `id`.
#[tauri::command]
pub async fn google_event_form(
    app: AppHandle,
    calendar: String,
    id: Option<String>,
    scope: EventScope,
    date: String,
    times: Option<(u32, u32)>,
) -> R<EventDraft> {
    changing(app, move |_, gate| match id {
        None => gate.new_event(&date, times, &local_offset),
        Some(id) => gate.draft(&calendar, &id, scope, &local_offset),
    })
    .await
}

#[tauri::command]
pub async fn google_event_save(app: AppHandle, save: EventSave) -> R<()> {
    changing(app, move |app, gate| {
        gate.save(&save, &local_offset)?;
        queued(app, gate);
        Ok(())
    })
    .await
}

/// The user has confirmed it.
#[tauri::command]
pub async fn google_event_delete(app: AppHandle, delete: EventSave) -> R<()> {
    changing(app, move |app, gate| {
        gate.delete_event(&delete)?;
        queued(app, gate);
        Ok(())
    })
    .await
}
