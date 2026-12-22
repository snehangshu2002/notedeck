//! Making, changing and deleting events of Google Calendar. The dialogs only collect what the
//! user wants: the backend checks it, queues it and sends it.

use notedeck_types::calendar::{EventDraft, EventForm, EventSave, EventScope};
use serde_json::json;

use crate::dialogs::{modal, Btn, Field, ModalResult, ModalSpec};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{esc, spawn, toast_err};

/// This computer's IANA time zone.
fn zone() -> String {
    let format = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &js_sys::Object::new());
    js_sys::Reflect::get(&format.resolved_options(), &"timeZone".into()).ok().and_then(|v| v.as_string()).unwrap_or_default()
}

async fn form_of(calendar: &str, id: Option<&str>, scope: EventScope, date: &str, times: Option<(u32, u32)>) -> Option<EventDraft> {
    let args = json!({ "calendar": calendar, "id": id, "scope": scope, "date": date, "times": times });
    invoke::<_, EventDraft>("google_event_form", &args).await.map_err(toast_err).ok()
}

/// A new event on `date`, from and to those minutes (`None`: all day).
pub fn new(date: String, times: Option<(u32, u32)>) {
    spawn(async move {
        if let Some(draft) = form_of("", None, EventScope::This, &date, times).await {
            fill("New event", draft, None, EventScope::This, false).await;
        }
    });
}

/// "This event" or "All events", for a repeating one; `None` when cancelled.
async fn which(repeats: bool, title: &str) -> Option<EventScope> {
    if !repeats {
        return Some(EventScope::This);
    }
    let mut spec = ModalSpec::new(title);
    spec.message = "This event repeats. Which events do you mean?".into();
    spec.buttons = vec![Btn::cancel(), Btn::plain("All events", "all"), Btn::primary("This event", "this")];
    Some(if modal(spec).await?.button == "all" { EventScope::All } else { EventScope::This })
}

/// `Some(None)`: nobody to ask about; `None`: cancelled.
async fn guests_question(ask: bool) -> Option<Option<bool>> {
    if !ask {
        return Some(None);
    }
    let mut spec = ModalSpec::new("Email the guests about this change?");
    spec.message = "Google Calendar can send the guests of this event an email.".into();
    spec.buttons = vec![Btn { label: "Cancel".into(), start: true, ..Default::default() }, Btn::plain("No", "no"), Btn::plain("Yes", "yes")];
    Some(Some(modal(spec).await?.button == "yes"))
}

pub async fn edit(calendar: String, id: String, repeats: bool, can_open: bool) {
    let Some(scope) = which(repeats, "Edit a repeating event").await else { return };
    let Some(draft) = form_of(&calendar, Some(&id), scope, "", None).await else { return };
    let title = if scope == EventScope::All { "Edit all events" } else { "Edit event" };
    fill(title, draft, Some((calendar, id)), scope, can_open).await;
}

fn typed(r: &ModalResult, was: &EventForm, all: bool) -> EventForm {
    let mut form = was.clone();
    form.title = r.text("title");
    form.place = r.text("place");
    if r.values.contains_key("description") {
        form.description = r.text("description");
    }
    if !all {
        form.all_day = r.flag("all_day");
        for (name, to) in [
            ("start_date", &mut form.start_date),
            ("start_time", &mut form.start_time),
            ("end_date", &mut form.end_date),
            ("end_time", &mut form.end_time),
        ] {
            *to = r.text(name);
        }
    }
    if r.values.contains_key("calendar") {
        form.calendar = r.text("calendar");
    }
    form
}

/// The form, again with what was typed until it is taken or given up.
async fn fill(heading: &str, draft: EventDraft, event: Option<(String, String)>, scope: EventScope, can_open: bool) {
    let all = scope == EventScope::All;
    let mut form = draft.form.clone();
    let mut error = String::new();
    loop {
        let mut spec = ModalSpec::new(heading);
        if all {
            spec.message = "<span class=\"ev-zone\">The time and repetition of the whole series are changed in Google Calendar.</span>".into();
        }
        if !error.is_empty() {
            spec.message.push_str(&format!("<span class=\"q-note\" role=\"alert\">{}</span>", esc(&error)));
        }
        let mut fields = vec![Field::text("title", "Title", &form.title)];
        if !all {
            fields.extend([
                Field::checkbox("all_day", "All day", form.all_day),
                Field::date("start_date", "Starts", &form.start_date),
                Field::time("start_time", "Start time", &form.start_time),
                Field::date("end_date", "Ends", &form.end_date),
                Field::time("end_time", "End time", &form.end_time),
            ]);
        }
        if event.is_none() {
            let choices = draft.calendars.iter().map(|c| (c.id.clone(), c.name.clone())).collect();
            fields.push(Field::select("calendar", "Calendar", &form.calendar, choices));
        }
        fields.push(Field::text("place", "Place", &form.place));
        let description = Field::text_area("description", "Description", &form.description).disabled(draft.description_locked);
        fields.push(if draft.description_locked {
            description.hint("Too long to edit here. Change it in Google Calendar.")
        } else if draft.formatted {
            description.hint("This description has formatting. If you edit it here, the formatting is lost.")
        } else {
            description
        });
        spec.fields = fields;
        spec.sticky = form != draft.form;
        spec.buttons = vec![Btn::cancel(), Btn::primary("Save", "save")];
        if all && can_open {
            spec.buttons.insert(0, Btn { label: "Open in Google Calendar".into(), value: Some("open".into()), start: true, ..Default::default() });
        }
        let Some(result) = modal(spec).await else { return };
        if result.button == "open" {
            if let Some((calendar, id)) = &event {
                if let Err(e) = invoke_unit("google_open_event", &json!({ "calendar": calendar, "id": id })).await {
                    toast_err(e);
                }
            }
            return;
        }
        form = typed(&result, &draft.form, all);
        // Nothing changed: nothing to send, and nobody to ask about.
        if event.is_some() && form == draft.form {
            return;
        }
        error.clear();
        // Cancelled: back to the form, with what was typed.
        let Some(notify) = guests_question(event.is_some() && draft.ask_guests).await else { continue };
        let (calendar, id) = event.clone().map_or((form.calendar.clone(), None), |(c, i)| (c, Some(i)));
        let save = EventSave { id, calendar, scope, seen: draft.seen.clone(), form: form.clone(), zone: zone(), notify };
        match invoke_unit("google_event_save", &json!({ "save": save })).await {
            Ok(()) => return,
            Err(e) => error = e,
        }
    }
}

/// Ask, and delete. For one occurrence, `seen` and `ask_guests` are those of the event as the
/// user saw it (`name`); for a series, the series is read and shown first.
pub async fn delete(calendar: String, id: String, repeats: bool, name: String, seen: String, ask_guests: bool) {
    let Some(scope) = which(repeats, "Delete a repeating event").await else { return };
    let all = scope == EventScope::All;
    let (name, seen, ask_guests) = if all {
        let Some(draft) = form_of(&calendar, Some(&id), scope, "", None).await else { return };
        let title = Some(draft.form.title.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| "(No title)".into());
        (title, draft.seen, draft.ask_guests)
    } else {
        (name, seen, ask_guests)
    };
    let mut spec = ModalSpec::new(if all { "Delete all events?" } else { "Delete this event?" });
    let what = if all { "Every event of this series is removed" } else { "It is removed" };
    spec.message = format!(
        "<span class=\"q-title\">{}</span><span class=\"q-text\">{what} from your Google Calendar. Google may keep it in the calendar\u{2019}s bin for a while.</span>",
        esc(&name)
    );
    spec.buttons = vec![Btn::cancel(), Btn { label: "Delete".into(), value: Some("delete".into()), danger: true, ..Default::default() }];
    if modal(spec).await.is_none() {
        return;
    }
    let Some(notify) = guests_question(ask_guests).await else { return };
    let delete = EventSave { id: Some(id), calendar, scope, seen, zone: zone(), notify, ..EventSave::default() };
    if let Err(e) = invoke_unit("google_event_delete", &json!({ "delete": delete })).await {
        toast_err(e);
    }
}
