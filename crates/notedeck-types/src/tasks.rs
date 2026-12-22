//! Tasks (`- [ ]` lines) and the calendar: the wire types, and the date rules both sides use.
//! Dates are `YYYY-MM-DD` strings, which sort as dates. "Today" is always the UI's local date.

use serde::{Deserialize, Serialize};

// ------------------------------------------------------------------ dates

/// Days since 1970-01-01 of a date in the Gregorian calendar.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The day number of a `YYYY-MM-DD` date; `None` for anything else, such as 2026-02-30.
pub fn day_number(date: &str) -> Option<i64> {
    let b = date.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()) {
        return None;
    }
    let y: i64 = date[..4].parse().ok()?;
    let m: u32 = date[5..7].parse().ok()?;
    let d: u32 = date[8..].parse().ok()?;
    if y == 0 || !(1..=12).contains(&m) || d == 0 {
        return None;
    }
    let days = days_from_civil(y, m, d);
    (civil_from_days(days) == (y, m, d)).then_some(days)
}

pub fn date_of(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// 0 = Monday … 6 = Sunday.
pub fn weekday(day: i64) -> u32 {
    (day + 3).rem_euclid(7) as u32
}

/// The seven days of the week (Monday first) that contains `date`.
pub fn week_days(date: &str) -> Vec<String> {
    let Some(day) = day_number(date) else { return Vec::new() };
    let monday = day - i64::from(weekday(day));
    (monday..monday + 7).map(date_of).collect()
}

/// The days a month view shows: whole weeks, Monday first, around the month of `date`.
pub fn month_days(date: &str) -> Vec<String> {
    let Some(day) = day_number(date) else { return Vec::new() };
    let (y, m, _) = civil_from_days(day);
    let first = days_from_civil(y, m, 1);
    let next = if m == 12 { days_from_civil(y + 1, 1, 1) } else { days_from_civil(y, m + 1, 1) };
    let start = first - i64::from(weekday(first));
    let end = next + i64::from((7 - weekday(next)) % 7);
    (start..end).map(date_of).collect()
}

/// The 1st of the month `delta` months from the month of `date`.
pub fn add_months(date: &str, delta: i64) -> String {
    let Some(day) = day_number(date) else { return date.to_string() };
    let (y, m, _) = civil_from_days(day);
    let months = y * 12 + i64::from(m) - 1 + delta;
    format!("{:04}-{:02}-01", months.div_euclid(12), months.rem_euclid(12) + 1)
}

pub fn add_days(date: &str, delta: i64) -> String {
    day_number(date).map_or_else(|| date.to_string(), |d| date_of(d + delta))
}

// ------------------------------------------------------------------ tasks

/// One task line of a note.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Task {
    /// 1-based line in the file.
    pub line: u32,
    /// The whole line without its line ending, as the index saw it.
    pub raw: String,
    /// The line without list marker, checkbox, dates and block id.
    pub text: String,
    pub checked: bool,
    pub due: Option<String>,
    pub scheduled: Option<String>,
    pub done: Option<String>,
    pub tags: Vec<String>,
}

/// A task as the views get it, with what is needed to change exactly that line again.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct TaskItem {
    pub root: u32,
    pub library: String,
    pub path: String,
    /// Version of the file the line was read from.
    pub version: String,
    /// How many task lines of that version have the same text, apart from the checkbox and the
    /// done date. A line that moved is only looked up again when this is 1.
    pub twins: u32,
    /// False for SSH libraries, where the views only show tasks.
    pub editable: bool,
    pub task: Task,
    /// The line is linked to a Google task.
    #[serde(default)]
    pub linked: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TaskRef {
    pub root: u32,
    pub path: String,
    pub line: u32,
    pub raw: String,
    pub version: String,
    pub twins: u32,
}

impl TaskItem {
    pub fn reference(&self) -> TaskRef {
        TaskRef {
            root: self.root,
            path: self.path.clone(),
            line: self.task.line,
            raw: self.task.raw.clone(),
            version: self.version.clone(),
            twins: self.twins,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum TaskChange {
    Checked(bool),
    /// `None` removes the due date.
    Due(Option<String>),
    /// Replaces the task's text and nothing else.
    Title(String),
    /// Appends the block id ` ^id`.
    Link(String),
    /// Removes exactly the trailing block id ` ^id`.
    Unlink(String),
    /// Puts the second id where exactly the first one stands.
    Relink(String, String),
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Bucket {
    Overdue,
    #[default]
    Today,
    Upcoming,
    NoDate,
    Done,
}

impl Bucket {
    pub const ALL: [Bucket; 5] = [Bucket::Overdue, Bucket::Today, Bucket::Upcoming, Bucket::NoDate, Bucket::Done];

    pub fn label(self) -> &'static str {
        match self {
            Bucket::Overdue => "Overdue",
            Bucket::Today => "Today",
            Bucket::Upcoming => "Upcoming",
            Bucket::NoDate => "No date",
            Bucket::Done => "Done",
        }
    }

    /// Ticked tasks are done. The others go by their due date, or without one by the date they
    /// are scheduled for.
    pub fn of(task: &Task, today: &str) -> Bucket {
        if task.checked {
            return Bucket::Done;
        }
        match task.due.as_deref().or(task.scheduled.as_deref()) {
            None => Bucket::NoDate,
            Some(d) if d < today => Bucket::Overdue,
            Some(d) if d == today => Bucket::Today,
            Some(_) => Bucket::Upcoming,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct TaskFilter {
    pub root: Option<u32>,
    /// Folder inside a library; empty for all of it.
    pub folder: String,
    /// Tag without `#`; empty for any.
    pub tag: String,
    pub bucket: Bucket,
    pub today: String,
}

/// The most tasks one list or calendar answer holds.
pub const TASK_LIMIT: usize = 500;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct TaskList {
    /// At most `TASK_LIMIT` tasks of the chosen bucket.
    pub tasks: Vec<TaskItem>,
    /// Tasks per bucket, in the order of `Bucket::ALL`, after the other filters.
    pub counts: [usize; 5],
    /// Folders and tags that have tasks, for the filters.
    pub folders: Vec<String>,
    pub tags: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DailyNote {
    pub root: u32,
    pub library: String,
    pub path: String,
    pub date: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct CalendarData {
    /// Tasks due between the two dates.
    pub tasks: Vec<TaskItem>,
    pub daily: Vec<DailyNote>,
    /// Tasks left out because there were more than `TASK_LIMIT` per answer.
    pub left_out: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_dates_are_dates() {
        for good in ["1970-01-01", "2024-02-29", "2026-12-31", "2000-02-29"] {
            assert_eq!(date_of(day_number(good).unwrap()), good);
        }
        for bad in ["", "2026-02-30", "2025-02-29", "1900-02-29", "2026-13-01", "2026-00-10", "2026-01-00", "0000-01-01", "2026-1-01", "2026/01/01", "2026-01-01 ", "２０２６-01-01", "20é6-01-01"] {
            assert_eq!(day_number(bad), None, "{bad}");
        }
        assert_eq!(day_number("1970-01-01"), Some(0));
    }

    #[test]
    fn weeks_start_on_monday() {
        // 2026-12-22 is a Tuesday.
        assert_eq!(weekday(day_number("2026-12-22").unwrap()), 1);
        let week = week_days("2026-12-27");
        assert_eq!((week[0].as_str(), week[6].as_str()), ("2026-12-21", "2026-12-27"));
        assert_eq!(week_days("2027-01-01")[0], "2026-12-28");
        let month = month_days("2026-12-15");
        assert_eq!((month.first().unwrap().as_str(), month.last().unwrap().as_str(), month.len()), ("2026-11-30", "2027-01-03", 35));
        // A month that starts on Monday and fills its weeks exactly.
        let feb = month_days("2027-02-10");
        assert_eq!((feb.len(), feb[0].as_str(), feb[27].as_str()), (28, "2027-02-01", "2027-02-28"));
        assert_eq!(month_days("2026-08-01").len(), 42);
        assert!(month_days("nonsense").is_empty());
    }

    #[test]
    fn months_and_days_cross_years() {
        assert_eq!(add_months("2026-12-22", 1), "2027-01-01");
        assert_eq!(add_months("2026-01-31", -1), "2025-12-01");
        assert_eq!(add_months("2026-01-31", 1), "2026-02-01");
        assert_eq!(add_days("2026-12-31", 1), "2027-01-01");
        assert_eq!(add_days("2024-03-01", -1), "2024-02-29");
    }

    #[test]
    fn tasks_fall_into_one_bucket() {
        let task = |checked, due: Option<&str>, scheduled: Option<&str>| Task {
            checked,
            due: due.map(str::to_string),
            scheduled: scheduled.map(str::to_string),
            ..Task::default()
        };
        let of = |t: Task| Bucket::of(&t, "2026-12-22");
        assert_eq!(of(task(false, Some("2026-12-21"), None)), Bucket::Overdue);
        assert_eq!(of(task(false, Some("2026-12-22"), None)), Bucket::Today);
        assert_eq!(of(task(false, Some("2026-12-23"), Some("2026-01-01"))), Bucket::Upcoming);
        assert_eq!(of(task(false, None, Some("2026-12-01"))), Bucket::Overdue);
        assert_eq!(of(task(false, None, None)), Bucket::NoDate);
        assert_eq!(of(task(true, Some("2020-01-01"), None)), Bucket::Done);
    }
}
