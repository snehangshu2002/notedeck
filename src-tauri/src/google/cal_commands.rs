//! The commands of the Calendar pages. None of them waits for Google (but the form of a whole
//! series): what is missing is fetched, and a change is sent, in the background, and
//! `google-changed` says when to ask again.

use notedeck_types::calendar::{CalendarInfoList, EventDetail, EventDraft, EventList, EventSave, EventScope};
use notedeck_types::daily::NoteRef;
use notedeck_types::Root;
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use super::calendar_sync::{base_window, covers, month_window, Gate, EXTRA_WINDOWS};
use super::calendar_view::{self, local_offset, wall};
use super::engine::Engine;
use super::store::Store;
use super::{Google, Managed};
use crate::state::{AppState, Db};
use crate::{desktop, meeting};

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
pub async fn google_set_calendars(app: AppHandle, shown: Vec<String>, waiting: Option<bool>) -> R<Vec<String>> {
    let asked = with_calendar(app, move |app, gate, _| {
        let asked = gate.choose_calendars(&shown, waiting)?;
        if asked.is_empty() {
            app.state::<Engine>().request_calendar();
            gate.google.notify();
        }
        Ok(asked)
    })
    .await?;
    Ok(asked.unwrap_or_default())
}

/// The events on the local days `from..=to`. `opened`: the user has just turned to these days,
/// so what is missing of them is asked for now.
#[tauri::command]
pub async fn google_events(app: AppHandle, from: String, to: String, opened: bool) -> R<EventList> {
    let got = with_calendar(app, move |app, gate, store| {
        let list = calendar_view::list(store, &gate.sub, &from, &to, &local_offset)?;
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
        Ok(EventList { loading, missing: !covered, ..list })
    })
    .await?;
    Ok(got.unwrap_or_default())
}

#[tauri::command]
pub async fn google_event(app: AppHandle, calendar: String, id: String) -> R<EventDetail> {
    let got = with_calendar(app, move |_, gate, store| calendar_view::detail(store, &gate.sub, &calendar, &id, &local_offset)).await?;
    got.flatten().ok_or_else(|| "The event is not there any more".to_string())
}

/// The note of an event, if there is one. Works without Google: the notes say which is theirs.
#[tauri::command]
pub async fn google_meeting_note(app: AppHandle, calendar: String, id: String) -> R<Option<notedeck_types::google::MeetingFound>> {
    tauri::async_runtime::spawn_blocking(move || {
        let indexes = indexes(&app);
        desktop::with_libs(&app, |config, libs| meeting::find(config, libs, &indexes, &meeting::reference(&calendar, &id)))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn indexes(app: &AppHandle) -> Vec<(Root, Db)> {
    let state = app.state::<AppState>();
    // A library that is not there at the moment is left out.
    state.roots().into_iter().filter_map(|r| state.db(r.id).ok().map(|db| (r, db))).collect()
}

/// What the note of an event says, from what is stored.
fn meeting_event(store: &Store, sub: &str, calendar: &str, id: &str) -> R<meeting::Event> {
    let d = calendar_view::detail(store, sub, calendar, id, &local_offset)?.ok_or("The event is not there any more")?;
    if d.event.busy {
        return Err("The details of this event can't be seen".into());
    }
    let e = d.event;
    let link = store.event(sub, calendar, id)?.and_then(|row| calendar_view::web_link(&row.html_link)).unwrap_or_default();
    let mut guests: Vec<String> = d.guests.into_iter().map(|g| g.name).collect();
    if d.more_guests && !guests.is_empty() {
        guests.push("others".into());
    }
    Ok(meeting::Event {
        calendar: calendar.to_string(),
        id: id.to_string(),
        title: e.title,
        times: (!e.all_day).then_some((e.start_min, e.end_min)),
        start_day: e.start_day,
        end_day: e.end_day,
        location: d.place,
        guests,
        link,
    })
}

/// Open or make the meeting note of an event. Nothing is sent to Google.
#[tauri::command]
pub async fn google_meeting_note_create(app: AppHandle, calendar: String, id: String) -> R<NoteRef> {
    let got = with_calendar(app, move |app, gate, store| {
        let event = meeting_event(store, &gate.sub, &calendar, &id)?;
        let indexes = indexes(app);
        desktop::with_libs(app, |config, libs| meeting::create(config, libs, &indexes, &event))
    })
    .await?;
    got.ok_or_else(|| "Google Calendar is not connected".to_string())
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
