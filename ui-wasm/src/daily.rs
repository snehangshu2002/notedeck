//! Daily note, templates and quick capture in the UI. Files are made and appended to by the
//! backend; here are the commands, the capture window, its settings, and how an open editor
//! takes over a captured line without losing what was typed.

use std::cell::RefCell;
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::daily::{editor_len, merge_capture, CaptureNotice, Expanded, NoteRef, Template};
use notedeck_types::{Config, TextFile};
use serde_json::json;
use wasm_bindgen::{JsCast, JsValue};

use crate::dialogs::{modal, toast, Btn, Choice, ModalSpec};
use crate::settings::{choice_seg, SetRow};
use crate::state::{use_store, Current, Store};
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::util::{base_name, storage_get, storage_set};
use crate::viewers::disk::Disk;
use crate::viewers::editor_bridge::EditorHandle;
use crate::viewers::{LocalFuture, ViewerCtx};

/// The Markdown, text, HTML or LaTeX editor on screen.
struct Active {
    root: u32,
    path: Rc<dyn Fn() -> String>,
    disk: Rc<Disk>,
    ed: EditorHandle,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
    /// Where the cursor goes when the editor of a new note opens: (library, path, position).
    static CURSOR: RefCell<Option<(u32, String, usize)>> = const { RefCell::new(None) };
}

fn set_cursor(ed: &EditorHandle, at: usize) {
    ed.restore_view(&json!({ "anchor": at, "head": at }));
}

/// Every text editor calls this once mounted.
pub fn editor_mounted(root: u32, path: Rc<dyn Fn() -> String>, disk: Rc<Disk>, ed: EditorHandle) {
    let cursor = CURSOR.with(|c| c.borrow_mut().take_if(|(r, p, _)| *r == root && *p == path()));
    if let Some((_, _, at)) = cursor {
        set_cursor(&ed, at);
    }
    ACTIVE.with(|a| *a.borrow_mut() = Some(Active { root, path, disk, ed }));
}

/// The editor of the file being shown, if it can be written in.
pub(crate) fn active_editor(store: Store) -> Option<(EditorHandle, String)> {
    ACTIVE.with(|a| {
        let a = a.borrow();
        let a = a.as_ref()?;
        let path = (a.path)();
        // `view_state` is None once the editor is gone.
        (store.edit.get_untracked() && store.is_current(a.root, &path) && a.disk.editable() && a.ed.view_state().is_some())
            .then(|| (a.ed.clone(), path))
    })
}

/// For `DiskApi::absorb`: when all that changed on disk is that captured lines were added, add
/// them to the editor's text too, so neither they nor what was typed is lost.
pub fn absorber(
    ctx: &ViewerCtx,
    disk: Rc<Disk>,
    path: Rc<RefCell<String>>,
    original: Rc<RefCell<String>>,
    ed: EditorHandle,
) -> Rc<dyn Fn() -> LocalFuture<bool>> {
    let (root, on_dirty) = (ctx.root, ctx.on_dirty.clone());
    Rc::new(move || {
        let (disk, path, original, ed, on_dirty) = (disk.clone(), path.clone(), original.clone(), ed.clone(), on_dirty.clone());
        Box::pin(async move {
            let _turn = disk.turn().await;
            if !disk.editable() {
                return false;
            }
            let args = json!({ "root": root, "path": path.borrow().clone() });
            let Ok(file) = invoke::<_, TextFile>("read_text", &args).await else { return false };
            if file.version == disk.version() || ed.view_state().is_none() {
                return false;
            }
            // Read after the wait, so nothing typed meanwhile is missed.
            let merged = merge_capture(&original.borrow(), &file.text, &ed.get_value());
            let Some(merged) = merged else { return false };
            let theirs = file.text.replace("\r\n", "\n");
            disk.accept(file.version);
            ed.set_value(&merged, true);
            let dirty = merged != theirs;
            *original.borrow_mut() = theirs;
            on_dirty(dirty);
            true
        })
    })
}

async fn reload_config(store: Store) {
    if let Ok(cfg) = invoke::<_, Config>("get_config", &NoArgs {}).await {
        store.config.set(cfg);
    }
}

async fn set_setting(store: Store, key: &str, value: String) -> bool {
    let done = invoke_unit("set_daily_setting", &json!({ "key": key, "value": value })).await;
    if let Err(e) = &done {
        toast(e, "error");
    }
    reload_config(store).await;
    done.is_ok()
}

/// With several libraries and none chosen for daily notes, ask. False when there is none to use.
async fn choose_library(store: Store) -> bool {
    let (chosen, roots) = store.config.with_untracked(|c| (c.daily_root, c.roots.clone()));
    if roots.iter().any(|r| r.id == chosen) || roots.len() == 1 && chosen == 0 {
        return true;
    }
    if roots.is_empty() {
        toast("Add a folder to NoteDeck first, then daily notes go there", "info");
        return false;
    }
    let mut spec = ModalSpec::new("Where do daily notes go?");
    spec.message = "Quick capture uses this folder too. It can be changed in Settings.".into();
    spec.choices = roots.iter().map(|r| Choice { label: r.name.clone(), hint: String::new(), value: r.id.to_string() }).collect();
    spec.buttons = vec![Btn::cancel()];
    match modal(spec).await {
        Some(r) => set_setting(store, "dailyRoot", r.button).await,
        None => false,
    }
}

impl Store {
    /// A library for new notes is there, asking for one if need be.
    pub async fn choose_library(self) -> bool {
        choose_library(self).await
    }

    /// Open a note the backend found or made, in the editor.
    pub async fn open_note_ref(self, note: NoteRef) {
        self.load_tree(note.root).await;
        self.reveal_in_tree(note.root, &note.path);
        self.pin_tab(note.root, &note.path);
        CURSOR.with(|c| *c.borrow_mut() = note.cursor.map(|at| (note.root, note.path.clone(), at)));
        self.open_entry(note.root, &note.path, Some(true)).await;
    }

    pub async fn open_today(self) {
        if !choose_library(self).await {
            return;
        }
        match invoke::<_, NoteRef>("daily_today", &NoArgs {}).await {
            Ok(note) => self.open_note_ref(note).await,
            Err(e) => toast(format!("Cannot open today's note: {e}"), "error"),
        }
    }

    pub async fn quick_capture(self) {
        if choose_library(self).await {
            if let Err(e) = invoke_unit("capture_open", &NoArgs {}).await {
                toast(e, "error");
            }
        }
    }

    pub async fn insert_template(self) {
        if active_editor(self).is_none() {
            let how = self.key_of_untracked("view-edit").map(|k| format!(" ({k})")).unwrap_or_default();
            toast(format!("Open a note in the editor first{how}"), "info");
            return;
        }
        let list = match invoke::<_, Vec<Template>>("daily_templates", &NoArgs {}).await {
            Ok(l) => l,
            Err(e) => return toast(e, "error"),
        };
        if list.is_empty() {
            let folder = self.config.with_untracked(|c| c.template_folder.clone());
            return toast(format!("No templates yet: put notes in the \u{201c}{folder}\u{201d} folder (Settings \u{203a} Daily notes)"), "info");
        }
        let mut spec = ModalSpec::new("Insert template");
        spec.choices = list.into_iter().map(|t| Choice { label: t.name, hint: String::new(), value: t.path }).collect();
        spec.buttons = vec![Btn::cancel()];
        let Some(choice) = modal(spec).await else { return };
        let Some((_, path)) = active_editor(self) else { return };
        let name = base_name(&path);
        let title = name.rsplit_once('.').map_or(name, |(s, _)| s);
        let args = json!({ "template": choice.button, "title": title });
        let new = match invoke::<_, Expanded>("daily_expand", &args).await {
            Ok(n) => n,
            Err(e) => return toast(e, "error"),
        };
        let Some((ed, _)) = active_editor(self) else { return };
        let at = ed.view_state().and_then(|v| Some(v.get("anchor")?.as_u64()?.min(v.get("head")?.as_u64()?) as usize));
        let text = new.text.replace("\r\n", "\n");
        debug_assert!(new.cursor.is_none_or(|c| c <= editor_len(&text)));
        ed.replace_selection(&text);
        if let (Some(at), Some(cursor)) = (at, new.cursor) {
            set_cursor(&ed, at + cursor);
        }
        ed.focus();
    }

    /// A captured line was written (or is waiting): say so, and show it in the open file.
    fn on_captured(self, n: CaptureNotice) {
        let main = crate::tauri::window_target().is_none();
        if let Some(e) = n.error {
            if main {
                toast(format!("A quick capture is not added yet, its text is kept: {e}"), "error");
            }
            return;
        }
        if main {
            toast(format!("Added to {}", base_name(&n.path)), "info");
        }
        spawn_local(async move {
            self.load_tree(n.root).await;
            // While a version is being restored the editor is about to be loaded again anyway.
            if !self.is_current(n.root, &n.path) || crate::versions::restoring() {
                return;
            }
            match self.viewer.get_value().and_then(|v| v.disk) {
                // Co-edited (SSH): the line goes into the shared text right away, for everyone.
                Some(api) if api.disk.shared => {
                    if let Some(absorb) = api.absorb {
                        absorb().await;
                    }
                }
                Some(_) => self.load_outside_change().await,
                None if !self.dirty.get_untracked() => self.rerender_view(),
                None => {}
            }
        });
    }

    /// Called once per window from `init`.
    pub async fn listen_daily(self) {
        let _ = crate::tauri::listen("captured", move |p: JsValue| {
            if let Ok(n) = serde_wasm_bindgen::from_value::<CaptureNotice>(p) {
                self.on_captured(n);
            }
        })
        .await;
        if crate::tauri::window_target().is_some() {
            return;
        }
        let _ = crate::tauri::listen("daily-open-today", move |_| spawn_local(self.open_today())).await;
        let _ = crate::tauri::listen("open-paths", move |_| {
            spawn_local(async move {
                self.open_asked().await;
            })
        })
        .await;
        for n in invoke::<_, Vec<CaptureNotice>>("capture_status", &NoArgs {}).await.unwrap_or_default() {
            self.on_captured(n);
        }
    }
}

/// True in the quick capture window.
pub fn is_capture_window() -> bool {
    js_sys::Reflect::get(&js_sys::global(), &"__ND_CAPTURE".into()).is_ok_and(|v| v.is_truthy())
}

fn close_window() {
    let api = js_sys::Reflect::get(&js_sys::global(), &"__TAURI__".into()).and_then(|t| js_sys::Reflect::get(&t, &"window".into()));
    let window = api.ok().and_then(|api| crate::util::js_call(&api, "getCurrentWindow", &[]));
    if let Some(w) = window {
        crate::util::js_call(&w, "destroy", &[]);
    }
}

/// What was typed but not added survives closing the window.
const DRAFT: &str = "ndCaptureDraft";

/// The whole page of the quick capture window.
#[component]
pub fn CaptureApp() -> impl IntoView {
    let store = Store::new();
    provide_context(store);
    let text = RwSignal::new(storage_get(DRAFT).unwrap_or_default());
    let status = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    spawn_local(async move {
        reload_config(store).await;
        store.apply_theme();
    });
    let target = move || {
        store.config.with(|c| if c.capture_target == "inbox" { c.inbox_file.clone() } else { "today\u{2019}s note".into() })
    };
    let submit = move || {
        let line = text.get_untracked();
        if line.trim().is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match invoke::<_, String>("capture_submit", &json!({ "text": line })).await {
                // "!reason": the text is stored and will be added later.
                Ok(done) => {
                    text.set(String::new());
                    storage_set(DRAFT, "");
                    match done.strip_prefix('!') {
                        Some(why) => status.set(format!("Not added yet: {why}. Your text is kept and will be added later.")),
                        None => close_window(),
                    }
                }
                Err(e) => status.set(e),
            }
            busy.set(false);
        });
    };
    let area = NodeRef::<leptos::html::Textarea>::new();
    area.on_load(|el| {
        let _ = el.unchecked_ref::<web_sys::HtmlElement>().focus();
    });
    let keys = move |e: web_sys::KeyboardEvent| {
        if e.key() == "Escape" {
            e.prevent_default();
            close_window();
        } else if e.key() == "Enter" && !e.shift_key() && !e.is_composing() {
            e.prevent_default();
            submit();
        }
    };
    // On the window: after a click beside the text box nothing in the page has the focus.
    let listener = leptos::leptos_dom::helpers::window_event_listener(leptos::ev::keydown, keys);
    on_cleanup(move || listener.remove());
    view! {
        <div class="capture">
            <p class="muted">"Add to "{target}</p>
            <textarea node_ref=area aria-label="Text to add" placeholder="Type, then press Enter (Shift+Enter: new line)"
                prop:value=move || text.get()
                on:input=move |e| {
                    let v = event_target_value(&e);
                    storage_set(DRAFT, &v);
                    text.set(v);
                }></textarea>
            <p class="capture-status" role="status">{move || status.get()}</p>
            <div class="capture-actions">
                <button class="btn" on:click=move |_| close_window()>"Close"</button>
                <button class="btn primary" disabled=move || busy.get() || text.with(|t| t.trim().is_empty()) on:click=move |_| submit()>"Add"</button>
            </div>
        </div>
    }
}

/// A text setting, saved when the field is left or Enter is pressed.
#[component]
fn TextSetting(label: &'static str, hint: &'static str, key: &'static str, value: fn(&Config) -> String) -> impl IntoView {
    let store = use_store();
    view! {
        <SetRow label=label hint=hint>
            <input type="text" aria-label=label prop:value=move || store.config.with(value) on:change=move |e| {
                let v = event_target_value(&e);
                spawn_local(async move {
                    set_setting(store, key, v).await;
                });
            }/>
        </SetRow>
    }
}

/// A select setting; `options` are (value, label).
#[component]
fn SelectSetting(
    label: &'static str,
    hint: &'static str,
    key: &'static str,
    value: fn(&Config) -> String,
    options: Signal<Vec<(String, String)>>,
) -> impl IntoView {
    let store = use_store();
    view! {
        <SetRow label=label hint=hint>
            <select aria-label=label on:change=move |e| {
                let v = event_target_value(&e);
                spawn_local(async move {
                    set_setting(store, key, v).await;
                });
            }>
                {move || {
                    let current = store.config.with(value);
                    options.get().into_iter().map(|(v, l)| view! { <option value=v.clone() selected=v == current>{l}</option> }).collect_view()
                }}
            </select>
        </SetRow>
    }
}

/// Settings \u{203a} Daily notes.
#[component]
pub fn DailyPage() -> impl IntoView {
    let store = use_store();
    let templates = templates_signal(store);
    let libraries = move |first: &'static str| {
        Signal::derive(move || {
            let mut out = vec![("0".to_string(), first.to_string())];
            out.extend(store.config.with(|c| c.roots.iter().map(|r| (r.id.to_string(), r.name.clone())).collect::<Vec<_>>()));
            out
        })
    };
    let template_options = Signal::derive(move || template_choices("None", templates.get(), store.config.with(|c| c.daily_template.clone())));
    view! {
        <SelectSetting label="Folder" hint="Daily notes and the inbox are in this folder." key="dailyRoot"
            value=|c| c.daily_root.to_string() options=libraries("Not chosen (the only one)")/>
        <TextSetting label="Daily notes subfolder" hint="Subfolder of the daily notes. Empty: the top of the folder." key="dailyFolder" value=|c| c.daily_folder.clone()/>
        <TextSetting label="File name" hint="YYYY, MM, DD, ddd, dddd, MMM, MMMM and - _ . , ( ) /" key="dailyFormat" value=|c| c.daily_format.clone()/>
        <h4>"Templates"</h4>
        <SelectSetting label="Templates are in" hint="The open folder that has the templates subfolder." key="templateRoot"
            value=|c| c.template_root.to_string() options=libraries("Same as daily notes")/>
        <TextSetting label="Templates folder" hint="Its files can be used for new notes. {{date}}, {{time}}, {{title}} and {{cursor}} are filled in."
            key="templateFolder" value=|c| c.template_folder.clone()/>
        <SelectSetting label="Daily note template" hint="Used when a daily note is created." key="dailyTemplate"
            value=|c| c.daily_template.clone() options=template_options/>
        <h4>"Quick capture"</h4>
        <SetRow label="Add lines to" hint="Also used by notedeck --capture \"text\" and the tray icon.">
            {choice_seg(
                "Add lines to",
                &[("daily", "Today\u{2019}s note"), ("inbox", "Inbox file")],
                move || store.config.with(|c| c.capture_target.clone()),
                move |v| spawn_local(async move {
                    set_setting(store, "captureTarget", v.to_string()).await;
                }),
            )}
        </SetRow>
        <TextSetting label="Inbox file" hint="A .md or .txt file in the folder of the daily notes." key="inboxFile" value=|c| c.inbox_file.clone()/>
        <h4>"Task reminder"</h4>
        <SetRow label="Daily task summary" hint="One desktop notification with the tasks that are due today or overdue, while NoteDeck is running.">
            {switch(store, "taskSummary", "Daily task summary", |c| c.task_summary)}
        </SetRow>
        <TextSetting label="Time of the summary" hint="24-hour time, for example 09:00." key="taskSummaryTime" value=|c| c.task_summary_time.clone()/>
        <TestReminder/>
    }
}

/// The templates of the templates folder, listed again when it or its library changes.
fn templates_signal(store: Store) -> RwSignal<Vec<Template>> {
    let templates = RwSignal::new(Vec::<Template>::new());
    let at = Memo::new(move |_| store.config.with(|c| (c.daily_root, c.template_root, c.template_folder.clone())));
    Effect::new(move |_| {
        at.track();
        spawn_local(async move {
            let list = invoke::<_, Vec<Template>>("daily_templates", &NoArgs {}).await.unwrap_or_default();
            let _ = templates.try_set(list);
        });
    });
    templates
}

/// "None" (or what stands for it), the templates, and the chosen one if it is gone.
fn template_choices(none: &str, list: Vec<Template>, current: String) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), none.to_string())];
    out.extend(list.into_iter().map(|t| (t.path, t.name)));
    if !out.iter().any(|(v, _)| *v == current) {
        out.push((current.clone(), format!("{current} (not found)")));
    }
    out
}

/// Settings \u{203a} Google, Calendar part: meeting notes and event reminders.
#[component]
pub fn MeetingSettings() -> impl IntoView {
    let store = use_store();
    let templates = templates_signal(store);
    // Meeting notes are Markdown.
    let options = Signal::derive(move || {
        let current = store.config.with(|c| c.meeting_template.clone());
        let mut list = templates.get();
        list.retain(|t| {
            let path = t.path.to_ascii_lowercase();
            path.ends_with(".md") || path.ends_with(".markdown")
        });
        template_choices("Built-in layout", list, current)
    });
    view! {
        <h4>"Meeting notes"</h4>
        <TextSetting label="Meeting notes subfolder" hint="Subfolder of new meeting notes, in the folder of the daily notes. Empty: the top of that folder. A meeting note holds the guests\u{2019} names or emails and the calendar\u{2019}s ID, so take care with a shared folder."
            key="meetingFolder" value=|c| c.meeting_folder.clone()/>
        <SelectSetting label="Template" hint="A Markdown template can use {{title}}, {{date}}, {{start}}, {{end}}, {{location}}, {{attendees}} and {{event_link}}."
            key="meetingTemplate" value=|c| c.meeting_template.clone() options=options/>
        <h4>"Reminders"</h4>
        <SetRow label="Event reminders" hint="Desktop notifications at the popup times set in Google Calendar, while NoteDeck is running.">
            {switch(store, "eventReminders", "Event reminders", |c| !c.event_reminders_off)}
        </SetRow>
        <TestReminder/>
    }
}

fn switch(store: Store, key: &'static str, label: &'static str, on: fn(&Config) -> bool) -> impl IntoView {
    choice_seg(
        label,
        &[("on", "On"), ("off", "Off")],
        move || if store.config.with(on) { "on".to_string() } else { "off".to_string() },
        move |v| spawn_local(async move {
            set_setting(store, key, v.to_string()).await;
        }),
    )
}

#[component]
fn TestReminder() -> impl IntoView {
    let busy = RwSignal::new(false);
    let result = RwSignal::new(None::<Result<String, String>>);
    let test = move |_| {
        busy.set(true);
        result.set(None);
        spawn_local(async move {
            let got = invoke::<_, String>("test_reminder", &NoArgs {}).await;
            let _ = busy.try_set(false);
            let _ = result.try_set(Some(got));
        });
    };
    view! {
        <div class="set-actions">
            <button class="btn small" id="test-reminder" disabled=move || busy.get() on:click=test>"Test reminder"</button>
        </div>
        {move || result.get().map(|r| match r {
            Ok(text) => view! { <p class="google-notice" id="test-reminder-result" role="status">{text}</p> }.into_any(),
            Err(e) => view! { <p class="google-notice error" id="test-reminder-result" role="alert">{e}</p> }.into_any(),
        })}
    }
}

/// Entries of the New File dialog for the templates: (kind value, label).
pub async fn template_kinds() -> Vec<(String, String)> {
    let list = invoke::<_, Vec<Template>>("daily_templates", &NoArgs {}).await.unwrap_or_default();
    list.into_iter().map(|t| (format!("tpl:{}", t.path), format!("Template: {}", t.name))).collect()
}

/// What the New File dialog does for one of `template_kinds`.
pub async fn create_from_template(root: u32, parent: &str, name: &str, template: &str) -> Result<String, String> {
    let args = json!({ "root": root, "parent": parent, "name": name, "template": template });
    let note = invoke::<_, NoteRef>("daily_create", &args).await?;
    CURSOR.with(|c| *c.borrow_mut() = note.cursor.map(|at| (note.root, note.path.clone(), at)));
    Ok(note.path)
}

/// Command ids of the search palette that belong here.
pub fn run_command(store: Store, id: &str) {
    match id {
        "today" => spawn_local(store.open_today()),
        "capture" => spawn_local(store.quick_capture()),
        "insert-template" => {
            if matches!(store.current.get_untracked(), Some(Current::Entry { .. })) {
                spawn_local(store.insert_template());
            } else {
                toast("Open a note in the editor first", "info");
            }
        }
        _ => {}
    }
}
