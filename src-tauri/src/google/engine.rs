//! When the Tasks sync runs: once the libraries are indexed, every five minutes, shortly after
//! a linked note changed, and when asked. Only the NoteDeck that holds the app lock talks to
//! Google; while nobody is connected a due round is one look for `sync.db`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use notedeck_types::google::SyncStatus;

use super::tasks_ops::waiting;
use super::tasks_sync::{Env, Round};
use super::{Error, Google};
use crate::history::library_key;
use crate::state::AppState;

const EVERY: u64 = 5 * 60;
/// Wait this long after the last change of a linked note.
const DEBOUNCE: u64 = 10;
/// Don't wait longer than this for the first indexes.
const INDEX_LIMIT: u64 = 2 * 60;

/// When the next round is due. Pure, so it is tested without waiting.
#[derive(Default, Clone, Copy, Debug)]
pub struct Plan {
    pub started: u64,
    pub last_run: Option<u64>,
    pub changed: Option<u64>,
    pub requested: bool,
}

impl Plan {
    /// `ready`: the libraries that are there have their first index.
    pub fn due(&self, now: u64, ready: bool) -> bool {
        if self.requested {
            return true;
        }
        if !ready && now < self.started + INDEX_LIMIT {
            return false;
        }
        match self.last_run {
            None => true,
            Some(last) => now >= last + EVERY || self.changed.is_some_and(|c| now >= c + DEBOUNCE),
        }
    }

    pub fn ran(&mut self, now: u64) {
        self.last_run = Some(now);
        self.changed = None;
        self.requested = false;
    }
}

#[derive(Default)]
pub struct Engine {
    /// One round, or one change by a command, at a time.
    turn: Mutex<()>,
    indexed: Mutex<HashSet<u32>>,
    plan: Mutex<Plan>,
    wake: Condvar,
    running: AtomicBool,
    /// The files that have linked tasks.
    watched: Mutex<HashSet<PathBuf>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Engine {
    pub fn indexed(&self, root: u32) {
        lock(&self.indexed).insert(root);
    }

    pub fn is_indexed(&self, root: u32) -> bool {
        lock(&self.indexed).contains(&root)
    }

    pub fn ready(&self, state: &AppState) -> bool {
        let indexed = lock(&self.indexed);
        // An SSH library has no index to wait for, nor has one that is not there.
        state.roots().iter().all(|r| state.is_remote(r.id) || !std::path::Path::new(&r.path).is_dir() || indexed.contains(&r.id))
    }

    pub fn request(&self) {
        lock(&self.plan).requested = true;
        self.wake.notify_all();
    }

    pub fn note_changed(&self, file: &std::path::Path, now: u64) {
        if lock(&self.watched).contains(file) {
            lock(&self.plan).changed = Some(now);
        }
    }

    pub fn start_plan(&self, now: u64) {
        lock(&self.plan).started = now;
    }

    /// Wait a little, then say whether a round is due (and count it as run).
    pub fn wait(&self, state: &AppState, now: impl Fn() -> u64, holds: impl Fn() -> bool) -> bool {
        {
            let plan = lock(&self.plan);
            // A request that another process has to leave for the one that syncs stays.
            if !(plan.requested && holds()) {
                drop(self.wake.wait_timeout(plan, Duration::from_secs(2)));
            }
        }
        let now = now();
        let mut plan = lock(&self.plan);
        let due = plan.due(now, true) && holds() && plan.due(now, self.ready(state));
        if due {
            plan.ran(now);
        }
        due
    }

    /// Run `work` with no round going on.
    pub fn exclusive<T>(&self, work: impl FnOnce() -> T) -> T {
        let _turn = lock(&self.turn);
        work()
    }

    /// One round. `Ok` also when there was nothing to do; what went wrong is kept for the status.
    pub fn sync(&self, env: &Env) -> Result<(), Error> {
        let _turn = lock(&self.turn);
        // A sign-in that has to be repeated: everything waits, and nothing is asked of Google.
        let Some(round) = Round::new(env)?.filter(|r| r.online) else { return Ok(()) };
        self.running.store(true, Ordering::SeqCst);
        env.google.notify();
        let result = round.run();
        self.running.store(false, Ordering::SeqCst);
        let kept = round.local(|s| {
            match &result {
                Ok(()) => {
                    s.set_value(&round.sub, "last-sync", Some(&env.google.now().to_string()))?;
                    s.set_value(&round.sub, "last-error", None)?;
                }
                Err(e) => s.set_value(&round.sub, "last-error", Some(&e.to_string()))?,
            }
            Ok(())
        });
        // Gone after a disconnect: nothing to record then.
        drop(kept);
        self.watch(&round);
        env.google.notify();
        result
    }

    /// Remember which files have linked tasks, to sync soon after they change.
    pub fn watch(&self, round: &Round) {
        let Ok(links) = round.local(|s| s.links(&round.sub)) else { return };
        let files = links
            .iter()
            .filter_map(|l| Some(round.libs.iter().find(|x| x.key == l.library && !x.remote)?.dir.join(&l.path)))
            .collect();
        *lock(&self.watched) = files;
    }

    /// Reads local files only.
    pub fn status(&self, google: &Google, state: &AppState) -> SyncStatus {
        let mut out = SyncStatus { running: self.running.load(Ordering::SeqCst), ..SyncStatus::default() };
        let filled = (|| -> Result<(), String> {
            let Some(account) = google.account().map_err(|e| e.to_string())? else { return Ok(()) };
            let Some(store) = super::store::Store::existing(google.dir())? else { return Ok(()) };
            let sub = &account.sub;
            out.last_sync = store.value(sub, "last-sync")?.and_then(|v| v.parse().ok());
            out.waiting = waiting(&store, sub, &index_of(state))?;
            out.questions = store.questions(sub)?.iter().filter(|q| q.answer.is_empty()).count() as u32;
            let problems: Vec<String> = store.links(sub)?.into_iter().filter(|l| !l.problem.is_empty()).map(|l| {
                // A refusal carries the hash of what was refused in front.
                let why = l.problem.split_once(' ').filter(|(h, _)| h.len() == 16 && h.bytes().all(|c| c.is_ascii_hexdigit()));
                format!("{}: {}", l.path, why.map_or(l.problem.as_str(), |(_, w)| w))
            }).collect();
            out.error = store.value(sub, "last-error")?.or(store.value(sub, "refused")?).or_else(|| problems.first().map(|first| {
                if problems.len() == 1 { first.clone() } else { format!("{first} (and {} more)", problems.len() - 1) }
            }));
            Ok(())
        })();
        if let Err(e) = filled {
            out.error = Some(e);
        }
        out
    }
}

/// The index of each library that is there, under its key.
pub fn index_of(state: &AppState) -> Vec<(String, crate::state::Db)> {
    state.roots().iter().filter_map(|r| Some((library_key(&r.path).ok()?, state.db(r.id).ok()?))).collect()
}
