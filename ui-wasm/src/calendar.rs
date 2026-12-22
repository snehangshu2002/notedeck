//! The Calendar page: month and week, with the `- [ ]` lines by due date, the daily notes and,
//! when connected, the events of Google Calendar (changed through `event_form`). The week is an
//! hour by hour grid.

use std::cell::Cell;

use leptos::prelude::*;
use notedeck_types::calendar::{day_layout, CalEvent, CalendarInfoList, EventDetail, EventList, GuestResponse, DAY_MINUTES};
use notedeck_types::google::{GoogleTask, MeetingFound};
use notedeck_types::{
    add_days, add_months, day_number, month_days, week_days, CalendarData, DailyNote, TaskChange, TaskItem, TASK_LIMIT,
};
use serde_json::json;
use wasm_bindgen::JsValue;

use crate::dialogs::{modal, Btn, ModalSpec};
use crate::event_form;
use notedeck_types::daily::NoteRef;
use crate::google_tasks as google;
use crate::state::{use_store, Store};
use crate::tasks::{change_date, edit, g_mark, label_of, local_today, today_signal, NOT_HERE};
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::util::{esc, js_call, request_frame, sleep, spawn, toast_err};

/// Lines listed in one day of the month view before "+N more".
const PER_DAY: usize = 4;
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const LONG_WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
/// Height of an hour in the week grid; `.week-hours` in `app.css` is 24 of them.
const HOUR: f64 = 48.0;
/// Where the grid starts when the week is not this one: the start of a working day.
const MORNING: u32 = 7 * 60 + 30;

thread_local! {
    // What the page showed, for coming back from a note.
    static WEEK: Cell<bool> = const { Cell::new(false) };
    static SHOWN: std::cell::RefCell<String> = std::cell::RefCell::default();
    static SCROLL: Cell<Option<i32>> = const { Cell::new(None) };
    static HOUR12: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Google Calendar is connected. Reactive.
pub fn calendar_on() -> bool {
    crate::google::status().with(|s| s.as_ref().and_then(|s| s.account.as_ref()).is_some_and(|a| a.granted.calendar))
}

/// The system writes times as 1-12.
fn hour12() -> bool {
    if let Some(known) = HOUR12.with(Cell::get) {
        return known;
    }
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&options, &"hour".into(), &"numeric".into());
    let resolved = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &options).resolved_options();
    let cycle = js_sys::Reflect::get(&resolved, &"hourCycle".into()).ok().and_then(|v| v.as_string());
    let twelve = matches!(cycle.as_deref(), Some("h11" | "h12"));
    HOUR12.with(|h| h.set(Some(twelve)));
    twelve
}

pub fn clock(minutes: u32) -> String {
    let (h, m) = ((minutes / 60) % 24, minutes % 60);
    if !hour12() {
        return format!("{h:02}:{m:02}");
    }
    let half = if h < 12 { "AM" } else { "PM" };
    let h = if h % 12 == 0 { 12 } else { h % 12 };
    format!("{h}:{m:02} {half}")
}

fn hour_label(hour: u32) -> String {
    if !hour12() {
        return format!("{hour:02}:00");
    }
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("{} {half}", if hour % 12 == 0 { 12 } else { hour % 12 })
}

/// Monday is 0.
fn weekday(date: &str) -> usize {
    (day_number(date).unwrap_or(0) + 3).rem_euclid(7) as usize
}

fn month_name(date: &str) -> &'static str {
    let month: usize = date.get(5..7).and_then(|m| m.parse().ok()).unwrap_or(1);
    MONTHS[(month.max(1) - 1).min(11)]
}

fn number(date: &str) -> &str {
    date.get(8..).unwrap_or("").trim_start_matches('0')
}

/// "Tuesday 22 December 2026".
fn long_date(date: &str) -> String {
    format!("{} {} {} {}", LONG_WEEKDAYS[weekday(date)], number(date), month_name(date), date.get(..4).unwrap_or(""))
}

fn short_date(date: &str) -> String {
    format!("{} {} {}", WEEKDAYS[weekday(date)], number(date), &month_name(date)[..3])
}

pub fn name_of(e: &CalEvent) -> String {
    match (e.busy, e.title.is_empty()) {
        (true, _) => "Busy".into(),
        (false, true) => "(No title)".into(),
        _ => e.title.clone(),
    }
}

/// When an event is, in local time.
fn when(e: &CalEvent) -> String {
    let (first, last) = e.days();
    if e.all_day {
        let days = if first == last { long_date(&first) } else { format!("{} \u{2013} {}", short_date(&first), short_date(&last)) };
        format!("{days}, all day")
    } else if first == last {
        format!("{}, {} \u{2013} {}", long_date(&first), clock(e.start_min), clock(e.end_min))
    } else {
        format!("{} {} \u{2013} {} {}", short_date(&e.start_day), clock(e.start_min), short_date(&e.end_day), clock(e.end_min))
    }
}

/// What a screen reader and the pointer's hint say of an event.
fn spoken(e: &CalEvent) -> String {
    let declined = if e.declined { ", declined" } else { "" };
    let state = match (e.problem, e.waiting) {
        (true, _) => ", needs an answer before it is sent",
        (_, true) => ", waiting to be sent to Google",
        _ => "",
    };
    format!("{}, {}{declined}{state}", name_of(e), when(e))
}

/// The mark of an event with a change that is not sent.
fn state_mark(e: &CalEvent) -> impl IntoView {
    (e.waiting || e.problem).then(|| view! { <i class="ev-state" class:problem=e.problem aria-hidden="true">{if e.problem { "!" } else { "\u{2191}" }}</i> })
}

/// An instant written in a time zone ("": this computer's), or `None` for an unknown zone.
fn in_zone(ts: i64, zone: &str) -> Option<String> {
    let options = js_sys::Object::new();
    let set = |k: &str, v: JsValue| {
        let _ = js_sys::Reflect::set(&options, &k.into(), &v);
    };
    let hour = if hour12() { "numeric" } else { "2-digit" };
    for (k, v) in [("weekday", "short"), ("day", "numeric"), ("month", "short"), ("hour", hour), ("minute", "2-digit")] {
        set(k, v.into());
    }
    set("hour12", hour12().into());
    if !zone.is_empty() {
        set("timeZone", zone.into());
    }
    let date = js_sys::Date::new(&JsValue::from_f64(ts as f64 * 1000.0));
    // British English writes the day first, as the rest of the page does.
    let text = js_call(&date, "toLocaleString", &["en-GB".into(), options.into()])?.as_string()?;
    Some(text.replace(" am", " AM").replace(" pm", " PM"))
}

/// The time in the event's own zone, when that reads differently from here.
fn own_zone(d: &EventDetail) -> Option<String> {
    if d.event.all_day || d.zone.is_empty() {
        return None;
    }
    let (start, end) = (in_zone(d.start_ts, &d.zone)?, in_zone(d.end_ts, &d.zone)?);
    let same = in_zone(d.start_ts, "")? == start && in_zone(d.end_ts, "")? == end;
    (!same).then(|| format!("{start} \u{2013} {end} in {}", d.zone.replace('_', " ")))
}

/// The dialog's text: everything that came from Google is escaped.
fn detail_html(d: &EventDetail) -> String {
    let line = |label: &str, value: String| format!("<span class=\"ev-line\"><small>{label}</small><span>{value}</span></span>");
    let mut html = format!("<span class=\"ev-when\">{}</span>", esc(&when(&d.event)));
    if let Some(there) = own_zone(d) {
        html.push_str(&format!("<span class=\"ev-zone\">{}</span>", esc(&there)));
    }
    if d.event.declined {
        html.push_str("<span class=\"ev-zone\">You declined this event.</span>");
    }
    if d.event.busy {
        html.push_str("<span class=\"ev-zone\">The details of this event are not shared with you.</span>");
    }
    if d.event.problem {
        let why = if d.problem.is_empty() { "A change of this event needs your answer.".to_string() } else { format!("{}.", d.problem) };
        html.push_str(&format!("<span class=\"ev-zone ev-problem\">{}</span>", esc(&why)));
    } else if d.event.waiting {
        html.push_str("<span class=\"ev-zone\">Waiting to be sent to Google.</span>");
    }
    if !d.place.is_empty() {
        html.push_str(&line("Where", esc(&d.place)));
    }
    let swatch = format!("<i class=\"ev-swatch\" style=\"--ev:{}\"></i>", esc(&d.event.color));
    html.push_str(&line("Calendar", format!("{swatch}{}", esc(&d.calendar_name))));
    if !d.guests.is_empty() {
        let mut list: String = d
            .guests
            .iter()
            .map(|g| {
                let answer = match g.response {
                    GuestResponse::Accepted => "accepted",
                    GuestResponse::Declined => "declined",
                    GuestResponse::Tentative => "maybe",
                    GuestResponse::NeedsAction => "no answer yet",
                };
                let organizer = if g.organizer { "organizer, " } else { "" };
                format!("<span class=\"ev-guest\">{} <em>{organizer}{answer}</em></span>", esc(&g.name))
            })
            .collect();
        if d.more_guests {
            list.push_str("<span class=\"ev-guest\"><em>and others</em></span>");
        }
        html.push_str(&line("Guests", list));
    }
    if !d.description.is_empty() {
        html.push_str(&format!("<span class=\"ev-desc\" tabindex=\"0\">{}</span>", esc(&d.description)));
    }
    if !d.editable && !d.read_only.is_empty() {
        html.push_str(&format!("<span class=\"ev-readonly\">{}.</span>", esc(&d.read_only)));
    }
    html
}

/// Open the meeting note of an event, or make it first. A note in another library than the
/// one meeting notes are made in is only opened after asking: whoever shares that library could
/// have put it there.
async fn meeting_note(store: Store, calendar: String, id: String, there: Option<MeetingFound>) {
    match there {
        Some(MeetingFound { note, library: None }) => return store.open_note(note.root, note.path),
        Some(MeetingFound { note, library: Some(library) }) => {
            let mut spec = ModalSpec::new("Meeting note in another library");
            spec.message = esc(&format!(
                "A note for this event is in the library \u{201c}{library}\u{201d}, not where your meeting notes go."
            ));
            spec.buttons = vec![Btn::cancel(), Btn::plain("Open that note", "open"), Btn::primary("Create my own", "create")];
            match modal(spec).await.map(|r| r.button).as_deref() {
                Some("open") => return store.open_note(note.root, note.path),
                Some("create") => {}
                _ => return,
            }
        }
        None => {}
    }
    if !store.choose_library().await {
        return;
    }
    match invoke::<_, NoteRef>("google_meeting_note_create", &json!({ "calendar": calendar, "id": id })).await {
        Ok(note) => store.open_note_ref(note).await,
        Err(e) => toast_err(format!("Cannot create the meeting note: {e}")),
    }
}

fn open_event(store: Store, calendar: String, id: String) {
    spawn(async move {
        let args = json!({ "calendar": calendar, "id": id });
        let d = match invoke::<_, EventDetail>("google_event", &args).await {
            Ok(d) => d,
            Err(e) => return toast_err(e),
        };
        // "Busy" events tell nothing to make a note of.
        let note = if d.event.busy {
            None
        } else {
            invoke::<_, Option<MeetingFound>>("google_meeting_note", &args).await.unwrap_or_default()
        };
        let mut spec = ModalSpec::new(&name_of(&d.event));
        spec.message = detail_html(&d);
        spec.buttons = Vec::new();
        if d.can_open {
            spec.buttons.push(Btn { label: "Open in Google Calendar".into(), value: Some("open".into()), start: true, ..Default::default() });
        }
        if d.event.problem {
            spec.buttons.push(Btn::plain("Answer\u{2026}", "answer"));
        }
        if !d.event.busy {
            let label = if note.is_some() { "Open meeting note" } else { "Create meeting note" };
            spec.buttons.push(Btn { label: label.into(), value: Some("note".into()), start: true, ..Default::default() });
        }
        if d.editable {
            spec.buttons.push(Btn { label: "Delete".into(), value: Some("delete".into()), danger: true, ..Default::default() });
            spec.buttons.push(Btn::plain("Edit", "edit"));
        }
        spec.buttons.push(Btn::primary("Close", "close"));
        match modal(spec).await.map(|r| r.button).as_deref() {
            Some("open") => {
                if let Err(e) = invoke_unit("google_open_event", &args).await {
                    toast_err(e);
                }
            }
            Some("edit") => event_form::edit(calendar, id, d.repeats, d.can_open).await,
            Some("delete") => event_form::delete(calendar, id, d.repeats, name_of(&d.event), d.seen, d.ask_guests).await,
            Some("answer") => google::answer_questions().await,
            Some("note") => meeting_note(store, calendar, id, note).await,
            _ => {}
        }
    });
}

/// An event in a day of the month, or in the row above the hours of the week.
fn event_chip(store: Store, e: CalEvent, day: &str) -> impl IntoView {
    let name = name_of(&e);
    let mark = state_mark(&e);
    let band = e.in_all_day_row();
    let time = (!band && e.start_day == day).then(|| clock(e.start_min));
    let (calendar, id) = (e.calendar.clone(), e.id.clone());
    let hint = spoken(&e);
    view! {
        <li class="cal-event" class:band=band class:declined=e.declined class:waiting=e.waiting style=format!("--ev:{}", e.color)>
            <button type="button" title=hint.clone() aria-label=hint data-event=e.id.clone()
                on:click=move |_| open_event(store, calendar.clone(), id.clone())>
                {(!band).then(|| view! { <i class="ev-dot" aria-hidden="true"></i> })}
                {time.map(|t| view! { <span class="ev-time">{t}</span> })}
                <span class="ev-title">{name}</span>
                {mark}
            </button>
        </li>
    }
}

/// A task of a note in a day of the calendar.
fn task_item(store: Store, t: TaskItem, rev: RwSignal<u64>) -> impl IntoView {
    let (tick, open) = (t.reference(), t.reference());
    let (checked, editable, text) = (t.task.checked, t.editable, t.task.text.clone());
    let hover = format!("{text}\n{} \u{b7} {}:{}", t.library, t.path, t.task.line);
    let change = t.reference();
    let due = t.task.due.clone();
    view! {
        <li class="cal-task" class:done=checked>
            <input type="checkbox" aria-label=format!("Done: {text}") prop:checked=checked disabled=!editable
                title=if editable { "" } else { NOT_HERE }
                on:change=move |ev| {
                    let input = event_target::<web_sys::HtmlInputElement>(&ev);
                    let (task, on) = (tick.clone(), input.checked());
                    spawn(async move {
                        if let Err(e) = edit(task, TaskChange::Checked(on)).await {
                            toast_err(e);
                            // The row may stay as it is, so the box is put back by hand.
                            input.set_checked(!on);
                        }
                        rev.update(|r| *r += 1);
                    });
                }/>
            <button class="cal-text" title=hover on:click=move |_| store.open_task(open.root, open.path.clone(), open.line)>{text.clone()}</button>
            {editable.then(|| view! {
                <button class="cal-move" title="Change the due date" aria-label=format!("Change the due date of {text}")
                    on:click=move |_| change_date(change.clone(), due.clone(), rev)>"\u{1f4c5}"</button>
            })}
        </li>
    }
}

/// A Google-only task in a day of the calendar.
fn google_item(store: Store, t: GoogleTask) -> impl IntoView {
    let text = label_of(&t.title);
    let hover = format!("{text}\nOnly in Google \u{b7} {}", t.list);
    let (id, menu, context) = (t.id.clone(), t.clone(), t.clone());
    view! {
        <li class="cal-task google" class:done=t.checked on:contextmenu=move |ev| google::task_menu(store, context.clone(), &ev)>
            <input type="checkbox" aria-label=format!("Done: {text}") prop:checked=t.checked
                on:change=move |ev| google::tick(id.clone(), event_target(&ev))/>
            {g_mark("Only in Google")}
            <button class="cal-text" title=hover aria-haspopup="menu" on:click=move |ev| google::task_menu(store, menu.clone(), &ev)>{text.clone()}</button>
        </li>
    }
}

/// "December 2026", or the dates of a week.
fn title(shown: &str, week: bool) -> String {
    let year = |d: &str| d.get(..4).unwrap_or("").to_string();
    if !week {
        return format!("{} {}", month_name(shown), year(shown));
    }
    let days = week_days(shown);
    let (Some(a), Some(b)) = (days.first(), days.last()) else { return String::new() };
    let first = if a.get(..7) == b.get(..7) {
        number(a).to_string()
    } else if a.get(..4) == b.get(..4) {
        format!("{} {}", number(a), month_name(a))
    } else {
        format!("{} {} {}", number(a), month_name(a), year(a))
    };
    format!("{first} \u{2013} {} {} {}", number(b), month_name(b), year(b))
}

/// What one day has.
#[derive(Clone, Debug, Default, PartialEq)]
struct Day {
    date: String,
    events: Vec<CalEvent>,
    tasks: Vec<TaskItem>,
    google: Vec<GoogleTask>,
    notes: Vec<DailyNote>,
}

/// What the page has loaded.
#[derive(Clone, Copy)]
struct Page {
    store: Store,
    data: RwSignal<CalendarData>,
    only: RwSignal<Vec<GoogleTask>>,
    events: RwSignal<EventList>,
    rev: RwSignal<u64>,
}

impl Page {
    fn day(self, date: &str) -> Day {
        Day {
            date: date.to_string(),
            events: self.events.with(|e| e.events.iter().filter(|e| e.on(date)).cloned().collect()),
            tasks: self.data.with(|d| d.tasks.iter().filter(|t| t.task.due.as_deref() == Some(date)).cloned().collect()),
            google: self.only.with(|o| o.iter().filter(|t| t.due.as_deref() == Some(date)).cloned().collect()),
            notes: self.data.with(|d| d.daily.iter().filter(|d| d.date == date).cloned().collect()),
        }
    }
}

fn note_buttons(store: Store, notes: Vec<DailyNote>) -> impl IntoView {
    let several = notes.len() > 1;
    notes
        .into_iter()
        .map(|n| {
            let label = if several { n.library.clone() } else { "Daily note".to_string() };
            let title = format!("Open {} in {}", n.path, n.library);
            view! { <button class="cal-note" title=title on:click=move |_| store.open_note(n.root, n.path.clone())>{label}</button> }
        })
        .collect_view()
}

#[component]
pub fn CalendarView() -> impl IntoView {
    let store = use_store();
    let today = today_signal();
    google::watch();
    let week = RwSignal::new(WEEK.with(Cell::get));
    let first = SHOWN.with(|s| s.borrow().clone());
    // A day in the month or week that is shown.
    let shown = RwSignal::new(if day_number(&first).is_some() { first } else { local_today() });
    let data = RwSignal::new(CalendarData::default());
    let rev = RwSignal::new(0u64);
    let asked = StoredValue::new(0u64);
    let days = Memo::new(move |_| if week.get() { week_days(&shown.get()) } else { month_days(&shown.get()) });
    Effect::new(move |_| {
        rev.track();
        store.index_rev.track();
        let days = days.get();
        WEEK.with(|w| w.set(week.get_untracked()));
        SHOWN.with(|s| *s.borrow_mut() = shown.get_untracked());
        let (Some(from), Some(to)) = (days.first().cloned(), days.last().cloned()) else { return };
        let seq = asked.get_value() + 1;
        asked.set_value(seq);
        spawn(async move {
            let got = invoke::<_, CalendarData>("tasks_calendar", &json!({ "from": from, "to": to })).await;
            if asked.try_get_value() != Some(seq) {
                return;
            }
            match got {
                Ok(d) => {
                    if data.with_untracked(|now| *now != d) {
                        data.set(d);
                    }
                }
                Err(e) => toast_err(format!("Cannot load the calendar: {e}")),
            }
        });
    });
    let on = Memo::new(move |_| google::tasks_on());
    let only = RwSignal::new(Vec::<GoogleTask>::new());
    let google_rev = google::rev();
    let only_asked = StoredValue::new(0u64);
    let changed = google_rev.clone();
    Effect::new(move |_| {
        changed.track();
        rev.track();
        store.index_rev.track();
        let days = days.get();
        let seq = only_asked.get_value() + 1;
        only_asked.set_value(seq);
        let (true, Some(from), Some(to)) = (on.get(), days.first().cloned(), days.last().cloned()) else {
            if only.with_untracked(|o| !o.is_empty()) {
                only.set(Vec::new());
            }
            return;
        };
        spawn(async move {
            google::reload_sync().await;
            let got = invoke::<_, Vec<GoogleTask>>("google_calendar_tasks", &json!({ "from": from, "to": to })).await;
            if only_asked.try_get_value() != Some(seq) {
                return;
            }
            match got {
                Ok(l) => {
                    if only.with_untracked(|o| *o != l) {
                        only.set(l);
                    }
                }
                Err(e) => toast_err(format!("Cannot load the Google tasks: {e}")),
            }
        });
    });

    // The events: nothing of them until Calendar is connected.
    let events_on = Memo::new(move |_| calendar_on());
    let events = RwSignal::new(EventList::default());
    let events_asked = StoredValue::new(0u64);
    let turned_to = StoredValue::new(None::<(String, String)>);
    let changed = google_rev.clone();
    Effect::new(move |_| {
        changed.track();
        let days = days.get();
        let seq = events_asked.get_value() + 1;
        events_asked.set_value(seq);
        let (true, Some(from), Some(to)) = (events_on.get(), days.first().cloned(), days.last().cloned()) else {
            turned_to.set_value(None);
            if events.with_untracked(|e| *e != EventList::default()) {
                events.set(EventList::default());
            }
            return;
        };
        // Days newly turned to are fetched at once; a refresh only reads what is stored.
        let range = Some((from.clone(), to.clone()));
        let opened = turned_to.get_value() != range;
        turned_to.set_value(range);
        spawn(async move {
            google::reload_sync().await;
            let got = invoke::<_, EventList>("google_events", &json!({ "from": from, "to": to, "opened": opened })).await;
            if events_asked.try_get_value() != Some(seq) {
                return;
            }
            match got {
                Ok(l) => {
                    if events.with_untracked(|e| *e != l) {
                        events.set(l);
                    }
                }
                Err(e) => toast_err(format!("Cannot load the events: {e}")),
            }
        });
    });
    Effect::new(move |before: Option<()>| {
        google_rev.track();
        if before.is_some() {
            rev.update(|r| *r += 1);
        }
    });
    let step = move |delta: i64| {
        shown.update(|s| *s = if week.get_untracked() { add_days(s, 7 * delta) } else { add_months(s, delta) });
    };
    let page = Page { store, data, only, events, rev };
    // Built once per switch, so that a refresh keeps the scroll position.
    let is_week = Memo::new(move |_| week.get());

    view! {
        <div class="tasks-page cal-page" class:week-mode=move || week.get()>
            {move || (on.get() || events_on.get()).then(|| view! { <google::SyncLine calendar=true/> })}
            <div class="task-bar">
                <button class="btn small" aria-label="Earlier" title="Earlier" on:click=move |_| step(-1)>"\u{2039}"</button>
                <button class="btn small" on:click=move |_| shown.set(local_today())>"Today"</button>
                <button class="btn small" aria-label="Later" title="Later" on:click=move |_| step(1)>"\u{203a}"</button>
                <h2 class="cal-title">{move || title(&shown.get(), week.get())}</h2>
                <div class="task-tabs" role="group" aria-label="Calendar view">
                    <button class="btn small" class:active=move || !week.get() aria-pressed=move || (!week.get()).to_string()
                        on:click=move |_| week.set(false)>"Month"</button>
                    <button class="btn small" class:active=move || week.get() aria-pressed=move || week.get().to_string()
                        on:click=move |_| week.set(true)>"Week"</button>
                </div>
                {move || events_on.get().then(|| view! {
                    <button class="btn small primary" id="new-event" on:click=move |_| {
                        let today = local_today();
                        // Today when it is in sight, else the day the page is at.
                        let date = if days.with_untracked(|d| d.contains(&today)) && (week.get_untracked() || shown.get_untracked().get(..7) == today.get(..7)) {
                            today
                        } else {
                            shown.get_untracked()
                        };
                        let hour = (minutes_now() / 60 + 1).min(23);
                        event_form::new(date, Some((hour * 60, hour * 60 + 60)));
                    }>"New event"</button>
                })}
                <span class="cal-state muted" role="status">{move || {
                    let (loading, missing, truncated) = events.with(|e| (e.loading, e.missing, e.truncated));
                    match (loading, missing, truncated) {
                        (_, _, true) => "Not everything is shown: there are too many events in this time.",
                        (true, ..) => "Loading events\u{2026}",
                        (false, true, _) => "Events for this time are not stored yet.",
                        _ => "",
                    }
                }}</span>
            </div>
            {move || {
                let left = data.with(|d| d.left_out);
                (left > 0).then(|| view! { <p class="muted">{format!("Only the first {TASK_LIMIT} tasks are shown; {left} more are due in this time.")}</p> })
            }}
            {move || if is_week.get() {
                week_grid(page, days, today).into_any()
            } else {
                view! {
                    <div class="cal">
                        {WEEKDAYS.into_iter().map(|d| view! { <div class="cal-weekday">{d}</div> }).collect_view()}
                        {move || {
                            let (now, month) = (today.get(), shown.get());
                            days.get().into_iter().map(|date| day_cell(page, page.day(&date), &now, &month, (shown, week))).collect_view()
                        }}
                    </div>
                }.into_any()
            }}
        </div>
    }
}

fn day_cell(page: Page, day: Day, today: &str, month: &str, (shown, week): (RwSignal<String>, RwSignal<bool>)) -> impl IntoView {
    let Page { store, rev, .. } = page;
    let Day { date, events, tasks, google, notes } = day;
    let outside = date.get(..7) != month.get(..7);
    // A busy day keeps a line for its tasks.
    let event_max = if tasks.is_empty() && google.is_empty() { PER_DAY } else { events.len().min(PER_DAY - 1) };
    let task_max = PER_DAY - event_max;
    let google_max = task_max.saturating_sub(tasks.len());
    let more = events.len().saturating_sub(event_max) + (tasks.len() + google.len()).saturating_sub(task_max);
    let cell_note = notes.first().map(|n| (n.root, n.path.clone()));
    let has_note = cell_note.is_some();
    let (is_today, again, of) = (date == today, date.clone(), date.clone());
    view! {
        <div class="cal-day" class:outside=outside class:today=is_today class:has-note=has_note
            on:click=move |ev| {
                // The day itself, not something in it.
                if ev.target() == ev.current_target() {
                    if let Some((root, path)) = cell_note.clone() {
                        store.open_note(root, path);
                    }
                }
            }>
            <div class="cal-head">
                <span class="cal-number" title=date.clone()>{number(&date).to_string()}</span>
                {note_buttons(store, notes)}
                {add_button(date.clone())}
            </div>
            <ul>
                {events.into_iter().take(event_max).map(|e| event_chip(store, e, &of)).collect_view()}
                {tasks.into_iter().take(task_max).map(|t| task_item(store, t, rev)).collect_view()}
                {google.into_iter().take(google_max).map(|t| google_item(store, t)).collect_view()}
            </ul>
            {(more > 0).then(|| view! {
                <button class="cal-more" on:click=move |_| { shown.set(again.clone()); week.set(true); }>{format!("+{more} more")}</button>
            })}
        </div>
    }
}

/// "+" of a day: a new all-day event on it. Shown only with Google Calendar.
fn add_button(date: String) -> impl IntoView {
    move || {
        let label = format!("New event on {}", long_date(&date));
        let date = date.clone();
        calendar_on().then(|| view! {
            <button type="button" class="cal-add" title=label.clone() aria-label=label on:click=move |_| event_form::new(date.clone(), None)>"+"</button>
        })
    }
}

/// The minute of the day under the pointer in a day column, on a quarter hour.
fn minute_at(column: &web_sys::Element, y: i32) -> u32 {
    let box_ = column.get_bounding_client_rect();
    let at = (f64::from(y) - box_.top()) / box_.height().max(1.0) * f64::from(DAY_MINUTES);
    (at.clamp(0.0, f64::from(DAY_MINUTES)) as u32) / 15 * 15
}

/// Minutes since local midnight.
fn minutes_now() -> u32 {
    let d = js_sys::Date::new_0();
    d.get_hours() * 60 + d.get_minutes()
}

/// A timed event in its day column.
fn block(store: Store, e: CalEvent, start: u32, place: notedeck_types::calendar::Place) -> impl IntoView {
    let percent = |v: u32| f64::from(v) * 100.0 / f64::from(DAY_MINUTES);
    let lanes = f64::from(place.lanes);
    let style = format!(
        "--ev:{}; top:{:.4}%; height:{:.4}%; left:{:.4}%; width:{:.4}%",
        e.color,
        percent(place.top),
        percent(place.height),
        f64::from(place.lane) * 100.0 / lanes,
        f64::from(place.span) * 100.0 / lanes,
    );
    let hint = spoken(&e);
    let (calendar, id) = (e.calendar.clone(), e.id.clone());
    let time = clock(start);
    view! {
        <button type="button" class="week-event" class:short={place.height < 45} class:declined=e.declined class:waiting=e.waiting style=style
            title=hint.clone() aria-label=hint data-event=e.id.clone() on:click=move |_| open_event(store, calendar.clone(), id.clone())>
            <span class="ev-title">{state_mark(&e)}{name_of(&e)}</span>
            <span class="ev-time">{time}</span>
        </button>
    }
}

fn week_grid(page: Page, days: Memo<Vec<String>>, today: RwSignal<String>) -> impl IntoView {
    let Page { store, rev, .. } = page;
    let scroller = NodeRef::<leptos::html::Div>::new();
    let now = RwSignal::new(minutes_now());
    spawn(async move {
        loop {
            sleep(20_000).await;
            let minutes = minutes_now();
            match now.try_get_untracked() {
                Some(then) if then != minutes => now.set(minutes),
                Some(_) => {}
                None => break, // the grid is gone
            }
        }
    });
    // Once, when the grid appears: where it was, or the current time, or the morning.
    Effect::new(move |done: Option<bool>| {
        if done == Some(true) {
            return true;
        }
        let Some(el) = scroller.get() else { return false };
        let at = days.with_untracked(|d| d.iter().position(|d| *d == local_today()));
        let top = SCROLL.with(Cell::get).unwrap_or_else(|| {
            let minute = at.map_or(MORNING, |_| minutes_now().saturating_sub(90));
            (f64::from(minute) / 60.0 * HOUR) as i32
        });
        request_frame(move || {
            el.set_scroll_top(top);
            // In a narrow window today may be out of sight sideways.
            if let Some(column) = at {
                let width = f64::from(el.scroll_width() - 52) / 7.0;
                let right = 52.0 + width * (column as f64 + 1.0);
                el.set_scroll_left((right - f64::from(el.client_width())).max(0.0) as i32);
            }
        });
        true
    });
    let columns: Vec<Memo<Day>> = (0..7)
        .map(|i| Memo::new(move |_| days.with(|d| d.get(i).map(|date| page.day(date)).unwrap_or_default())))
        .collect();
    let heads = columns
        .iter()
        .map(|&day| {
            let date = Memo::new(move |_| day.with(|d| d.date.clone()));
            let notes = Memo::new(move |_| day.with(|d| d.notes.clone()));
            view! {
                <div class="week-day" class:today=move || date.with(|d| *d == today.get()) role="group" aria-label=move || date.with(|d| long_date(d))>
                    <span class="week-dow" aria-hidden="true">{move || date.with(|d| WEEKDAYS[weekday(d)])}</span>
                    <span class="cal-number">{move || date.with(|d| number(d).to_string())}</span>
                    {move || note_buttons(store, notes.get())}
                    {move || add_button(date.get())}
                </div>
            }
        })
        .collect_view();
    let all_day = columns
        .iter()
        .map(|&day| {
            view! {
                <div class="week-cell" role="group" aria-label=move || day.with(|d| format!("All day and tasks, {}", long_date(&d.date)))>
                    <ul>
                        {move || {
                            let d = day.get();
                            let events = d.events.into_iter().filter(CalEvent::in_all_day_row).map(|e| event_chip(store, e, &d.date)).collect_view();
                            let tasks = d.tasks.into_iter().map(|t| task_item(store, t, rev)).collect_view();
                            let google = d.google.into_iter().map(|t| google_item(store, t)).collect_view();
                            (events, tasks, google)
                        }}
                    </ul>
                </div>
            }
        })
        .collect_view();
    let hours = columns
        .iter()
        .map(|&day| {
            let date = Memo::new(move |_| day.with(|d| d.date.clone()));
            let timed = Memo::new(move |_| {
                day.with(|d| {
                    d.events.iter().filter(|e| !e.in_all_day_row()).filter_map(|e| Some((e.clone(), e.segment(&d.date)?))).collect::<Vec<_>>()
                })
            });
            // A click or a drag on an empty time: (where it began, where it is now).
            let drag = RwSignal::new(None::<(u32, u32)>);
            let column = NodeRef::<leptos::html::Div>::new();
            let at = move |ev: &web_sys::PointerEvent| column.get_untracked().map_or(0, |el| minute_at(&el, ev.client_y()));
            view! {
                <div class="week-col" class:today=move || date.with(|d| *d == today.get()) role="group" node_ref=column
                    class:adding=calendar_on
                    aria-label=move || date.with(|d| format!("Hours, {}", long_date(d)))
                    on:pointerdown=move |ev: web_sys::PointerEvent| {
                        // The empty column itself, with the main button. A finger scrolls.
                        if ev.button() == 0 && ev.pointer_type() != "touch" && ev.target() == ev.current_target() && calendar_on() {
                            ev.prevent_default();
                            let minute = at(&ev).min(DAY_MINUTES - 15);
                            drag.set(Some((minute, minute)));
                            if let Some(el) = column.get_untracked() {
                                let _ = el.set_pointer_capture(ev.pointer_id());
                            }
                        }
                    }
                    on:pointermove=move |ev: web_sys::PointerEvent| {
                        if let Some((from, _)) = drag.get_untracked() {
                            drag.set(Some((from, at(&ev))));
                        }
                    }
                    on:pointercancel=move |_| drag.set(None)
                    on:pointerup=move |ev: web_sys::PointerEvent| {
                        let Some((from, _)) = drag.get_untracked() else { return };
                        drag.set(None);
                        let to = at(&ev);
                        // A click makes an hour.
                        let (start, end) = if to.abs_diff(from) < 15 { (from, from + 60) } else { (from.min(to), from.max(to)) };
                        event_form::new(date.get_untracked(), Some((start, end)));
                    }>
                    {move || drag.get().map(|(from, to)| {
                        let (start, end) = (from.min(to), from.max(to).max(from.min(to) + 15));
                        let percent = |v: u32| f64::from(v) * 100.0 / f64::from(DAY_MINUTES);
                        view! { <div class="week-selection" style=format!("top:{:.4}%; height:{:.4}%", percent(start), percent(end - start))>
                            {format!("{} \u{2013} {}", clock(start), clock(end))}
                        </div> }
                    })}
                    {move || {
                        let timed = timed.get();
                        let places = day_layout(&timed.iter().map(|(_, s)| (s.start, s.end)).collect::<Vec<_>>());
                        timed.into_iter().zip(places).map(|((e, s), place)| block(store, e, s.start, place)).collect_view()
                    }}
                    {move || date.with(|d| *d == today.get()).then(|| view! {
                        <div class="week-now" aria-hidden="true"
                            style=move || format!("top:{:.4}%", f64::from(now.get()) * 100.0 / f64::from(DAY_MINUTES))></div>
                    })}
                </div>
            }
        })
        .collect_view();
    view! {
        <div class="week" node_ref=scroller tabindex="0" role="region" aria-label="Week, hour by hour"
            on:scroll=move |_| if let Some(el) = scroller.get_untracked() {
                SCROLL.with(|s| s.set(Some(el.scroll_top())));
            }>
            <div class="week-inner">
                <div class="week-top">
                    <div class="week-row"><div class="week-gutter"></div>{heads}</div>
                    <div class="week-row"><div class="week-gutter week-label">"All day"</div>{all_day}</div>
                </div>
                <div class="week-row week-hours">
                    <div class="week-gutter" aria-hidden="true">
                        {(1..24).map(|h| view! { <span class="week-hour" style=format!("top:{:.4}%", f64::from(h) * 100.0 / 24.0)>{hour_label(h)}</span> }).collect_view()}
                    </div>
                    {hours}
                </div>
            </div>
        </div>
    }
}

/// Show these calendars. When one that goes has changes that are not sent, the user says what
/// becomes of them.
async fn choose_shown(shown: Vec<String>) -> Result<(), String> {
    let names: Vec<String> = invoke("google_set_calendars", &json!({ "shown": shown, "waiting": null })).await?;
    if names.is_empty() {
        return Ok(());
    }
    let mut spec = ModalSpec::new("Changes not sent yet");
    spec.message = format!(
        "<span class=\"q-text\">Events in {} have changes that are not sent to Google yet.</span>\
         <span class=\"q-text\"><b>Send them</b> hides the calendar and still sends the changes.</span>\
         <span class=\"q-text\"><b>Drop them</b> hides the calendar and loses the changes.</span>",
        esc(&names.join(", "))
    );
    spec.buttons = vec![
        Btn::cancel(),
        Btn { label: "Drop them".into(), value: Some("drop".into()), danger: true, ..Default::default() },
        Btn::plain("Send them", "send"),
    ];
    let Some(choice) = modal(spec).await else { return Ok(()) };
    let waiting = choice.button == "send";
    invoke::<_, Vec<String>>("google_set_calendars", &json!({ "shown": shown, "waiting": waiting })).await.map(drop)
}

/// Settings > Google, once Calendar is allowed: which calendars are shown.
#[component]
pub fn CalendarSettings() -> impl IntoView {
    google::watch();
    let list = RwSignal::new(None::<Result<CalendarInfoList, String>>);
    let rev = google::rev();
    Effect::new(move |_| {
        rev.track();
        spawn(async move {
            let got = invoke::<_, CalendarInfoList>("google_calendars", &NoArgs {}).await;
            if list.try_with_untracked(|l| l.as_ref() != Some(&got)) == Some(true) {
                list.set(Some(got));
            }
        });
    });
    let choose = move |id: String, on: bool| {
        let Some(Ok(mut now)) = list.get_untracked() else { return };
        now.calendars.iter_mut().filter(|c| c.id == id).for_each(|c| c.shown = on);
        let shown: Vec<String> = now.calendars.iter().filter(|c| c.shown).map(|c| c.id.clone()).collect();
        list.set(Some(Ok(now)));
        spawn(async move {
            if let Err(e) = choose_shown(shown).await {
                toast_err(e);
            }
            google::refresh().await;
        });
    };
    view! {
        <h4>"Calendar"</h4>
        {move || match list.get() {
            None => view! { <p class="muted">"Loading your calendars\u{2026}"</p> }.into_any(),
            Some(Err(e)) => view! { <p class="google-notice error" role="alert">{format!("Your calendars could not be read. {e}")}</p> }.into_any(),
            Some(Ok(all)) if all.calendars.is_empty() => view! {
                <p class="muted">{if all.loading { "Loading your calendars\u{2026}" } else { "No calendars have been read yet." }}</p>
            }.into_any(),
            Some(Ok(all)) => view! {
                <div class="g-lists" role="group" aria-label="Calendars shown in NoteDeck">
                    <span class="set-label">"Calendars shown in NoteDeck"</span>
                    {all.calendars.into_iter().map(|c| {
                        let id = c.id.clone();
                        view! {
                            <label>
                                <input type="checkbox" prop:checked=c.shown on:change=move |ev| choose(id.clone(), event_target_checked(&ev))/>
                                <i class="ev-swatch" style=format!("--ev:{}", c.color) aria-hidden="true"></i>
                                <span>{c.name}</span>
                                {c.error.map(|e| view! { <small class="g-error">{e}</small> })}
                            </label>
                        }
                    }).collect_view()}
                </div>
            }.into_any(),
        }}
    }
}
