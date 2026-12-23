//! Tools for what NoteDeck knows besides the files: tags and notes about files, links, tasks,
//! daily notes and earlier versions.

use notedeck_types::daily::Stamp;
use notedeck_types::{Bucket, TaskChange, TaskFilter, TaskItem, TaskRef};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::files::{part_of, read_for_change, save, time};
use super::{args, e, lock, with_notice, At, Ctx, Level, Reply, R};
use crate::{commands, daily, db, fsutil, history, links, tasks};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OnlyPath {
    library: Option<Value>,
    path: String,
}

// ------------------------------------------------------------------ details

pub fn get_file_info(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: OnlyPath = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Read)?;
    ctx.refresh_index(at.root);
    let work_root = at.loc.work_root();
    let db = ctx.state.db(at.root)?;
    let conn = lock(&db);
    let links_here: Vec<Value> = links::get_backlinks(&conn, &work_root, &at.rel)?
        .into_iter()
        .filter(|b| ctx.visible(at.root, &b.src_path))
        .map(|b| json!({ "path": b.src_path, "title": b.title, "text": b.snippet }))
        .collect();
    let properties: Map<String, Value> = db::get_note_props(&conn, &at.rel).map_err(e)?.into_iter().map(|p| (p.key, p.value.into())).collect();
    Ok(Reply::json(&json!({
        "library": at.root,
        "path": at.rel,
        "tags": db::get_tags(&conn, &at.rel).map_err(e)?,
        "favorite": db::is_favorite(&conn, &at.rel),
        "note": db::get_file_note(&conn, &at.rel).map_err(e)?,
        "properties": properties,
        "linked_from": links_here,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateInfo {
    library: Option<Value>,
    path: String,
    tags: Option<Vec<String>>,
    favorite: Option<bool>,
    note: Option<String>,
    properties: Option<Map<String, Value>>,
}

pub fn update_file_info(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: UpdateInfo = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Write)?;
    let keeper = ctx.keeper(at.root)?;
    let mut done = Vec::new();
    // First what can be refused, so that a refusal changes nothing.
    if let Some(properties) = &a.properties {
        ctx.check_unsaved(&at)?;
        let mut set = Vec::new();
        for (key, value) in properties {
            crate::views::validate_prop_key(key)?;
            let value = match value {
                Value::Null => String::new(),
                Value::String(s) => s.clone(),
                Value::Array(_) | Value::Object(_) => return Err(format!("The property {key} has to be a text, a number, true, false or null.")),
                other => other.to_string(),
            };
            set.push((key.clone(), value));
        }
        for (key, value) in set {
            commands::update_note_property_sync(ctx.state, &keeper, at.root, at.rel.clone(), key, value)?;
        }
        ctx.changed(&at);
        done.push("properties");
    }
    if let Some(tags) = &a.tags {
        let tags: Vec<String> = tags.iter().map(|t| t.trim().trim_start_matches('#').to_string()).filter(|t| !t.is_empty()).collect();
        commands::set_tags_sync(ctx.state, at.root, &at.rel, &tags)?;
        done.push("tags");
    }
    if let Some(wanted) = a.favorite {
        let is = {
            let db = ctx.state.db(at.root)?;
            let conn = lock(&db);
            db::is_favorite(&conn, &at.rel)
        };
        if is != wanted {
            commands::toggle_favorite_sync(ctx.state, at.root, at.rel.clone())?;
        }
        done.push("favorite");
    }
    if let Some(note) = &a.note {
        let db = ctx.state.db(at.root)?;
        let adjacent = ctx.state.adjacent_sidecars() && !ctx.state.is_remote(at.root);
        commands::save_note_sync(&db, &keeper, &ctx.state.meta_root(at.root)?, &at.rel, note, adjacent)?;
        done.push("note");
    }
    if done.is_empty() {
        return Err("Nothing to change: give tags, favorite, note or properties.".into());
    }
    ctx.details_changed(at.root);
    let mut answer = json!({ "updated": done, "library": at.root, "path": at.rel });
    // Properties are in the note itself, so it has a new version.
    if a.properties.is_some() && !at.is_dir()? {
        answer["version"] = fsutil::version(&at.loc.read(&at.rel)?).into();
    }
    Ok(with_notice(answer, &keeper))
}

// ------------------------------------------------------------------ tasks

fn today() -> Stamp {
    daily::stamp(db::now())
}

fn show_task(t: &TaskItem) -> Value {
    let mut out = json!({ "text": t.task.text, "done": t.task.checked, "library": t.root, "path": t.path, "line": t.task.line, "ref": t.reference() });
    for (key, value) in [("due", &t.task.due), ("scheduled", &t.task.scheduled), ("done_on", &t.task.done)] {
        if let Some(value) = value {
            out[key] = value.as_str().into();
        }
    }
    out
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListTasks {
    library: Option<Value>,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    status: String,
}

pub fn list_tasks(ctx: &Ctx, v: Value) -> R<Reply> {
    const MOST: usize = 200;
    let a: ListTasks = args(v)?;
    let only = match &a.library {
        None | Some(Value::Null) => None,
        some => Some(ctx.library(some)?.id),
    };
    let buckets: &[Bucket] = match a.status.as_str() {
        "" | "open" => &[Bucket::Overdue, Bucket::Today, Bucket::Upcoming, Bucket::NoDate],
        "overdue" => &[Bucket::Overdue],
        "today" => &[Bucket::Today],
        "upcoming" => &[Bucket::Upcoming],
        "no_date" => &[Bucket::NoDate],
        "done" => &[Bucket::Done],
        other => return Err(format!("There is no status \u{201c}{other}\u{201d}.")),
    };
    let roots: Vec<u32> = ctx.open_roots().iter().map(|r| r.id).filter(|id| only.is_none_or(|o| o == *id)).collect();
    roots.iter().for_each(|id| ctx.refresh_index(*id));
    let sources: Vec<_> = tasks::sources(ctx.state).into_iter().filter(|s| roots.contains(&s.root.id) && (ctx.has_app() || s.editable)).collect();
    let mut found = Vec::new();
    for bucket in buckets {
        let filter = TaskFilter { root: only, folder: a.folder.trim_matches('/').into(), tag: a.tag.clone(), bucket: *bucket, today: today().date() };
        found.extend(tasks::list(&sources, &filter)?.tasks);
    }
    found.retain(|t| ctx.visible(t.root, &t.path));
    let mut answer = json!({ "today": today().date(), "tasks": found.iter().take(MOST).map(show_task).collect::<Vec<_>>() });
    if found.len() > MOST {
        answer["more"] = format!("{} more tasks are not shown: choose a status, folder or tag.", found.len() - MOST).into();
    }
    Ok(Reply::json(&answer))
}

fn need_note(at: &At) -> R<()> {
    if !db::is_markdown(&at.rel) {
        return Err("Tasks are lines of Markdown notes.".into());
    }
    if at.abs.is_none() {
        return Err("Tasks of SSH libraries can't be changed from here, because someone may be editing the note.".into());
    }
    Ok(())
}

/// Save a note whose tasks changed. The task lists read the index, so it is brought up to date.
fn save_tasks(ctx: &Ctx, at: &At, text: &str, version: &str, line: u32) -> R<Reply> {
    let mut answer = save(ctx, at, text.as_bytes(), version)?;
    if let Ok(db) = ctx.state.db(at.root) {
        let _ = tasks::Scan::of(&at.rel, text.as_bytes()).store(&lock(&db), &at.rel);
    }
    let new = fsutil::version(text.as_bytes());
    if let Some(item) = item_at(at, text, &new, line) {
        answer["task"] = show_task(&item);
    }
    Ok(Reply::json(&answer))
}

fn item_at(at: &At, text: &str, version: &str, line: u32) -> Option<TaskItem> {
    let (task, twins) = tasks::parse(&at.rel, text).into_iter().find(|(t, _)| t.line == line)?;
    Some(TaskItem { root: at.root, path: at.rel.clone(), version: version.into(), twins, editable: true, task, ..Default::default() })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateTask {
    r#ref: TaskRef,
    done: Option<bool>,
    text: Option<String>,
    /// Left out: no change. Null: no date.
    #[serde(default, deserialize_with = "given")]
    due: Option<Option<String>>,
}

fn given<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

pub fn update_task(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: UpdateTask = args(v)?;
    let at = ctx.at_root(a.r#ref.root, &a.r#ref.path, Level::Write)?;
    need_note(&at)?;
    if !at.exists()? {
        return Err("The note is gone. List the tasks again.".into());
    }
    ctx.check_unsaved(&at)?;
    let bytes = at.loc.read(&at.rel)?;
    let read = fsutil::version(&bytes);
    let mut text = fsutil::utf8(bytes)?;
    let wanted = TaskRef { path: at.rel.clone(), ..a.r#ref };
    let line = tasks::find(&tasks::parse(&at.rel, &text), &read, &wanted).map_err(|_| match wanted.twins {
        0 | 1 => "The task's line has changed. List the tasks again.",
        _ => "The note has several tasks with this text and has changed since, so it is not certain which one is meant. List the tasks again.",
    })?;
    let mut changed = false;
    let mut change = |make: &dyn Fn(&TaskItem) -> Option<TaskChange>| -> R<()> {
        let version = fsutil::version(text.as_bytes());
        let item = item_at(&at, &text, &version, line).ok_or("The task's line has changed. List the tasks again.")?;
        if let Some(c) = make(&item) {
            text = tasks::apply(&text, &version, &item.reference(), &c)?;
            changed = true;
        }
        Ok(())
    };
    if let Some(new) = &a.text {
        change(&|t| (tasks::text_of(&t.task) != new).then(|| TaskChange::Title(new.clone())))?;
    }
    if let Some(due) = &a.due {
        change(&|t| (t.task.due != *due).then(|| TaskChange::Due(due.clone())))?;
    }
    if let Some(done) = a.done {
        change(&|t| (t.task.checked != done).then_some(TaskChange::Checked(done)))?;
    }
    if !changed {
        return Err("The task already is like that, so nothing was changed.".into());
    }
    save_tasks(ctx, &at, &text, &read, line)
}

/// The daily note of a day, made if it isn't there yet.
fn daily_at(ctx: &Ctx, at: &Stamp, need: Level) -> R<At> {
    let root = daily::library(&ctx.config)?.id;
    let path = daily::daily_path(&ctx.config, at)?;
    let note = ctx.at_root(root, &path, need)?;
    if note.exists()? {
        return Ok(note);
    }
    let note = ctx.at_root(root, &path, Level::Write)?;
    // Its text goes into the note, so it has to be open as well.
    if !ctx.config.daily_template.is_empty() {
        let library = daily::template_library(&ctx.config)?.id;
        ctx.at_root(library, &ctx.config.daily_template, Level::Read)
            .map_err(|_| "There is no daily note for this day yet, and its template is not open to AI clients. The user can make the note in NoteDeck.")?;
    }
    daily::ensure_daily(&ctx.config, &|r| ctx.state.loc(r.id), at)?;
    ctx.changed(&note);
    Ok(note)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddTask {
    library: Option<Value>,
    path: Option<String>,
    text: String,
    due: Option<String>,
}

pub fn add_task(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: AddTask = args(v)?;
    let text = a.text.trim();
    if let Some(problem) = tasks::title_problem(text) {
        return Err(format!("{problem}. Give the due date as `due`."));
    }
    let mut line = format!("- [ ] {text}");
    if let Some(due) = &a.due {
        if notedeck_types::day_number(due).is_none() {
            return Err("That is not a date. Write it as YYYY-MM-DD.".into());
        }
        line.push_str(&format!(" \u{1f4c5} {due}"));
    }
    let at = match &a.path {
        Some(path) => ctx.existing(&a.library, path, Level::Write)?,
        None => daily_at(ctx, &today(), Level::Write)?,
    };
    need_note(&at)?;
    ctx.check_unsaved(&at)?;
    let bytes = at.loc.read(&at.rel)?;
    let version = fsutil::version(&bytes);
    let old = fsutil::utf8(bytes)?;
    let new = notedeck_types::daily::append_line(&old, &line);
    let number = new.lines().count() as u32;
    // Inside an open code block, for example, the line would not be a task.
    if item_at(&at, &new, "", number).is_none_or(|t| t.task.raw != line) {
        return Err("A line at the end of this note would not be read as a task. Add it with edit_file.".into());
    }
    save_tasks(ctx, &at, &new, &version, number)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DailyNote {
    date: Option<String>,
    append: Option<String>,
}

pub fn daily_note(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: DailyNote = args(v)?;
    let day = match &a.date {
        Some(d) => Stamp::of_date(d).ok_or("That is not a date. Write it as YYYY-MM-DD.")?,
        None => today(),
    };
    let append = a.append.filter(|t| !t.trim().is_empty());
    let at = daily_at(ctx, &day, if append.is_some() { Level::Write } else { Level::Read })?;
    let mut bytes = at.loc.read(&at.rel)?;
    let mut facts = json!({});
    if let Some(more) = &append {
        let version = fsutil::version(&bytes);
        read_for_change(ctx, &at, &version)?;
        let text = notedeck_types::daily::append_line(&fsutil::utf8(bytes)?, more.replace("\r\n", "\n").trim_end());
        facts = save(ctx, &at, text.as_bytes(), &version)?;
        bytes = text.into_bytes();
    }
    let version = fsutil::version(&bytes);
    let (text, _) = part_of(&fsutil::utf8(bytes)?, 1, usize::MAX);
    facts["library"] = at.root.into();
    facts["path"] = at.rel.as_str().into();
    facts["date"] = day.date().into();
    facts["version"] = version.into();
    Ok(Reply::text(&facts, text))
}

// ------------------------------------------------------------------ history

const SET_ASIDE: &str = "No earlier versions are kept for this path. If the file was deleted, its versions are back once the user restores it from the system trash.";

/// The history of a file that came back from the trash is only found once the library was
/// looked through. The app does that by itself.
fn find_returned(ctx: &Ctx, at: &At) -> R<()> {
    let library = history::library_key(&ctx.state.root_string(at.root)?)?;
    if at.exists()? && ctx.state.history.list(&library, &at.rel)?.is_empty() {
        ctx.forget_refresh(at);
        ctx.refresh_index(at.root);
    }
    Ok(())
}

pub fn list_versions(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: OnlyPath = args(v)?;
    let at = ctx.at(&a.library, &a.path, Level::Read)?;
    find_returned(ctx, &at)?;
    let library = history::library_key(&ctx.state.root_string(at.root)?)?;
    let versions: Vec<Value> = ctx
        .state
        .history
        .list(&library, &at.rel)?
        .into_iter()
        .map(|h| json!({ "id": h.id, "kept": time(h.time), "size": h.size, "reason": h.reason }))
        .collect();
    let now = at.loc.read_opt(&at.rel).ok().flatten().map(|b| fsutil::version(&b));
    let mut answer = json!({ "library": at.root, "path": at.rel, "version": now, "earlier_versions": versions });
    if versions.is_empty() && now.is_none() {
        answer["note"] = SET_ASIDE.into();
    }
    Ok(Reply::json(&answer))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OneVersion {
    library: Option<Value>,
    path: String,
    id: i64,
    version: Option<String>,
}

pub fn read_version(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: OneVersion = args(v)?;
    let at = ctx.at(&a.library, &a.path, Level::Read)?;
    find_returned(ctx, &at)?;
    let bytes = ctx.keeper(at.root)?.version_bytes(&at.rel, false, a.id).map_err(|e| gone(&at, e))?;
    let facts = json!({ "library": at.root, "path": at.rel, "id": a.id, "size": bytes.len() });
    match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Ok(Reply::text(&facts, part_of(&text, 1, usize::MAX).0)),
        _ => Err("This version is not text. It can still be restored.".into()),
    }
}

fn gone(at: &At, e: String) -> String {
    if at.exists().unwrap_or(true) { e } else { SET_ASIDE.into() }
}

pub fn restore_version(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: OneVersion = args(v)?;
    let at = ctx.at(&a.library, &a.path, Level::Write)?;
    ctx.check_unsaved(&at)?;
    find_returned(ctx, &at)?;
    let keeper = ctx.keeper(at.root)?;
    let version = keeper.restore(&at.loc, &at.rel, a.id, a.version.as_deref().unwrap_or("")).map_err(|e| gone(&at, e))?;
    if let Some(abs) = &at.abs {
        ctx.sheets.invalidate(abs);
    }
    ctx.changed(&at);
    Ok(with_notice(json!({ "restored": at.rel, "library": at.root, "version": version }), &keeper))
}
