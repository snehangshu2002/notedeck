//! When the Tasks sync runs: once the libraries are indexed, every five minutes, shortly after
//! a linked note changed, and when asked. Only the NoteDeck that holds the app lock talks to
//! Google; while nobody is connected its threads sleep until something wakes them.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use notedeck_types::google::SyncStatus;

use crate::state::lock;
use super::calendar_sync::Gate;
use super::calendar_view::{local_offset, wall};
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

    /// How long nothing can be due. Not for hours: a sleeping computer stops timers.
    fn rest(&self, now: u64) -> Duration {
        let next = self.last_run.map_or(0, |last| (last + EVERY).min(self.changed.map_or(u64::MAX, |c| c + DEBOUNCE)));
        Duration::from_secs(next.saturating_sub(now).clamp(1, 60))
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
    /// Configured libraries that have not been activated, as their folder was missing.
    absent: Mutex<HashSet<u32>>,
    plan: Mutex<Plan>,
    wake: Condvar,
    running: AtomicBool,
    /// Calendar's own turn: opening a month does not wait for a round of Tasks.
    calendar_turn: Mutex<()>,
    calendar_running: AtomicBool,
    /// Something of the calendar is missing and should be fetched at once.
    calendar_wanted: AtomicBool,
    calendar_wake: (Mutex<()>, Condvar),
    /// The files that have linked tasks.
    watched: Mutex<HashSet<PathBuf>>,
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
        let absent = lock(&self.absent);
        // An SSH library has no index to wait for, nor has one that is not there.
        state.roots().iter().all(|r| state.is_remote(r.id) || !std::path::Path::new(&r.path).is_dir() || indexed.contains(&r.id) || absent.contains(&r.id))
    }

    /// A library whose folder is not there at start is not activated, and holds nothing up.
    pub fn mark_absent(&self, root: u32) {
        lock(&self.absent).insert(root);
        // Under the lock the sleeping thread checks with, so that it can't miss this.
        let _plan = lock(&self.plan);
        self.wake.notify_all();
    }

    pub fn activated(&self, root: u32) {
        lock(&self.absent).remove(&root);
    }

    /// The absent libraries whose folder has appeared, to be activated now. Each only once.
    pub fn take_returned(&self, state: &AppState) -> Vec<notedeck_types::Root> {
        let mut absent = lock(&self.absent);
        if absent.is_empty() {
            return Vec::new();
        }
        let roots = state.roots();
        absent.retain(|id| roots.iter().any(|r| r.id == *id));
        let back: Vec<_> = roots.into_iter().filter(|r| absent.contains(&r.id) && std::path::Path::new(&r.path).is_dir()).collect();
        for r in &back {
            absent.remove(&r.id);
        }
        back
    }

    /// Something is to be done, for example right after a sign-in: both threads look.
    pub fn request(&self) {
        {
            let mut plan = lock(&self.plan);
            plan.requested = true;
            self.wake.notify_all();
        }
        self.wake_up();
    }

    /// An account may have appeared: sleeping threads look again.
    pub fn wake_up(&self) {
        {
            let _plan = lock(&self.plan);
            self.wake.notify_all();
        }
        let _calendar = lock(&self.calendar_wake.0);
        self.calendar_wake.1.notify_all();
    }

    /// Fetch what is not stored of the calendar, soon and without a whole round.
    pub fn request_calendar(&self) {
        self.calendar_wanted.store(true, Ordering::SeqCst);
        let _guard = lock(&self.calendar_wake.0);
        self.calendar_wake.1.notify_all();
    }

    pub fn take_calendar_request(&self) -> bool {
        self.calendar_wanted.swap(false, Ordering::SeqCst)
    }

    /// Sleep until something of the calendar is asked for that this process may do. A request that
    /// another process has to leave for the one that syncs stays; getting the app lock wakes this.
    pub fn wait_calendar(&self, holds: impl Fn() -> bool) {
        let mut guard = lock(&self.calendar_wake.0);
        while !(holds() && self.take_calendar_request()) {
            guard = self.calendar_wake.1.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn note_changed(&self, file: &std::path::Path, now: u64) {
        if lock(&self.watched).contains(file) {
            lock(&self.plan).changed = Some(now);
            self.wake.notify_all();
        }
    }

    pub fn start_plan(&self, now: u64) {
        lock(&self.plan).started = now;
    }

    /// Wait a little, then say whether a round is due (and count it as run). While nobody is
    /// connected there is no timer, unless a library is absent: its folder is looked for.
    pub fn wait(&self, state: &AppState, now: impl Fn() -> u64, connected: impl Fn() -> bool, holds: impl Fn() -> bool) -> bool {
        let ready = self.ready(state);
        {
            let mut plan = lock(&self.plan);
            loop {
                // A request that another process has to leave for the one that syncs stays.
                if plan.requested && holds() {
                    break;
                }
                if connected() || !lock(&self.absent).is_empty() {
                    let rest = if plan.requested || !ready || !lock(&self.absent).is_empty() {
                        Duration::from_secs(2)
                    } else if holds() {
                        plan.rest(now())
                    } else {
                        Duration::from_secs(60)
                    };
                    drop(self.wake.wait_timeout(plan, rest));
                    break;
                }
                plan = self.wake.wait(plan).unwrap_or_else(|e| e.into_inner());
                // Woken for a library that is absent: the caller looks for it now.
                if !lock(&self.absent).is_empty() {
                    drop(plan);
                    break;
                }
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

    /// Tasks and Calendar, each whatever becomes of the other.
    pub fn sync_all(&self, env: &Env) -> Result<(), Error> {
        let tasks = self.sync(env);
        self.take_calendar_request();
        let calendar = self.sync_calendar(env.google, true);
        tasks.and(calendar)
    }

    /// The calendar's part. `feeds`: a whole round; otherwise only what is missing is fetched.
    /// What went wrong is kept for the status.
    pub fn sync_calendar(&self, google: &Google, feeds: bool) -> Result<(), Error> {
        let _turn = lock(&self.calendar_turn);
        let Some(gate) = Gate::new(google)?.filter(|g| g.online) else { return Ok(()) };
        self.calendar_running.store(true, Ordering::SeqCst);
        google.notify();
        let today = wall(google.now() as i64, &local_offset).0;
        let result = gate.run(feeds, &today);
        self.calendar_running.store(false, Ordering::SeqCst);
        let kept = gate.local(|s| match &result {
            Ok(()) if feeds => {
                s.set_value(&gate.sub, "cal-last-sync", Some(&google.now().to_string()))?;
                s.set_value(&gate.sub, "cal-error", None)
            }
            Ok(()) => s.set_value(&gate.sub, "cal-error", None),
            Err(e) => s.set_value(&gate.sub, "cal-error", Some(&e.to_string())),
        });
        // Gone after a disconnect: nothing to record then.
        drop(kept);
        google.notify();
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
        let running = self.running.load(Ordering::SeqCst) || self.calendar_running.load(Ordering::SeqCst);
        let mut out = SyncStatus { running, ..SyncStatus::default() };
        let filled = (|| -> Result<(), String> {
            let Some(account) = google.account().map_err(|e| e.to_string())? else { return Ok(()) };
            let Some(store) = super::store::Store::existing(google.dir())? else { return Ok(()) };
            let sub = &account.sub;
            let granted = super::oauth::granted(&account.scope);
            // Changes of events that wait count whatever is allowed now: a disconnect drops them.
            let events = store.ops(sub)?;
            out.waiting = events.len() as u32;
            // Only what the questions dialog can open is counted as a question; without the
            // right to use Calendar the changes just wait, and that is said.
            if granted.calendar {
                out.questions = events.iter().filter(|o| o.state != super::cal_queue::PENDING).count() as u32;
            } else {
                out.calendar_blocked = events.len() as u32;
            }
            if granted.calendar {
                out.calendar_last_sync = store.value(sub, "cal-last-sync")?.and_then(|v| v.parse().ok());
                out.calendar_error = store.value(sub, "cal-error")?.or(calendar_problem(&store, sub)?);
            }
            if !granted.tasks {
                return Ok(());
            }
            out.last_sync = store.value(sub, "last-sync")?.and_then(|v| v.parse().ok());
            out.waiting += waiting(&store, sub, &index_of(state))?;
            out.questions += store.questions(sub)?.iter().filter(|q| q.answer.is_empty()).count() as u32;
            let problems: Vec<String> = store.links(sub)?.into_iter().filter(|l| !l.problem.is_empty()).map(|l| {
                // A refusal carries the hash of what was refused in front.
                let why = l.problem.split_once(' ').filter(|(h, _)| h.len() == 16 && h.bytes().all(|c| c.is_ascii_hexdigit()));
                format!("{}: {}", l.path, why.map_or(l.problem.as_str(), |(_, w)| w))
            }).collect();
            let now = google.now();
            let refused = store.values_from(sub, "refused:")?.into_iter().find_map(|(_, v)| {
                let (until, message) = v.split_once('\n')?;
                until.parse::<u64>().ok().filter(|u| *u == 0 || *u > now).map(|_| message.to_string())
            });
            out.error = store.value(sub, "last-error")?.or(refused).or_else(|| problems.first().map(|first| {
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

/// The trouble of single calendars, when the round itself got through.
fn calendar_problem(store: &super::store::Store, sub: &str) -> Result<Option<String>, String> {
    let failed: Vec<_> = store.calendars(sub)?.into_iter().filter(|c| c.shown && !c.error.is_empty()).collect();
    Ok(failed.first().map(|c| match failed.len() {
        1 => format!("{}: {}", c.name, c.error),
        n => format!("{}: {} (and {} more)", c.name, c.error, n - 1),
    }))
}

/// The index of each library that is there, under its key.
pub fn index_of(state: &AppState) -> Vec<(String, crate::state::Db)> {
    state.roots().iter().filter_map(|r| Some((library_key(&r.path).ok()?, state.db(r.id).ok()?))).collect()
}
