//! The commands of the Calendar pages. None of them waits for Google (but the form of a whole
//! series): what is missing is fetched, and a change is sent, in the background, and
//! `google-changed` says when to ask again.

use std::sync::{Arc, Mutex};

use notedeck_types::calendar::{CalEvent, CalendarInfo, CalendarInfoList, EventDetail, EventDraft, EventForm, EventList, EventSave, EventScope};
use notedeck_types::daily::NoteRef;
use notedeck_types::Root;
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use super::cal_queue::{other_guests, CREATE, PENDING};
use super::cal_write::{organizes, LAST_CALENDAR};
use super::calendar_sync::{base_window, covers, month_window, Gate, EXTRA_WINDOWS};
use super::calendar_view::{self, local_offset, wall};
use super::engine::Engine;
use super::http::ApiError;
use super::store::Store;
use super::{Error, Google, Managed};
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

// ---------------------------------------------------------------- for AI clients (mcp/calendar.rs)
// The stored events and the queue the app itself uses. A client never changes an event with
// guests or one that somebody else organises, and never says to email, so Google sends nothing.

const NOT_CONNECTED: &str = "Google Calendar is not connected. The user can connect it in NoteDeck, Settings > Google.";
const GONE: &str = "The event is not there any more. List the events again.";
const GUESTS: &str = "This event has guests, so it is not changed or deleted for an AI client: Google could email them. Ask the user to do it in NoteDeck.";

pub fn client_google(app: &AppHandle) -> R<Arc<Google>> {
    app.state::<Managed>().get()
}

/// Fetch what is missing, soon.
pub fn client_fetch(app: &AppHandle) {
    app.state::<Engine>().request_calendar();
}

fn client_data(google: &Google) -> R<(Gate<'_>, Store)> {
    let gate = Gate::new(google).map_err(|e| e.to_string())?.ok_or(NOT_CONNECTED)?;
    let store = Store::existing(google.dir())?.ok_or(NOT_CONNECTED)?;
    Ok((gate, store))
}

pub struct ClientDays {
    pub events: Vec<CalEvent>,
    pub calendars: Vec<CalendarInfo>,
    /// Some of the days are not stored (yet).
    pub missing: bool,
    pub truncated: bool,
}

/// The events of the shown calendars on `from..=to`, as `google_events` gives them.
pub fn client_events(google: &Google, from: &str, to: &str) -> R<ClientDays> {
    let (gate, store) = client_data(google)?;
    let list = calendar_view::list(&store, &gate.sub, from, to, &local_offset)?;
    let mut covered = store.value(&gate.sub, "cal-list-at")?.is_some();
    for c in store.calendars(&gate.sub)?.into_iter().filter(|c| c.shown && c.error.is_empty()) {
        let windows = store.windows(&gate.sub, &c.id)?;
        covered &= covers(windows.iter().map(|w| (w.from.as_str(), w.to.as_str())), from, to);
    }
    let base = base_window(&wall(google.now() as i64, &local_offset).0);
    if !covered && (from < base.0.as_str() || to >= base.1.as_str()) {
        let (start, end) = month_window(from, to);
        gate.local(|s| s.use_extra_window(&gate.sub, (&start, &end), EXTRA_WINDOWS)).map_err(|e| e.to_string())?;
    }
    let calendars = calendar_view::calendar_list(&store, &gate.sub)?;
    Ok(ClientDays { events: list.events, calendars, missing: !covered, truncated: list.truncated })
}

pub fn client_event(google: &Google, calendar: &str, id: &str) -> R<EventDetail> {
    let (gate, store) = client_data(google)?;
    calendar_view::detail(&store, &gate.sub, calendar, id, &local_offset)?.ok_or_else(|| GONE.to_string())
}

/// What the note of an event says.
pub fn client_meeting_event(google: &Google, calendar: &str, id: &str) -> R<meeting::Event> {
    let (gate, store) = client_data(google)?;
    meeting_event(&store, &gate.sub, calendar, id)
}

/// One write at a time, so that the ID of a new event is the one this call queued.
static WRITING: Mutex<()> = Mutex::new(());

/// Queue a new event and give its ID. An empty `form.calendar` takes the usual one.
pub fn client_create(google: &Google, mut form: EventForm) -> R<(String, String)> {
    let _turn = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let (gate, store) = client_data(google)?;
    let draft = gate.new_event(&form.start_date, None, &local_offset)?;
    if form.calendar.is_empty() {
        form.calendar = draft.form.calendar;
    } else if !draft.calendars.iter().any(|c| c.id == form.calendar) {
        let names: Vec<String> = draft.calendars.iter().map(|c| format!("{} ({})", c.id, c.name)).collect();
        return Err(format!("Events can't be added to that calendar. Use one of: {}", names.join(", ")));
    }
    let before: Vec<i64> = store.ops(&gate.sub)?.iter().map(|o| o.n).collect();
    let calendar = form.calendar.clone();
    // The calendar the user last chose stays the one their next event starts with.
    let usual = store.value(&gate.sub, LAST_CALENDAR)?;
    gate.save(&EventSave { form, ..EventSave::default() }, &local_offset)?;
    gate.local(|s| s.set_value(&gate.sub, LAST_CALENDAR, usual.as_deref())).map_err(|e| e.to_string())?;
    let new = store.ops(&gate.sub)?.into_iter().find(|o| o.kind == CREATE && o.calendar == calendar && !before.contains(&o.n));
    gate.google.notify();
    Ok((calendar, new.map(|o| o.event).unwrap_or_default()))
}

/// The form of an event a client may change or delete. Google is asked too when it can be,
/// for guests added since the last sync; what is sent later is checked again (`push`), and
/// asks the user about new guests instead of emailing them.
fn client_own(gate: &Gate, store: &Store, calendar: &str, id: &str) -> R<EventDraft> {
    let detail = calendar_view::detail(store, &gate.sub, calendar, id, &local_offset)?.ok_or(GONE)?;
    let shown = store.shown_event(&gate.sub, calendar, id)?.ok_or(GONE)?.row;
    let ops = store.ops(&gate.sub)?;
    // A new change would be folded into one of the user's, with its answer about emails.
    let held = ops.iter().filter(|o| o.touches(calendar, id, &shown.recurring_id));
    if held.into_iter().any(|o| o.state != PENDING || o.data.notify == Some(true) || !o.data.asked.is_empty()) {
        return Err("A change of this event is still waiting for the user. Ask them to look at it in NoteDeck.".into());
    }
    if !detail.editable {
        let why = if detail.read_only.is_empty() { "Its details can't be seen" } else { &detail.read_only };
        return Err(format!("{why}. Ask the user to do it in Google Calendar."));
    }
    let draft = gate.draft(calendar, id, EventScope::This, &local_offset)?;
    if draft.ask_guests {
        return Err(GUESTS.into());
    }
    let unsent = ops.iter().any(|o| o.kind == CREATE && o.calendar == calendar && o.event == id);
    if !gate.online {
        return Ok(draft);
    }
    match gate.api_once(|a| a.event(calendar, id)) {
        Ok(e) if e.status == "cancelled" => Err(GONE.into()),
        Ok(e) if !other_guests(&e.attendees, e.attendees_omitted).is_empty() => Err(GUESTS.into()),
        Ok(e) if !e.recurrence.is_empty() => Err("This is a whole series now. Ask the user to change it in Google Calendar.".into()),
        Ok(e) => {
            let row = store.calendars(&gate.sub)?.into_iter().find(|c| c.id == calendar).ok_or(GONE)?;
            if organizes(&e.organizer.email, &row, &gate.email) {
                Ok(draft)
            } else {
                Err("Somebody else organises this event now. Ask the user to do it in Google Calendar.".into())
            }
        }
        Err(Error::Api(ApiError::NotFound | ApiError::Gone)) if !unsent => Err(GONE.into()),
        // Out of reach: the change waits, and is compared with the event before it is sent.
        Err(_) => Ok(draft),
    }
}

/// Queue a change of one event or occurrence; `change` edits its form.
pub fn client_update(google: &Google, calendar: &str, id: &str, change: impl FnOnce(&mut EventForm) -> R<()>) -> R<()> {
    let _turn = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let (gate, store) = client_data(google)?;
    let draft = client_own(&gate, &store, calendar, id)?;
    let mut form = draft.form;
    change(&mut form)?;
    let save = EventSave { id: Some(id.into()), calendar: calendar.into(), seen: draft.seen, form, ..EventSave::default() };
    gate.save(&save, &local_offset)?;
    gate.google.notify();
    Ok(())
}

/// Queue the deletion of one event or occurrence.
pub fn client_delete(google: &Google, calendar: &str, id: &str) -> R<()> {
    let _turn = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let (gate, store) = client_data(google)?;
    let draft = client_own(&gate, &store, calendar, id)?;
    gate.delete_event(&EventSave { id: Some(id.into()), calendar: calendar.into(), seen: draft.seen, ..EventSave::default() })?;
    gate.google.notify();
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::super::calendar_tests::{Rig, ME};
    use super::super::calendar_write_tests::{answer, edit_as, mine, push, questions, queued, rig_with, with_guests, writes};
    use super::*;
    use notedeck_types::google::Answer;

    fn title(to: &'static str) -> impl FnOnce(&mut EventForm) -> R<()> {
        move |f| {
            f.title = to.into();
            Ok(())
        }
    }

    fn refused(rig: &Rig, id: &str, why: &str) {
        for got in [client_update(&rig.google, ME, id, title("New")), client_delete(&rig.google, ME, id)] {
            let got = got.unwrap_err();
            assert!(got.contains(why), "{id}: {got}");
        }
    }

    #[test]
    fn events_with_guests_or_of_others_are_left_alone() {
        let rig = rig_with(|r| {
            let mut theirs = r.timed("theirs", "Theirs", 1);
            theirs["organizer"] = json!({ "email": "boss@example.com" });
            vec![with_guests(mine(r, "party", "Party", 1), &["bob@example.com"]), theirs]
        });
        refused(&rig, "party", "has guests");
        refused(&rig, "theirs", "organises");
        refused(&rig, "nothing", "not there");
        assert_eq!(queued(&rig), 0);
        assert!(writes(&rig).is_empty());
    }

    #[test]
    fn guests_added_at_google_after_the_sync_are_seen() {
        let rig = rig_with(|r| vec![mine(r, "solo", "Solo", 1)]);
        let guests: Value = with_guests(json!({}), &["bob@example.com"]);
        rig.api().change(ME, "solo", guests);
        refused(&rig, "solo", "has guests");
        assert_eq!(queued(&rig), 0);
    }

    #[test]
    fn guests_added_while_a_change_waits_are_never_emailed_by_it() {
        let rig = rig_with(|r| vec![mine(r, "solo", "Solo", 1)]);
        client_update(&rig.google, ME, "solo", title("Renamed")).unwrap();
        rig.api().change(ME, "solo", with_guests(json!({}), &["bob@example.com"]));
        push(&rig);
        assert!(writes(&rig).is_empty(), "the user is asked first");
        assert_eq!(questions(&rig).len(), 1);
        // The client can't add to a change that waits for the user.
        refused(&rig, "solo", "waiting for the user");
        answer(&rig, Answer::LetGo);
    }

    #[test]
    fn a_change_of_the_users_with_emails_is_not_added_to() {
        let rig = rig_with(|r| vec![with_guests(mine(r, "party", "Party", 1), &["bob@example.com"])]);
        edit_as(&rig, "party", EventScope::This, Some(true), |f| f.title = "Mine".into());
        let got = client_update(&rig.google, ME, "party", title("New")).unwrap_err();
        assert!(got.contains("waiting for the user"), "{got}");
        assert_eq!(queued(&rig), 1);
    }

    #[test]
    fn own_events_are_made_changed_and_deleted_without_email() {
        let rig = rig_with(|r| vec![mine(r, "solo", "Solo", 1)]);
        let day = rig.day(2);
        let form = EventForm { title: "Dentist".into(), start_date: day.clone(), end_date: day.clone(), start_time: "10:00".into(), end_time: "11:00".into(), ..EventForm::default() };
        let (calendar, id) = client_create(&rig.google, form.clone()).unwrap();
        assert_eq!((calendar.as_str(), id.is_empty()), (ME, false));
        let (gate, store) = client_data(&rig.google).unwrap();
        assert_eq!(store.value(&gate.sub, LAST_CALENDAR).unwrap(), None, "the user's choice stays");
        client_update(&rig.google, ME, &id, title("Doctor")).unwrap();
        client_update(&rig.google, ME, "solo", title("Alone")).unwrap();
        push(&rig);
        client_delete(&rig.google, ME, "solo").unwrap();
        push(&rig);
        let sent = writes(&rig);
        assert_eq!(sent.iter().map(|w| w.method.as_str()).collect::<Vec<_>>(), ["POST", "PATCH", "DELETE"], "{sent:?}");
        assert!(sent.iter().all(|w| w.send_updates == "none"), "{sent:?}");
        assert!(sent[1].if_match.is_some() && sent[2].if_match.is_some());
        let err = client_create(&rig.google, EventForm { calendar: "nobody@example.com".into(), ..form }).unwrap_err();
        assert!(err.contains("can't be added"), "{err}");

        let days = client_events(&rig.google, &rig.day(0), &rig.day(5)).unwrap();
        assert_eq!(days.events.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), ["Doctor"]);
        assert!(!days.missing);
        assert_eq!(client_event(&rig.google, ME, &id).unwrap().event.title, "Doctor");
        assert!(client_events(&rig.google, &rig.day(900), &rig.day(901)).unwrap().missing);
    }

    #[test]
    fn without_google_the_client_is_told_where_to_connect() {
        let rig = Rig::unconnected();
        let err = client_events(&rig.google, "2027-01-01", "2027-01-02").map(|_| ()).unwrap_err();
        assert!(err.contains("Settings > Google"), "{err}");
    }
}
