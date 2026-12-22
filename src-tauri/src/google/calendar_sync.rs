//! One round of the Calendar sync: waiting changes are sent (`cal_write`), then Google is read.
//! For each shown calendar the change
//! feed says whether anything changed; if it did (or a day has passed) the kept windows of
//! days are read again: one month back to six months ahead, and months opened outside that.
//! A token is kept only once its feed was read to the end, together with the note that the
//! windows are out of date. Nothing is written for an account that was disconnected meanwhile.

use notedeck_types::{add_days, add_months, day_number};

use super::calendar_api::Api;
use super::cal_store::CalRow;
use super::http::{ApiError, Request};
use super::store::Store;
use super::tasks_sync::stops_round;
use super::{oauth, Error, Google};

const DAY: u64 = 24 * 60 * 60;
/// Months opened outside the usual time that are kept up to date.
pub const EXTRA_WINDOWS: usize = 6;
const RETRIES: u32 = 3;

/// Days `from..to`, the end not included.
pub type Range = (String, String);

/// What is always kept: from the month before `today`'s to six months after it.
pub fn base_window(today: &str) -> Range {
    (add_months(today, -1), add_months(today, 7))
}

/// The window kept for the days `from..=to` shown outside the usual time: the month around
/// their middle, with room for the rest of its first and last weeks.
pub fn month_window(from: &str, to: &str) -> Range {
    let span = day_number(to).unwrap_or(0) - day_number(from).unwrap_or(0);
    let middle = add_days(from, span.max(0) / 2);
    (add_days(&add_months(&middle, 0), -7), add_days(&add_months(&middle, 1), 14))
}

/// The windows cover every day of `from..=to`.
pub fn covers<'a>(windows: impl Iterator<Item = (&'a str, &'a str)> + Clone, from: &str, to: &str) -> bool {
    let mut at = from.to_string();
    while at.as_str() <= to {
        let Some(end) = windows.clone().filter(|(f, t)| *f <= at.as_str() && at.as_str() < *t).map(|(_, t)| t).max() else { return false };
        at = end.to_string();
    }
    true
}

/// What Google is asked for a window: two days more on each side, as all-day events are placed
/// in the calendar's zone, not this computer's.
fn bounds((from, to): &Range) -> (String, String) {
    let at = |day: String| format!("{day}T00:00:00Z");
    (at(add_days(from, -2)), at(add_days(to, 2)))
}

/// An error that ends the round: nothing else would get through either. Everything else is
/// about one calendar, and the others are still read.
pub(super) fn stops(e: &Error) -> bool {
    match e {
        Error::Api(ApiError::Rejected { .. }) => stops_round(e),
        Error::Api(ApiError::NotFound | ApiError::Gone | ApiError::Conflict | ApiError::PreconditionFailed) => false,
        Error::Api(ApiError::Server { .. } | ApiError::BadReply(_)) => false,
        _ => true,
    }
}

/// One account's calendar work. As in the Tasks sync, the stored data is only used while the
/// account is still the one this began with.
pub struct Gate<'a> {
    pub google: &'a Google,
    pub sub: String,
    /// The account's address.
    pub email: String,
    epoch: u64,
    generation: String,
    /// The sign-in is usable.
    pub online: bool,
}

impl<'a> Gate<'a> {
    /// `None` unless an account is signed in that may use Calendar. Reads local files only.
    pub fn new(google: &'a Google) -> Result<Option<Self>, Error> {
        let epoch = google.epoch();
        let Some(account) = google.account()? else { return Ok(None) };
        if !oauth::granted(&account.scope).calendar {
            return Ok(None);
        }
        let generation = google.generation(&account.sub)?;
        Ok(Some(Gate { google, sub: account.sub, email: account.email, epoch, generation, online: !account.reconnect }))
    }

    pub fn local<T>(&self, work: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, Error> {
        self.google.gated(&self.sub, self.epoch, &self.generation, work)
    }

    pub(super) fn api<T>(&self, call: impl FnOnce(&Api) -> Result<T, Error>) -> Result<T, Error> {
        self.api_with(RETRIES, call)
    }

    /// Without waiting when Google asks to slow down: somebody is waiting for this.
    pub(super) fn api_once<T>(&self, call: impl FnOnce(&Api) -> Result<T, Error>) -> Result<T, Error> {
        self.api_with(0, call)
    }

    fn api_with<T>(&self, retries: u32, call: impl FnOnce(&Api) -> Result<T, Error>) -> Result<T, Error> {
        let send = |r: Request| self.google.authorized_while(&self.sub, r, &|| self.local(|_| Ok(())).is_ok());
        call(&Api { base: self.google.endpoints().calendar.clone(), send: &send, retries, limits: Default::default() })
    }

    fn read_list(&self) -> Result<(), Error> {
        let list = self.api(|a| a.calendars())?;
        let now = self.google.now();
        self.local(|s| {
            s.put_calendars(&self.sub, &list)?;
            s.set_value(&self.sub, "cal-list-at", Some(&now.to_string()))
        })
    }

    /// The usual window of `today`, and the opened months that are not inside it.
    fn wanted(&self, today: &str) -> Result<Vec<Range>, Error> {
        let base = base_window(today);
        let extra = self.local(|s| s.extra_windows(&self.sub))?;
        let mut wanted = vec![base.clone()];
        wanted.extend(extra.into_iter().filter(|(from, to)| *from < base.0 || *to > base.1));
        Ok(wanted)
    }

    /// `feeds`: a whole round, which asks each calendar what changed. Without it only what is
    /// not stored yet is fetched, for a month that was opened or a calendar that was ticked.
    pub fn run(&self, feeds: bool, today: &str) -> Result<(), Error> {
        let listed: Option<u64> = self.local(|s| s.value(&self.sub, "cal-list-at"))?.and_then(|v| v.parse().ok());
        let now = self.google.now();
        if listed.is_none_or(|at| feeds && (at < self.google.born() || now.saturating_sub(at) >= DAY)) {
            self.read_list()?;
        }
        // Changes go first, so that what is read afterwards has them. What Google's own trouble
        // or one event's left behind does not keep the calendars from being read.
        // A write that Google refuses (a quota, a lost right) says nothing about reading.
        let unsent = match self.push(feeds) {
            Err(e) if stops(&e) && !matches!(e, Error::Api(ApiError::Rejected { .. } | ApiError::RateLimited { .. })) => return Err(e),
            other => other,
        };
        let wanted = self.wanted(today)?;
        let mut lost = false;
        for calendar in self.local(|s| s.calendars(&self.sub))?.into_iter().filter(|c| c.shown) {
            let error = match self.calendar(&calendar, &wanted, feeds) {
                Ok(()) => String::new(),
                Err(e) if stops(&e) => return Err(e),
                Err(e) => {
                    lost |= e == Error::Api(ApiError::NotFound);
                    e.to_string()
                }
            };
            // A round that only filled gaps does not say the earlier trouble is over.
            if !error.is_empty() || feeds {
                self.local(|s| s.set_calendar_error(&self.sub, &calendar.id, &error))?;
            }
        }
        // It may have been removed at Google.
        if lost {
            self.read_list()?;
        }
        unsent
    }

    fn calendar(&self, c: &CalRow, wanted: &[Range], feeds: bool) -> Result<(), Error> {
        if feeds || c.sync_token.is_empty() {
            let token = Some(c.sync_token.as_str()).filter(|t| !t.is_empty());
            let feed = match self.api(|a| a.feed(&c.id, token)) {
                // The token is too old: start again, and believe nothing that is stored.
                Err(Error::Api(ApiError::Gone)) if token.is_some() => {
                    self.local(|s| s.put_feed(&self.sub, &c.id, "", true))?;
                    self.api(|a| a.feed(&c.id, None))?
                }
                other => other?,
            };
            self.local(|s| s.put_feed(&self.sub, &c.id, &feed.token, feed.changed))?;
        }
        let stored = self.local(|s| s.windows(&self.sub, &c.id))?;
        for range in wanted {
            let now = self.google.now();
            let due = match stored.iter().find(|w| w.from == range.0 && w.to == range.1) {
                None => true,
                // Stale: something changed, at Google or by a change sent from here.
                Some(w) => w.stale || feeds && now.saturating_sub(w.fetched_at) >= DAY,
            };
            if !due {
                continue;
            }
            let (min, max) = bounds(range);
            let events = self.api(|a| a.window(&c.id, &min, &max))?;
            self.local(|s| s.replace_window(&self.sub, &c.id, (&range.0, &range.1), &events, now))?;
        }
        // Only now: until the new windows are there, the old ones are better than nothing.
        self.local(|s| s.prune_windows(&self.sub, &c.id, wanted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_and_their_cover() {
        assert_eq!(base_window("2026-12-22"), ("2026-11-01".to_string(), "2027-07-01".to_string()));
        // A month grid and any week of it fit the window of that month.
        let grid = ("2027-08-30", "2027-10-03");
        let window = month_window(grid.0, grid.1);
        assert_eq!(window, ("2027-08-25".to_string(), "2027-10-15".to_string()));
        let one = [(window.0.as_str(), window.1.as_str())];
        assert!(covers(one.iter().copied(), grid.0, grid.1) && covers(one.iter().copied(), "2027-09-27", "2027-10-03"));
        let two = [("2027-01-01", "2027-02-01"), ("2027-02-01", "2027-03-01")];
        assert!(covers(two.iter().copied(), "2027-01-25", "2027-02-07"));
        assert!(!covers(two.iter().copied(), "2027-02-25", "2027-03-01"));
        assert!(!covers([].iter().copied(), "2027-01-01", "2027-01-01"));
    }
}
