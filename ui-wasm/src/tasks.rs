//! The Tasks and Calendar pages: the `- [ ]` lines of every library.

use std::cell::{Cell, RefCell};

use leptos::prelude::*;
use notedeck_types::{
    add_days, add_months, day_number, month_days, week_days, Bucket, CalendarData, DailyNote, TaskChange, TaskFilter, TaskItem,
    TaskList, TaskRef, TASK_LIMIT,
};
use serde_json::json;

use crate::dialogs::{prompt_try, Field};
use crate::state::{use_store, Store};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{sleep, spawn, toast_err};

const NOT_HERE: &str = "SSH library: tasks can only be changed in the note itself";
/// Tasks listed in one day of the month view before "+N more".
const PER_DAY: usize = 4;
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

thread_local! {
    // What the pages showed, for coming back from a note.
    static FILTER: RefCell<TaskFilter> = RefCell::default();
    static WEEK: Cell<bool> = const { Cell::new(false) };
    static SHOWN: RefCell<String> = RefCell::default();
}

/// The local date, `YYYY-MM-DD`.
fn local_today() -> String {
    let d = js_sys::Date::new_0();
    format!("{:04}-{:02}-{:02}", d.get_full_year(), d.get_month() + 1, d.get_date())
}

/// Today, moving on after midnight while the page is open.
fn today_signal() -> RwSignal<String> {
    let today = RwSignal::new(local_today());
    spawn(async move {
        loop {
            sleep(20_000).await;
            let now = local_today();
            match today.try_get_untracked() {
                Some(then) if then != now => today.set(now),
                Some(_) => {}
                None => break, // the page is gone
            }
        }
    });
    today
}

impl Store {
    /// Open the note a task is in, at its line.
    fn open_task(self, root: u32, path: String, line: u32) {
        self.reveal_in_tree(root, &path);
        spawn(async move {
            self.open_entry(root, &path, Some(true)).await;
            for _ in 0..80 {
                if !self.is_current(root, &path) {
                    return;
                }
                if let Some(go) = self.viewer.get_value().and_then(|v| v.goto_line) {
                    go(line);
                    return;
                }
                sleep(50).await;
            }
        });
    }

    fn open_note(self, root: u32, path: String) {
        self.reveal_in_tree(root, &path);
        spawn(async move { self.open_entry(root, &path, None).await });
    }
}

async fn edit(task: TaskRef, change: TaskChange) -> Result<(), String> {
    invoke_unit("task_edit", &json!({ "task": task, "change": change })).await
}

fn change_date(task: TaskRef, due: Option<String>, rev: RwSignal<u64>) {
    spawn(async move {
        let mut field = Field::text("v", "Due date", due.as_deref().unwrap_or(""));
        field.placeholder = "YYYY-MM-DD".into();
        field.hint = "Leave empty to remove the date.".into();
        prompt_try::<(), _>("Change the due date", field, "Save", move |text| {
            let (task, due) = (task.clone(), due.clone());
            async move {
                let new = (!text.is_empty()).then_some(text);
                if new == due {
                    return Ok(());
                }
                let done = edit(task, TaskChange::Due(new)).await;
                rev.update(|r| *r += 1);
                done
            }
        })
        .await;
    });
}

/// One task: checkbox, text, tags, date and where it is.
fn row(store: Store, item: TaskItem, today: &str, rev: RwSignal<u64>) -> impl IntoView {
    let task = item.task.clone();
    let (tick, date, open) = (item.reference(), item.reference(), item.reference());
    let (checked, editable) = (task.checked, item.editable);
    let overdue = !checked && task.due.as_deref().is_some_and(|d| d < today);
    let due = task.due.clone();
    let due_label = match (&task.due, &task.scheduled, &task.done) {
        _ if checked && task.done.is_some() => format!("done {}", task.done.as_deref().unwrap_or("")),
        (Some(d), _, _) => format!("due {d}"),
        (None, Some(s), _) => format!("scheduled {s}"),
        _ => "add date".to_string(),
    };
    let label = if task.text.is_empty() { "(empty task)".to_string() } else { task.text.clone() };
    let place = format!("{} \u{b7} {}:{}", item.library, item.path, task.line);
    let aria = format!("Done: {label}");
    view! {
        <li class="task-row" class:done=checked>
            <input type="checkbox" aria-label=aria prop:checked=checked disabled=!editable
                title=if editable { "" } else { NOT_HERE }
                on:change=move |ev| {
                    let (task, on) = (tick.clone(), event_target_checked(&ev));
                    spawn(async move {
                        if let Err(e) = edit(task, TaskChange::Checked(on)).await {
                            toast_err(e);
                        }
                        rev.update(|r| *r += 1);
                    });
                }/>
            <button class="task-text" title="Open the note at this line"
                on:click=move |_| store.open_task(open.root, open.path.clone(), open.line)>
                <span class="task-label">{label}</span>
                <span class="task-place">{place}</span>
            </button>
            <button class="task-date" class:overdue=overdue disabled=!editable
                title=if editable { "Change the due date" } else { NOT_HERE }
                on:click=move |_| change_date(date.clone(), due.clone(), rev)>{due_label}</button>
        </li>
    }
}

#[component]
pub fn TasksView() -> impl IntoView {
    let store = use_store();
    let today = today_signal();
    let filter = RwSignal::new(FILTER.with(|f| f.borrow().clone()));
    let data = RwSignal::new(None::<TaskList>);
    // Bumped after an edit, so the list is read again.
    let rev = RwSignal::new(0u64);
    let asked = StoredValue::new(0u64);
    Effect::new(move |_| {
        rev.track();
        store.index_rev.track();
        let mut f = filter.get();
        FILTER.with(|x| *x.borrow_mut() = f.clone());
        f.today = today.get();
        let seq = asked.get_value() + 1;
        asked.set_value(seq);
        spawn(async move {
            let got = invoke::<_, TaskList>("tasks_list", &json!({ "filter": f })).await;
            // Only the latest question counts, and the page may be gone.
            if asked.try_get_value() != Some(seq) {
                return;
            }
            match got {
                Ok(l) => data.set(Some(l)),
                Err(e) => toast_err(format!("Cannot list the tasks: {e}")),
            }
        });
    });

    let libraries = move || store.config.with(|c| c.roots.clone());
    let select = move |label: &'static str, all: &'static str, value: Signal<String>, options: Signal<Vec<(String, String)>>, set: fn(&mut TaskFilter, String)| {
        view! {
            <label class="task-filter">
                <span>{label}</span>
                <select prop:value=move || value.get() on:change=move |ev| {
                    let v = event_target_value(&ev);
                    filter.update(|f| set(f, v));
                }>
                    {move || {
                        let now = value.get();
                        let mut list = options.get();
                        // Keep the chosen one there although it has no tasks any more.
                        if !now.is_empty() && !list.iter().any(|(v, _)| *v == now) {
                            list.push((now.clone(), now.clone()));
                        }
                        std::iter::once((String::new(), all.to_string()))
                            .chain(list)
                            .map(|(v, name)| {
                                let on = v == now;
                                view! { <option value=v selected=on>{name}</option> }
                            })
                            .collect_view()
                    }}
                </select>
            </label>
        }
    };
    let names = |v: Vec<String>| v.into_iter().map(|x| (x.clone(), x)).collect::<Vec<_>>();

    view! {
        <div class="tasks-page">
            <div class="task-bar">
                <div class="task-tabs" role="tablist" aria-label="Tasks by date">
                    {Bucket::ALL.into_iter().map(|b| view! {
                        <button role="tab" class="btn small" class:active=move || filter.with(|f| f.bucket == b)
                            aria-selected=move || filter.with(|f| f.bucket == b).to_string()
                            on:click=move |_| filter.update(|f| f.bucket = b)>
                            {b.label()}
                            <span class="task-count">{move || data.with(|d| d.as_ref().map(|l| l.counts[b as usize]))}</span>
                        </button>
                    }).collect_view()}
                </div>
                {select("Library", "All libraries",
                    Signal::derive(move || filter.with(|f| f.root.map(|r| r.to_string()).unwrap_or_default())),
                    Signal::derive(move || libraries().into_iter().map(|r| (r.id.to_string(), r.name)).collect()),
                    |f, v| { f.root = v.parse().ok(); f.folder.clear(); })}
                {select("Folder", "All folders",
                    Signal::derive(move || filter.with(|f| f.folder.clone())),
                    Signal::derive(move || data.with(|d| names(d.as_ref().map(|l| l.folders.clone()).unwrap_or_default()))),
                    |f, v| f.folder = v)}
                {select("Tag", "All tags",
                    Signal::derive(move || filter.with(|f| f.tag.clone())),
                    Signal::derive(move || data.with(|d| names(d.as_ref().map(|l| l.tags.clone()).unwrap_or_default()))),
                    |f, v| f.tag = v)}
            </div>
            {move || {
                let Some(list) = data.get() else { return view! { <p class="muted">"Loading\u{2026}"</p> }.into_any() };
                if list.tasks.is_empty() {
                    return view! { <p class="muted">"No tasks here. A task is a line such as \u{201c}- [ ] Call Sam \u{1f4c5} 2026-01-31\u{201d} in a Markdown note."</p> }.into_any();
                }
                let total = list.counts[filter.with_untracked(|f| f.bucket) as usize];
                let shown = list.tasks.len();
                let day = today.get_untracked();
                view! {
                    {(total > shown).then(|| view! { <p class="muted">{format!("Showing {shown} of {total} tasks. Narrow the list with the filters.")}</p> })}
                    <ul class="task-list">{list.tasks.into_iter().map(|t| row(store, t, &day, rev)).collect_view()}</ul>
                }.into_any()
            }}
        </div>
    }
}

/// "December 2026", or the dates of a week.
fn title(shown: &str, week: bool) -> String {
    if week {
        let days = week_days(shown);
        return match (days.first(), days.last()) {
            (Some(a), Some(b)) => format!("{a} to {b}"),
            _ => String::new(),
        };
    }
    let month: usize = shown.get(5..7).and_then(|m| m.parse().ok()).unwrap_or(1);
    format!("{} {}", MONTHS[(month - 1).min(11)], shown.get(..4).unwrap_or(""))
}

#[component]
pub fn CalendarView() -> impl IntoView {
    let store = use_store();
    let today = today_signal();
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
                Ok(d) => data.set(d),
                Err(e) => toast_err(format!("Cannot load the calendar: {e}")),
            }
        });
    });
    let step = move |delta: i64| {
        shown.update(|s| *s = if week.get_untracked() { add_days(s, 7 * delta) } else { add_months(s, delta) });
    };

    view! {
        <div class="tasks-page">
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
            </div>
            {move || {
                let left = data.with(|d| d.left_out);
                (left > 0).then(|| view! { <p class="muted">{format!("Only the first {TASK_LIMIT} tasks are shown; {left} more are due in this time.")}</p> })
            }}
            <div class="cal" class:week=move || week.get()>
                {WEEKDAYS.into_iter().map(|d| view! { <div class="cal-weekday">{d}</div> }).collect_view()}
                {move || {
                    let data = data.get();
                    let (now, is_week, month) = (today.get(), week.get(), shown.get());
                    days.get().into_iter().map(|date| {
                        let tasks: Vec<TaskItem> = data.tasks.iter().filter(|t| t.task.due.as_deref() == Some(date.as_str())).cloned().collect();
                        let notes: Vec<DailyNote> = data.daily.iter().filter(|d| d.date == date).cloned().collect();
                        day_cell(store, date, tasks, notes, &now, is_week, &month, (shown, week), rev)
                    }).collect_view()
                }}
            </div>
        </div>
    }
}

#[allow(clippy::too_many_arguments)]
fn day_cell(
    store: Store,
    date: String,
    tasks: Vec<TaskItem>,
    notes: Vec<DailyNote>,
    today: &str,
    is_week: bool,
    month: &str,
    (shown, week): (RwSignal<String>, RwSignal<bool>),
    rev: RwSignal<u64>,
) -> impl IntoView {
    let number = date.get(8..).unwrap_or("").trim_start_matches('0').to_string();
    let outside = !is_week && date.get(..7) != month.get(..7);
    let max = if is_week { tasks.len() } else { PER_DAY };
    let more = tasks.len().saturating_sub(max);
    let several = notes.len() > 1;
    let cell_note = notes.first().map(|n| (n.root, n.path.clone()));
    let has_note = cell_note.is_some();
    let (is_today, day) = (date == today, date.clone());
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
                <span class="cal-number" title=date.clone()>{number}</span>
                {notes.into_iter().map(|n| {
                    let label = if several { n.library.clone() } else { "Daily note".to_string() };
                    let title = format!("Open {} in {}", n.path, n.library);
                    view! { <button class="cal-note" title=title on:click=move |_| store.open_note(n.root, n.path.clone())>{label}</button> }
                }).collect_view()}
            </div>
            <ul>
                {tasks.into_iter().take(max).map(|t| {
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
                                    let (task, on) = (tick.clone(), event_target_checked(&ev));
                                    spawn(async move {
                                        if let Err(e) = edit(task, TaskChange::Checked(on)).await {
                                            toast_err(e);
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
                }).collect_view()}
            </ul>
            {(more > 0).then(|| view! {
                <button class="cal-more" on:click=move |_| { shown.set(day.clone()); week.set(true); }>{format!("+{more} more")}</button>
            })}
        </div>
    }
}
