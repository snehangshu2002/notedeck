//! What the screens ask of the Tasks sync. Everything here works offline: it records what is
//! wanted, and a round (`tasks_sync`) tells Google.

use std::collections::{HashMap, HashSet};

use notedeck_types::daily::NoteRef;
use notedeck_types::google::{
    Answer, GoogleTask, GoogleTaskChange, GoogleTaskList, Question, QuestionKind, QuestionLine, TaskListInfo,
};
use notedeck_types::{day_number, Bucket, Task, TaskChange, TaskFilter, TaskItem, TaskRef, CONFLICT_PREFIX, TASK_LIMIT};

use super::sync_store::{Agreed, Link, Queued, Remote, Values, APPEND, PENDING};
use super::tasks_sync::{distrust, google_title_problem, locate, mentions, note_values, ours_shaped, read, summary, Found, Located, Read, Round, Written};
use super::store::Store;
use crate::history::library_key;
use crate::state::safe_join;
use crate::{daily, db, fsutil, indexer, markdown, tasks};

type R<T> = Result<T, String>;

const SAVE_FIRST: &str = "The note has unsaved changes. Save it first";

fn text(e: super::Error) -> String {
    e.to_string()
}

fn new_block() -> R<String> {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut bytes = [0u8; 6];
    super::http::provider().secure_random.fill(&mut bytes).map_err(|_| "No random numbers are available".to_string())?;
    Ok(format!("gt-{}", bytes.iter().map(|b| CHARS[*b as usize % CHARS.len()] as char).collect::<String>()))
}

impl Round<'_> {
    fn lib_of(&self, root: u32) -> R<usize> {
        let i = self.libs.iter().position(|l| l.root == root).ok_or("That library is not there at the moment")?;
        if self.libs[i].remote {
            return Err("Tasks of SSH libraries can't be linked to Google yet".into());
        }
        Ok(i)
    }

    fn busy(&self, lib: usize, path: &str) -> bool {
        (self.env.busy)(&self.libs[lib].unsaved_key(path))
    }

    /// The line a screen means.
    fn line(&self, wanted: &TaskRef) -> R<Found> {
        let lib = self.lib_of(wanted.root)?;
        if !db::is_markdown(&wanted.path) {
            return Err("Only tasks of Markdown notes can be linked".into());
        }
        let Read::Note(note) = read(&self.libs[lib], &wanted.path) else { return Err("The note can't be read".into()) };
        let number = tasks::find(&note.tasks, &note.version, wanted)?;
        let (task, twins) = note.tasks.into_iter().find(|(t, _)| t.line == number).ok_or("The task's line was changed or removed")?;
        Ok(Found { lib, path: wanted.path.clone(), task, twins, version: note.version })
    }

    fn link_of(&self, lib: usize, path: &str, block: &str) -> R<Option<Link>> {
        let key = &self.libs[lib].key;
        let links = self.local(|s| s.links(&self.sub)).map_err(text)?;
        Ok(links.into_iter().find(|l| l.block == block && (l.ours && ours_shaped(block) || (&l.library == key && l.path == path))))
    }

    /// An ID no link and no indexed note has.
    pub(super) fn free_block(&self) -> R<String> {
        for _ in 0..20 {
            let block = new_block()?;
            let used = self.local(|s| s.block_used(&block)).map_err(text)?;
            if !used && self.libs.iter().all(|l| super::tasks_sync::indexed_with(l, &block).is_empty()) {
                return Ok(block);
            }
        }
        Err("No free ID was found".into())
    }

    /// Link a line: the link is recorded, then the line gets its ID. The Google task is made by
    /// the next round. Returns the link's number.
    pub fn prepare_send(&self, wanted: &TaskRef) -> R<i64> {
        let f = self.line(wanted)?;
        if self.busy(f.lib, &f.path) {
            return Err(SAVE_FIRST.into());
        }
        let target = self.local(|s| Ok(s.lists(&self.sub)?.iter().any(|l| l.target))).map_err(text)?;
        if !target {
            return Err("Choose the Google list for sent tasks first".into());
        }
        let v = note_values(&f.task);
        if let Some(problem) = google_title_problem(&v.title) {
            return Err(problem.into());
        }
        let old = tasks::block_of(&f.task.raw).map(str::to_string);
        if let Some(block) = &old {
            if let Some(link) = self.link_of(f.lib, &f.path, block)? {
                return Ok(link.n);
            }
        }
        if let Some(block) = &old {
            if let Some(n) = self.adopt(&f, block, &v.title)? {
                return Ok(n);
            }
        }
        let reused = old.is_some();
        let block = match old {
            Some(b) => b,
            None => self.free_block()?,
        };
        let mut link = Link {
            n: 0,
            library: self.libs[f.lib].key.clone(),
            path: f.path.clone(),
            block: block.clone(),
            ours: !reused,
            task_id: String::new(),
            list_id: String::new(),
            state: PENDING.into(),
            agreed: if reused { Agreed::default() } else { Agreed::from(&v) },
            // An ID that was there before may be in Google already.
            tried: reused,
            mark: false,
            created: self.now() as i64,
            problem: String::new(),
        };
        link.n = self.local(|s| s.add_link(&self.sub, &link)).map_err(text)?;
        self.step_at("send-recorded")?;
        if !reused {
            let written = self.write(&f, &TaskChange::Link(block));
            let problem = match written {
                Ok(Written::Ok) => None,
                Ok(Written::Later) => Some("The note changed. Try again".to_string()),
                Ok(Written::Refused(e)) => Some(e),
                Err(e) => Some(e.to_string()),
            };
            if let Some(problem) = problem {
                self.local(|s| s.remove_link(&self.sub, link.n)).map_err(text)?;
                return Err(problem);
            }
        }
        self.step_at("send-marked")?;
        Ok(link.n)
    }

    /// The line has an ID that is linked somewhere else. When the line that was linked is gone
    /// from there, this is it: the link comes here, and no second Google task is made.
    fn adopt(&self, f: &Found, block: &str, title: &str) -> R<Option<i64>> {
        let links = self.local(|s| s.links(&self.sub)).map_err(text)?;
        for mut l in links.into_iter().filter(|l| l.block == block) {
            // An ID NoteDeck did not make also marks unrelated lines.
            if !ours_shaped(block) && l.agreed.title.as_deref() != Some(title) {
                continue;
            }
            match self.locate(&l) {
                Located::Gone | Located::Lost => {}
                Located::Wait(_) => return Err("This ID is linked to a task in a note that can't be looked at now. Try again later".into()),
                Located::One(_) | Located::Many(_) if ours_shaped(block) => return Err("Another line with this ID is linked already".into()),
                Located::One(_) | Located::Many(_) => continue,
            }
            self.move_to(&mut l, f).map_err(text)?;
            distrust(&mut l.agreed, &note_values(&f.task));
            l.state = if l.task_id.is_empty() { PENDING } else { super::sync_store::ACTIVE }.into();
            l.problem.clear();
            self.local(|s| {
                for q in s.questions(&self.sub)?.into_iter().filter(|q| q.link == l.n) {
                    s.unask(&self.sub, q.n)?;
                }
                s.save_link(&self.sub, &l)
            })
            .map_err(text)?;
            return Ok(Some(l.n));
        }
        Ok(None)
    }

    /// `prepare_send` for each. Lines of one note that were picked from the same version of it
    /// stay where they are when one of them gets its ID, so the next one is found exactly.
    pub fn prepare_send_all(&self, wanted: &[TaskRef]) -> Vec<R<i64>> {
        // (root, path, version as picked) → version after the IDs written so far.
        let mut moved: HashMap<(u32, String, String), String> = HashMap::new();
        wanted
            .iter()
            .map(|w| {
                let key = (w.root, w.path.clone(), w.version.clone());
                let mut now = w.clone();
                if let Some(v) = moved.get(&key) {
                    now.version = v.clone();
                }
                let version = |round: &Self| {
                    let lib = round.lib_of(w.root).ok()?;
                    match read(&round.libs[lib], &w.path) {
                        Read::Note(n) => Some(n.version),
                        _ => None,
                    }
                };
                let before = version(self);
                let made = self.prepare_send(&now);
                // Only our own write lies between the two, if the note was as expected before.
                if let (true, Some(after)) = (before.as_ref() == Some(&now.version), version(self)) {
                    moved.insert(key, after);
                }
                made
            })
            .collect()
    }

    fn step_at(&self, _name: &'static str) -> R<()> {
        #[cfg(test)]
        if (self.env.hook)(_name) {
            return Err(format!("killed at {_name}"));
        }
        Ok(())
    }

    /// Stop syncing a line. Its ID goes if NoteDeck added it; the Google task stays.
    pub fn unlink(&self, wanted: &TaskRef) -> R<()> {
        let f = self.line(wanted)?;
        let block = tasks::block_of(&f.task.raw).ok_or("This task is not linked")?.to_string();
        let link = self.link_of(f.lib, &f.path, &block)?.ok_or("This task is not linked")?;
        if link.ours {
            match self.write(&f, &TaskChange::Unlink(block)).map_err(text)? {
                Written::Ok => {}
                Written::Later => return Err(SAVE_FIRST.into()),
                Written::Refused(e) => return Err(e),
            }
        }
        self.local(|s| {
            if !link.task_id.is_empty() {
                s.ignore(&self.sub, &link.task_id)?;
            }
            s.remove_link(&self.sub, link.n)
        })
        .map_err(text)
    }

    /// A Google task that no line stands for.
    fn alone(&self, s: &Store, id: &str) -> R<Remote> {
        let r = s.remote(&self.sub, id)?.filter(|r| !r.deleted).ok_or("That Google task is not there any more")?;
        if s.links(&self.sub)?.iter().any(|l| l.task_id == id) {
            return Err("That task is in a note now. Change it there".into());
        }
        Ok(r)
    }

    /// Queue a change of a task that is only in Google.
    pub fn edit_google(&self, id: &str, change: &GoogleTaskChange) -> R<()> {
        if let GoogleTaskChange::Due(Some(d)) = change {
            if day_number(d).is_none() {
                return Err("That is not a date. Write it as YYYY-MM-DD".into());
            }
        }
        self.local(|s| {
            let r = self.alone(s, id)?;
            let (kind, value, base) = match change {
                GoogleTaskChange::Checked(on) => ("done", on.to_string(), r.done.to_string()),
                GoogleTaskChange::Due(d) => ("due", d.clone().unwrap_or_default(), r.due.clone()),
                GoogleTaskChange::Delete => ("delete", String::new(), summary(&r)),
            };
            // A new change: what Google refused before no longer matters.
            s.set_value(&self.sub, &format!("refused:{id}"), None)?;
            s.enqueue(&self.sub, id, &r.list_id, kind, &value, &base)
        })
        .map_err(text)
    }

    /// Write a Google-only task into a note as a task line: today's daily note unless `into`
    /// names one. Asking again, also after a crash, never writes it twice.
    pub fn add_to_note(&self, id: &str, into: Option<(u32, String)>) -> R<NoteRef> {
        let (remote, queue, old) = self
            .local(|s| {
                let old = s.links(&self.sub)?.into_iter().find(|l| l.task_id == id);
                let r = s.remote(&self.sub, id)?.filter(|r| !r.deleted).ok_or("That Google task is not there any more")?;
                let queue: Vec<Queued> = s.queue(&self.sub)?.into_iter().filter(|q| q.task_id == id).collect();
                Ok((r, queue, old))
            })
            .map_err(text)?;
        let there = |root: u32, path: &str| NoteRef { root, path: path.to_string(), cursor: None };
        if let Some(l) = &old {
            match locate(&self.libs, self.complete, Some((&l.library, &l.path)), &l.block, ours_shaped(&l.block)) {
                Located::One(f) => {
                    if l.state == APPEND {
                        let mut l = l.clone();
                        self.move_to(&mut l, &f).map_err(text)?;
                        self.appended(&mut l).map_err(text)?;
                    }
                    return Ok(there(self.libs[f.lib].root, &f.path));
                }
                // The line was never written.
                Located::Gone if l.state == APPEND => {}
                _ if l.state == APPEND => return Err("The note this task was being added to can't be checked now".into()),
                _ => {
                    let root = self.libs.iter().find(|x| x.key == l.library).map(|x| x.root).ok_or("That task is in a note already")?;
                    return Ok(there(root, &l.path));
                }
            }
        }
        let asked = self.local(|s| {
            Ok(s.questions(&self.sub)?.iter().any(|q| q.link == 0 && q.task_id == id || old.as_ref().is_some_and(|l| q.link == l.n)))
        });
        if asked.map_err(text)? {
            return Err("Answer the question about this task first".into());
        }
        if queue.iter().any(|q| q.kind == "delete") {
            return Err("That task is being deleted".into());
        }
        let mut v = remote.values();
        for q in &queue {
            match q.kind.as_str() {
                "done" => v.done = q.value == "true",
                "due" => v.due = q.value.clone(),
                _ => {}
            }
        }
        if let Some(problem) = tasks::title_problem(&v.title) {
            return Err(format!("This task can't be written into a note. {problem}"));
        }

        let (lib, path, cursor) = match into {
            Some((root, path)) => (self.lib_of(root)?, path, None),
            None => {
                let config = self.env.state.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let libs = |root: &notedeck_types::Root| self.env.state.loc(root.id);
                let note = daily::ensure_daily(&config, &libs, &daily::stamp(self.now() as i64))?;
                (self.lib_of(note.root)?, note.path, note.cursor)
            }
        };
        if !db::is_markdown(&path) {
            return Err("Choose a Markdown note".into());
        }
        if self.busy(lib, &path) {
            return Err(SAVE_FIRST.into());
        }
        let block = match &old {
            Some(l) => l.block.clone(),
            None => self.free_block()?,
        };
        // What the line will say is agreed on, except where a waiting change is in it: there
        // Google still has what it had when the change was made.
        let base = |kind: &str| queue.iter().find(|q| q.kind == kind).map(|q| q.base.clone());
        let agreed = Agreed {
            title: Some(v.title.clone()),
            done: Some(base("done").map_or(v.done, |b| b == "true")),
            due: Some(base("due").unwrap_or_else(|| v.due.clone())),
        };
        self.step_at("before-add")?;
        let mut link = Link {
            n: old.as_ref().map_or(0, |l| l.n),
            library: self.libs[lib].key.clone(),
            path: path.clone(),
            block: block.clone(),
            ours: true,
            task_id: id.to_string(),
            list_id: remote.list_id.clone(),
            state: APPEND.into(),
            agreed,
            tried: false,
            mark: true,
            created: self.now() as i64,
            problem: String::new(),
        };
        match &old {
            Some(o) => self
                .local(|s| {
                    s.relocate(&self.sub, o.n, (&o.library, &o.path), (&link.library, &link.path))?;
                    s.save_link(&self.sub, &link)
                })
                .map_err(text)?,
            // One link for each Google task: another NoteDeck adding it now is refused.
            None => {
                link.n = self.local(|s| s.add_link(&self.sub, &link)).map_err(|_| "This task is being added already".to_string())?;
            }
        }
        self.step_at("add-recorded")?;
        if let Err(e) = self.append_task(lib, &path, &v, &block) {
            self.local(|s| s.remove_link(&self.sub, link.n)).map_err(text)?;
            return Err(e);
        }
        self.step_at("add-written")?;
        self.appended(&mut link).map_err(text)?;
        Ok(NoteRef { root: self.libs[lib].root, path, cursor })
    }

    fn append_task(&self, lib: usize, path: &str, v: &Values, block: &str) -> R<()> {
        let library = &self.libs[lib];
        let file = safe_join(&library.dir, path)?;
        let loc = self.env.state.loc(library.root)?;
        let keeper = crate::commands::keeper(self.env.state, library.root)?;
        let mut line = format!("- [{}] {}", if v.done { "x" } else { " " }, v.title);
        if !v.due.is_empty() {
            line.push_str(&format!(" \u{1f4c5} {}", v.due));
        }
        line.push_str(&format!(" ^{block}"));
        for _ in 0..5 {
            let bytes = std::fs::read(&file).map_err(|e| format!("The note can't be read: {e}"))?;
            let version = fsutil::version(&bytes);
            let old = String::from_utf8(bytes).map_err(|_| "The note is not UTF-8 text, so it is not changed".to_string())?;
            // Another NoteDeck wrote it meanwhile.
            if mentions(&old, block) {
                return Ok(());
            }
            let new = notedeck_types::daily::append_line(&old, &line);
            // It has to read back as one more task, with all the others as they were.
            let (before, after) = (tasks::parse(path, &old), tasks::parse(path, &new));
            let good = after.len() == before.len() + 1
                && before.iter().zip(&after).all(|((a, _), (b, _))| a.line == b.line && a.raw == b.raw)
                && after.last().is_some_and(|(t, _)| {
                    let n = note_values(t);
                    tasks::block_of(&t.raw) == Some(block) && &n == v
                });
            if !good {
                return Err("A task can't be added at the end of this note. Choose another note".into());
            }
            if markdown::adds_active_content(&old, &new) {
                return Err("This task can't be written into a note: its title contains HTML or an image, which the note would run or load".into());
            }
            let saved = self.local(|_| Ok(keeper.save(&loc, path, new.as_bytes(), Some(&version)))).map_err(text)?;
            match saved {
                Ok(_) => {
                    (self.env.told)(&keeper);
                    tasks::index_note(&library.db, path, &file);
                    return Ok(());
                }
                Err(e) if e.starts_with(CONFLICT_PREFIX) => {}
                Err(e) => return Err(format!("Cannot save the note: {e}")),
            }
        }
        Err("The note keeps changing. Try again".into())
    }

    // -------------------------------------------------------------- lists

    /// The stored lists (each round brings them up to date); asked for only while there are
    /// none, and without waiting.
    pub fn lists(&self) -> R<Vec<TaskListInfo>> {
        let mut rows = self.local(|s| s.lists(&self.sub)).map_err(text)?;
        if rows.is_empty() {
            let lists = self.api_retrying(0, |a| a.lists()).map_err(text)?;
            rows = self.local(|s| {
                s.set_lists(&self.sub, &lists)?;
                s.lists(&self.sub)
            })
            .map_err(text)?;
        }
        Ok(rows.into_iter().map(|l| TaskListInfo { id: l.id, title: l.title, shown: l.shown, target: l.target }).collect())
    }

    pub fn set_lists(&self, target: Option<String>, shown: &[String]) -> R<()> {
        self.local(|s| s.choose_lists(&self.sub, target.as_deref(), shown)).map_err(text)
    }

    // -------------------------------------------------------------- answers

    /// Record the answer to the question as the user saw it; a round carries it out.
    pub fn answer(&self, id: i64, revision: &str, answer: &Answer) -> R<()> {
        self.local(|s| {
            let q = s.questions(&self.sub)?.into_iter().find(|q| q.n == id).ok_or("That question is settled already")?;
            if q.revision() != revision {
                return Err("This changed since you looked at it. Look at the question again".into());
            }
            let cant = match answer {
                Answer::UseNote => matches!(q.blocked.as_str(), "note" | "both"),
                Answer::UseGoogle => matches!(q.blocked.as_str(), "google" | "both"),
                _ => false,
            };
            if cant {
                return Err(format!("That can't be done: {}", q.detail));
            }
            let value = match (q.kind.as_str(), answer) {
                ("conflict", Answer::UseNote) => "note".to_string(),
                ("conflict" | "changed", Answer::UseGoogle) => "google".to_string(),
                ("gone" | "changed", Answer::DeleteInGoogle) => "delete".to_string(),
                ("gone" | "duplicate" | "lost" | "unmarked", Answer::Unlink) => "unlink".to_string(),
                ("duplicate" | "unmarked", Answer::Line { root, path, line }) if q.google == "true" => format!("line:{root}:{path}:{line}"),
                _ => return Err("That is no answer to this question".into()),
            };
            s.set_answer(&self.sub, id, &value)
        })
        .map_err(text)
    }
}

// ------------------------------------------------------------------ reading (no gate: nothing is written)

/// The Google-only tasks of the shown lists, as they are with the waiting changes.
fn alone_tasks(s: &Store, sub: &str) -> R<Vec<GoogleTask>> {
    let lists: HashMap<String, String> = s.lists(sub)?.into_iter().filter(|l| l.shown).map(|l| (l.id, l.title)).collect();
    let linked: HashSet<String> = s.links(sub)?.into_iter().filter(|l| l.state != APPEND).map(|l| l.task_id).collect();
    let queue = s.queue(sub)?;
    let mut out = Vec::new();
    for r in s.remotes(sub)? {
        let Some(list) = lists.get(&r.list_id) else { continue };
        if linked.contains(&r.id) {
            continue;
        }
        let mine: Vec<&Queued> = queue.iter().filter(|q| q.task_id == r.id).collect();
        if mine.iter().any(|q| q.kind == "delete") {
            continue;
        }
        let mut v = r.values();
        for q in &mine {
            match q.kind.as_str() {
                "done" => v.done = q.value == "true",
                "due" => v.due = q.value.clone(),
                _ => {}
            }
        }
        out.push(GoogleTask {
            id: r.id,
            list_id: r.list_id,
            list: list.clone(),
            title: v.title,
            checked: v.done,
            due: Some(v.due).filter(|d| !d.is_empty()),
            waiting: !mine.is_empty(),
        });
    }
    Ok(out)
}

/// Google-only tasks by the same filters and buckets as note tasks. They are in no folder.
pub fn google_only(s: &Store, sub: &str, filter: &TaskFilter) -> R<GoogleTaskList> {
    let mut out = GoogleTaskList::default();
    if filter.root.is_some() || !filter.folder.is_empty() {
        return Ok(out);
    }
    let tag = filter.tag.trim_start_matches('#').to_lowercase();
    for t in alone_tasks(s, sub)? {
        if !tag.is_empty() {
            let (_, tags) = indexer::extract_markdown_links_and_tags("", &t.title);
            if !tags.iter().any(|t| {
                let t = t.to_lowercase();
                t == tag || t.strip_prefix(&tag).is_some_and(|rest| rest.starts_with('/'))
            }) {
                continue;
            }
        }
        let bucket = Bucket::of(&Task { checked: t.checked, due: t.due.clone(), ..Task::default() }, &filter.today);
        out.counts[bucket as usize] += 1;
        if bucket == filter.bucket {
            out.tasks.push(t);
        }
    }
    // By date, undated last; the order of Google's lists otherwise.
    out.tasks.sort_by_key(|t| (t.due.is_none(), t.due.clone()));
    out.tasks.truncate(TASK_LIMIT);
    Ok(out)
}

/// Google-only tasks due from `from` to `to`, for the calendar.
pub fn google_between(s: &Store, sub: &str, from: &str, to: &str) -> R<Vec<GoogleTask>> {
    let mut out = alone_tasks(s, sub)?;
    out.retain(|t| t.due.as_deref().is_some_and(|d| d >= from && d <= to));
    out.sort_by(|a, b| a.due.cmp(&b.due));
    out.truncate(TASK_LIMIT);
    Ok(out)
}

pub fn questions(s: &Store, sub: &str, roots: &[notedeck_types::Root]) -> R<Vec<Question>> {
    let keys: Vec<(u32, String)> = roots.iter().filter_map(|r| Some((r.id, library_key(&r.path).ok()?))).collect();
    let mut out = Vec::new();
    for q in s.questions(sub)? {
        if !q.answer.is_empty() {
            continue;
        }
        let link = s.link(sub, q.link)?;
        let kind = match q.kind.as_str() {
            "gone" => QuestionKind::Gone,
            "duplicate" => QuestionKind::Duplicate,
            "lost" => QuestionKind::NotFound,
            "changed" => QuestionKind::DeleteChanged,
            "unmarked" => QuestionKind::IdRemoved,
            _ => QuestionKind::Conflict,
        };
        let task_id = link.as_ref().map_or(q.task_id.as_str(), |l| l.task_id.as_str());
        let remote = s.remote(sub, task_id)?;
        let revision = q.revision();
        let mut question = Question {
            id: q.n,
            revision,
            kind,
            title: remote
                .map(|r| r.title)
                .filter(|t| !t.is_empty())
                .or_else(|| link.as_ref().and_then(|l| l.agreed.title.clone()))
                .unwrap_or_default(),
            root: link.as_ref().and_then(|l| keys.iter().find(|k| k.1 == l.library).map(|k| k.0)),
            path: link.as_ref().map(|l| l.path.clone()).unwrap_or_default(),
            field: q.field,
            note_value: q.note,
            google_value: q.google,
            detail: q.detail,
            can_use_note: !matches!(q.blocked.as_str(), "note" | "both"),
            can_use_google: !matches!(q.blocked.as_str(), "google" | "both"),
            ..Question::default()
        };
        match kind {
            QuestionKind::NotFound => {
                question.title = std::mem::take(&mut question.note_value);
                question.google_value.clear();
                question.detail.clear();
            }
            QuestionKind::DeleteChanged => {
                // What it said when the user chose to delete it, and what it says now.
                let title = |summary: &str| summary.splitn(3, '\n').nth(2).unwrap_or_default().to_string();
                question.title = std::mem::take(&mut question.detail);
                question.note_value = title(&question.note_value);
                question.google_value = title(&question.google_value);
            }
            QuestionKind::Conflict => {
                if link.is_none() {
                    // For a task only in Google, `detail` held its title.
                    question.title = std::mem::take(&mut question.detail);
                }
            }
            QuestionKind::Gone => {
                question.title = std::mem::take(&mut question.note_value);
                question.google_value.clear();
                question.detail.clear();
            }
            QuestionKind::Duplicate => {
                question.lines = serde_json::from_str::<Vec<QuestionLine>>(&question.detail).unwrap_or_default();
                question.choose_line = question.google_value == "true";
                question.title = question.lines.first().map(|l| l.text.clone()).unwrap_or(question.title);
                question.note_value.clear();
                question.google_value.clear();
                question.detail.clear();
            }
            QuestionKind::IdRemoved => {
                question.lines = serde_json::from_str::<Vec<QuestionLine>>(&question.detail).unwrap_or_default();
                question.choose_line = question.google_value == "true";
                question.title = std::mem::take(&mut question.note_value);
                question.google_value.clear();
                question.detail.clear();
            }
            // Those of events are made in `cal_write`.
            _ => {}
        }
        out.push(question);
    }
    Ok(out)
}

/// Changes made here that Google does not have: what waits to be inserted, queued or answered,
/// and linked lines the index shows to differ from what was agreed.
pub fn waiting(s: &Store, sub: &str, libs: &[(String, crate::state::Db)]) -> R<u32> {
    let mut n = s.queue(sub)?.len();
    n += s.questions(sub)?.iter().filter(|q| !q.answer.is_empty()).count();
    for l in s.links(sub)? {
        if l.state == PENDING || l.state == APPEND {
            n += 1;
            continue;
        }
        let Some((_, db)) = libs.iter().find(|(key, _)| *key == l.library) else { continue };
        let conn = db.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached("SELECT raw FROM tasks WHERE path = ?1").map_err(|e| e.to_string())?;
        let lines: Vec<String> =
            stmt.query_map([&l.path], |r| r.get::<_, String>(0).map(|raw| raw.trim_start().to_string())).map_err(|e| e.to_string())?.collect::<Result<_, _>>().map_err(|e| e.to_string())?;
        let changed = lines.iter().filter(|raw| tasks::block_of(raw) == Some(l.block.as_str())).any(|raw| {
            tasks::parse(&l.path, raw).first().is_some_and(|(t, _)| {
                let v = note_values(t);
                l.agreed.title.as_ref().is_some_and(|a| *a != v.title)
                    || l.agreed.done.is_some_and(|a| a != v.done)
                    || l.agreed.due.as_ref().is_some_and(|a| *a != v.due)
            })
        });
        n += usize::from(changed);
    }
    Ok(n as u32)
}

/// Mark the tasks of a list that are linked.
pub fn mark_linked<'a>(s: &Store, sub: &str, roots: &[notedeck_types::Root], items: impl Iterator<Item = &'a mut TaskItem>) -> R<()> {
    let links = s.links(sub)?;
    if links.is_empty() {
        return Ok(());
    }
    let keys: HashMap<u32, String> = roots.iter().filter_map(|r| Some((r.id, library_key(&r.path).ok()?))).collect();
    let anywhere: HashSet<&str> = links.iter().filter(|l| l.ours && ours_shaped(&l.block)).map(|l| l.block.as_str()).collect();
    let here: HashSet<(&str, &str, &str)> = links.iter().map(|l| (l.library.as_str(), l.path.as_str(), l.block.as_str())).collect();
    for item in items {
        let Some(block) = tasks::block_of(&item.task.raw) else { continue };
        item.linked = anywhere.contains(block) || keys.get(&item.root).is_some_and(|k| here.contains(&(k.as_str(), item.path.as_str(), block)));
    }
    Ok(())
}
