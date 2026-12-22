//! The Tasks and Calendar pages: the `- [ ]` lines of every library.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use leptos::prelude::*;
use notedeck_types::google::{GoogleTask, GoogleTaskList};
use notedeck_types::{
    add_days, add_months, day_number, month_days, week_days, Bucket, CalendarData, DailyNote, TaskChange, TaskFilter, TaskItem,
    TaskList, TaskRef, TASK_LIMIT,
};
use serde_json::json;

use crate::dialogs::{prompt_try, Field};
use crate::google_tasks as google;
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

    pub fn open_note(self, root: u32, path: String) {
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

/// A line of the list: a task of a note, or one that is only in Google.
#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Note(TaskItem),
    Google(GoogleTask),
}

/// What picks a note task for sending.
type Picked = (u32, String, u32, String);

fn picked(item: &TaskItem) -> Picked {
    (item.root, item.path.clone(), item.task.line, item.task.raw.clone())
}

fn label_of(text: &str) -> String {
    if text.is_empty() { "(empty task)".to_string() } else { text.to_string() }
}

/// Why a task can't be picked for sending.
fn unsendable(item: &TaskItem) -> Option<&'static str> {
    if !item.editable {
        Some("SSH library: this task can\u{2019}t be sent to Google yet")
    } else {
        item.linked.then_some("Already synced with Google")
    }
}

fn g_mark(title: &'static str) -> impl IntoView {
    view! { <span class="g-mark" role="img" title=title aria-label=title>"G"</span> }
}

/// Note tasks and Google tasks in one order: by date, or the latest done first.
fn merged(list: &TaskList, google: &GoogleTaskList, bucket: Bucket) -> Vec<Entry> {
    let mut all: Vec<Entry> =
        list.tasks.iter().cloned().map(Entry::Note).chain(google.tasks.iter().cloned().map(Entry::Google)).collect();
    if google.tasks.is_empty() {
        return all;
    }
    // Stable, so each side keeps its own order.
    if bucket == Bucket::Done {
        all.sort_by_key(|e| {
            std::cmp::Reverse(match e {
                Entry::Note(t) => t.task.done.clone(),
                Entry::Google(_) => None,
            })
        });
    } else {
        all.sort_by_key(|e| match e {
            Entry::Note(t) => (t.task.due.is_none() && t.task.scheduled.is_none(), t.task.due.clone().or_else(|| t.task.scheduled.clone())),
            Entry::Google(t) => (t.due.is_none(), t.due.clone()),
        });
    }
    all
}

#[derive(Clone, Copy)]
struct Page {
    store: Store,
    rev: RwSignal<u64>,
    /// Google Tasks is connected.
    google: Memo<bool>,
    selecting: RwSignal<bool>,
    selected: RwSignal<HashSet<Picked>>,
}

/// One task: checkbox, text, tags, date and where it is.
fn row(page: Page, item: TaskItem, today: &str) -> impl IntoView {
    let Page { store, rev, google, selecting, selected } = page;
    let task = item.task.clone();
    let (tick, date, open) = (item.reference(), item.reference(), item.reference());
    let (checked, editable, linked) = (task.checked, item.editable, item.linked);
    let overdue = !checked && task.due.as_deref().is_some_and(|d| d < today);
    let due = task.due.clone();
    let due_label = match (&task.due, &task.scheduled, &task.done) {
        _ if checked && task.done.is_some() => format!("done {}", task.done.as_deref().unwrap_or("")),
        (Some(d), _, _) => format!("due {d}"),
        (None, Some(s), _) => format!("scheduled {s}"),
        _ => "add date".to_string(),
    };
    let label = label_of(&task.text);
    let place = format!("{} \u{b7} {}:{}", item.library, item.path, task.line);
    let aria = format!("Done: {label}");
    let key = picked(&item);
    let (is_picked, pick_key) = (key.clone(), key);
    let blocked = unsendable(&item);
    let (send_ref, send_label, unlink) = (item.reference(), label.clone(), item.reference());
    let pick_label = format!("Select: {label}");
    let chosen = move || selecting.get() && selected.with(|s| s.contains(&is_picked));
    let is_chosen = chosen.clone();
    view! {
        <li class="task-row" class:done=checked class:picked=is_chosen>
            {move || if selecting.get() {
                let (chosen, key) = (chosen.clone(), pick_key.clone());
                view! {
                    <input type="checkbox" class="g-pick" aria-label=pick_label.clone() title=blocked.unwrap_or("Select to send to Google")
                        disabled=blocked.is_some() prop:checked=chosen
                        on:change=move |ev| {
                            let on = event_target_checked(&ev);
                            selected.update(|s| {
                                if on { s.insert(key.clone()); } else { s.remove(&key); }
                            });
                        }/>
                }.into_any()
            } else {
                let tick = tick.clone();
                view! {
                    <input type="checkbox" aria-label=aria.clone() prop:checked=checked disabled=!editable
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
                }.into_any()
            }}
            <button class="task-text" title="Open the note at this line"
                on:click=move |_| store.open_task(open.root, open.path.clone(), open.line)>
                <span class="task-label">{label}</span>
                <span class="task-place">{place}</span>
            </button>
            {move || (google.get() && linked).then(|| {
                let unlink = unlink.clone();
                view! {
                    {g_mark("Synced with Google")}
                    <button class="task-act" on:click=move |_| spawn(google::stop_syncing(unlink.clone()))>"Stop syncing"</button>
                }
            })}
            {move || (google.get() && !linked && !selecting.get()).then(|| {
                let (task, label) = (send_ref.clone(), send_label.clone());
                let busy = google::sending();
                view! {
                    <button class="task-act" disabled=move || !editable || busy.get()
                        title=if editable { "Copy this task to Google Tasks and keep both the same" } else { "SSH library: this task can\u{2019}t be sent to Google yet" }
                        on:click=move |_| {
                            let (task, label) = (task.clone(), label.clone());
                            spawn(async move {
                                google::send(vec![task], vec![label]).await;
                            });
                        }>"Send to Google"</button>
                }
            })}
            <button class="task-date" class:overdue=overdue disabled=!editable
                title=if editable { "Change the due date" } else { NOT_HERE }
                on:click=move |_| change_date(date.clone(), due.clone(), rev)>{due_label}</button>
        </li>
    }
}

/// A task that is only in Google: the list's name stands where a note path would.
fn google_row(page: Page, t: GoogleTask, today: &str) -> impl IntoView {
    let Page { store, selecting, .. } = page;
    let checked = t.checked;
    let overdue = !checked && t.due.as_deref().is_some_and(|d| d < today);
    let label = label_of(&t.title);
    let due_label = t.due.as_ref().map_or_else(|| "add date".to_string(), |d| format!("due {d}"));
    let place = format!("Google \u{b7} {}{}", t.list, if t.waiting { " \u{b7} not sent yet" } else { "" });
    let aria = format!("Done: {label}");
    let (tick, date, add, menu, context) = (t.id.clone(), t.clone(), t.id.clone(), t.clone(), t.clone());
    view! {
        <li class="task-row google" class:done=checked on:contextmenu=move |ev| google::task_menu(store, context.clone(), &ev)>
            {move || if selecting.get() {
                view! { <input type="checkbox" class="g-pick" disabled=true aria-label="Already in Google" title="Already in Google"/> }.into_any()
            } else {
                let (id, aria) = (tick.clone(), aria.clone());
                view! {
                    <input type="checkbox" aria-label=aria prop:checked=checked
                        on:change=move |ev| google::tick(id.clone(), event_target(&ev))/>
                }.into_any()
            }}
            <div class="task-text plain">
                <span class="task-label">{label}</span>
                <span class="task-place">{place}</span>
            </div>
            {g_mark("Only in Google")}
            <button class="task-act" title="Write this task into today\u{2019}s daily note"
                on:click=move |_| google::add_to_today(store, add.clone())>"Add to note"</button>
            <button class="task-act more" aria-label="More actions" title="More actions" aria-haspopup="menu"
                on:click=move |ev| google::task_menu(store, menu.clone(), &ev)>"\u{22ef}"</button>
            <button class="task-date" class:overdue=overdue title="Change the due date"
                on:click=move |_| google::change_date(date.clone())>{due_label}</button>
        </li>
    }
}

#[component]
pub fn TasksView() -> impl IntoView {
    let store = use_store();
    let today = today_signal();
    google::watch();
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
                Ok(l) => {
                    if data.with_untracked(|d| d.as_ref() != Some(&l)) {
                        data.set(Some(l));
                    }
                }
                Err(e) => toast_err(format!("Cannot list the tasks: {e}")),
            }
        });
    });

    // The Google side: none of it until Tasks is connected.
    let on = Memo::new(move |_| google::tasks_on());
    let only = RwSignal::new(GoogleTaskList::default());
    let google_rev = google::rev();
    let only_asked = StoredValue::new(0u64);
    let changed = google_rev.clone();
    Effect::new(move |_| {
        changed.track();
        rev.track();
        store.index_rev.track();
        let mut f = filter.get();
        f.today = today.get();
        let seq = only_asked.get_value() + 1;
        only_asked.set_value(seq);
        if !on.get() {
            if only.with_untracked(|o| *o != GoogleTaskList::default()) {
                only.set(GoogleTaskList::default());
            }
            return;
        }
        spawn(async move {
            google::reload_sync().await;
            let got = invoke::<_, GoogleTaskList>("google_only_tasks", &json!({ "filter": f })).await;
            if only_asked.try_get_value() != Some(seq) {
                return;
            }
            match got {
                Ok(l) => {
                    if only.with_untracked(|o| *o != l) {
                        only.set(l);
                    }
                }
                Err(e) => toast_err(format!("Cannot list the Google tasks: {e}")),
            }
        });
    });
    // A task that was added to a note, or unlinked, changes what the note list says about it.
    Effect::new(move |before: Option<()>| {
        google_rev.track();
        if before.is_some() {
            rev.update(|r| *r += 1);
        }
    });

    let selecting = RwSignal::new(false);
    let selected = RwSignal::new(HashSet::<Picked>::new());
    let page = Page { store, rev, google: on, selecting, selected };
    let entries = Memo::new(move |_| {
        let bucket = filter.with(|f| f.bucket);
        data.with(|d| d.as_ref().map(|l| only.with(|o| merged(l, o, bucket)))).unwrap_or_default()
    });
    // Only what is shown stays selected. A line that moved is found again by its text.
    Effect::new(move |_| {
        entries.with(|all| {
            let old = selected.get_untracked();
            if old.is_empty() {
                return;
            }
            let notes: Vec<&TaskItem> = all
                .iter()
                .filter_map(|e| match e {
                    Entry::Note(t) if unsendable(t).is_none() => Some(t),
                    _ => None,
                })
                .collect();
            let new: HashSet<Picked> = old
                .iter()
                .filter_map(|k| {
                    if notes.iter().any(|t| picked(t) == *k) {
                        return Some(k.clone());
                    }
                    let mut same = notes.iter().filter(|t| (t.root, &t.path, &t.task.raw) == (k.0, &k.1, &k.3));
                    same.next().filter(|_| same.next().is_none()).map(|t| picked(t))
                })
                .collect();
            if new != old {
                selected.set(new);
            }
        });
    });
    Effect::new(move |_| {
        if !on.get() {
            selecting.set(false);
        }
    });
    let sendable = move || {
        entries.with(|all| {
            all.iter()
                .filter_map(|e| match e {
                    Entry::Note(t) if unsendable(t).is_none() => Some(t.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
    };
    let send_selected = move |_| {
        let chosen: Vec<TaskItem> = sendable().into_iter().filter(|t| selected.with_untracked(|s| s.contains(&picked(t)))).collect();
        let refs = chosen.iter().map(TaskItem::reference).collect();
        let labels = chosen.iter().map(|t| label_of(&t.task.text)).collect();
        spawn(async move {
            if google::send(refs, labels).await {
                let _ = selecting.try_set(false);
                let _ = selected.try_set(HashSet::new());
            }
        });
    };
    let total = move |b: Bucket| data.with(|d| d.as_ref().map(|l| l.counts[b as usize] + only.with(|o| o.counts[b as usize])));
    // Loading, nothing there, or a list: only a change of this rebuilds what is around the rows.
    let shows = Memo::new(move |_| match data.with(Option::is_some) {
        false => 0,
        true => 1 + u8::from(entries.with(|e| !e.is_empty())),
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
            {move || on.get().then(|| view! { <google::SyncLine/> })}
            <div class="task-bar">
                <div class="task-tabs" role="tablist" aria-label="Tasks by date">
                    {Bucket::ALL.into_iter().map(|b| view! {
                        <button role="tab" class="btn small" class:active=move || filter.with(|f| f.bucket == b)
                            aria-selected=move || filter.with(|f| f.bucket == b).to_string()
                            on:click=move |_| filter.update(|f| f.bucket = b)>
                            {b.label()}
                            <span class="task-count">{move || total(b)}</span>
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
                {move || on.get().then(|| view! {
                    <button class="btn small" id="google-select" class:active=move || selecting.get() aria-pressed=move || selecting.get().to_string()
                        on:click=move |_| {
                            selected.set(HashSet::new());
                            selecting.update(|s| *s = !*s);
                        }>"Select"</button>
                })}
            </div>
            {move || selecting.get().then(|| {
                let busy = google::sending();
                let busy2 = busy.clone();
                let count = move || selected.with(HashSet::len);
                view! {
                    <div class="g-select" role="toolbar" aria-label="Send tasks to Google">
                        <label>
                            <input type="checkbox" id="google-select-all" disabled=move || sendable().is_empty()
                                prop:checked=move || { let all = sendable(); !all.is_empty() && selected.with(|s| all.iter().all(|t| s.contains(&picked(t)))) }
                                on:change=move |ev| {
                                    let all = if event_target_checked(&ev) { sendable().iter().map(picked).collect() } else { HashSet::new() };
                                    selected.set(all);
                                }/>
                            "Select all shown"
                        </label>
                        <button class="btn small primary" id="google-send" disabled=move || count() == 0 || busy.get() on:click=send_selected>
                            {move || if busy2.get() { "Sending\u{2026}".to_string() } else { format!("Send {} to Google", count()) }}
                        </button>
                        <button class="btn small" on:click=move |_| { selecting.set(false); selected.set(HashSet::new()); }>"Cancel"</button>
                    </div>
                }
            })}
            {move || match shows.get() {
                0 => view! { <p class="muted">"Loading\u{2026}"</p> }.into_any(),
                1 => view! { <p class="muted">"No tasks here. A task is a line such as \u{201c}- [ ] Call Sam \u{1f4c5} 2026-01-31\u{201d} in a Markdown note."</p> }.into_any(),
                _ => view! {
                    {move || {
                        let all = total(filter.with(|f| f.bucket)).unwrap_or(0);
                        let shown = entries.with(Vec::len);
                        (all > shown).then(|| view! { <p class="muted">{format!("Showing {shown} of {all} tasks. Narrow the list with the filters.")}</p> })
                    }}
                    <ul class="task-list">
                        <For each=move || {
                                let day = today.get();
                                entries.get().into_iter().map(|e| (day.clone(), e)).collect::<Vec<_>>()
                            }
                            key=|(day, e)| format!("{day}{e:?}")
                            children=move |(day, e)| match e {
                                Entry::Note(t) => row(page, t, &day).into_any(),
                                Entry::Google(t) => google_row(page, t, &day).into_any(),
                            }/>
                    </ul>
                }.into_any(),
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
    Effect::new(move |before: Option<()>| {
        google_rev.track();
        if before.is_some() {
            rev.update(|r| *r += 1);
        }
    });
    let step = move |delta: i64| {
        shown.update(|s| *s = if week.get_untracked() { add_days(s, 7 * delta) } else { add_months(s, delta) });
    };

    view! {
        <div class="tasks-page">
            {move || on.get().then(|| view! { <google::SyncLine/> })}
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
                    let only = only.get();
                    let (now, is_week, month) = (today.get(), week.get(), shown.get());
                    days.get().into_iter().map(|date| {
                        let tasks: Vec<TaskItem> = data.tasks.iter().filter(|t| t.task.due.as_deref() == Some(date.as_str())).cloned().collect();
                        let notes: Vec<DailyNote> = data.daily.iter().filter(|d| d.date == date).cloned().collect();
                        let google: Vec<GoogleTask> = only.iter().filter(|t| t.due.as_deref() == Some(date.as_str())).cloned().collect();
                        day_cell(store, date, (tasks, google), notes, &now, is_week, &month, (shown, week), rev)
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
    (tasks, google): (Vec<TaskItem>, Vec<GoogleTask>),
    notes: Vec<DailyNote>,
    today: &str,
    is_week: bool,
    month: &str,
    (shown, week): (RwSignal<String>, RwSignal<bool>),
    rev: RwSignal<u64>,
) -> impl IntoView {
    let number = date.get(8..).unwrap_or("").trim_start_matches('0').to_string();
    let outside = !is_week && date.get(..7) != month.get(..7);
    let all = tasks.len() + google.len();
    let max = if is_week { all } else { PER_DAY };
    let more = all.saturating_sub(max);
    let google_max = max.saturating_sub(tasks.len());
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
                }).collect_view()}
                {google.into_iter().take(google_max).map(|t| google_item(store, t)).collect_view()}
            </ul>
            {(more > 0).then(|| view! {
                <button class="cal-more" on:click=move |_| { shown.set(day.clone()); week.set(true); }>{format!("+{more} more")}</button>
            })}
        </div>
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
