//! Between the local date and time of the event form and instants. The computer's zone is
//! given as `Offsets`, so that any zone and its clock changes can be tested.

use notedeck_types::calendar::EventForm;
use notedeck_types::{add_days, day_number};

use super::cal_queue::Time;
use super::calendar_view::{wall, Offsets};

const DAY: i64 = 86_400;

/// The instants at which the computer's clock shows `minutes` after midnight of `date`: none
/// on the skipped hour of a clock change, two on a repeated one.
pub fn instants(date: &str, minutes: u32, offset: Offsets) -> Vec<i64> {
    let (Some(day), Some(epoch)) = (day_number(date), day_number("1970-01-01")) else { return Vec::new() };
    let local = (day - epoch) * DAY + i64::from(minutes) * 60;
    // The offsets around that time are the only ones it can have.
    let mut out: Vec<i64> =
        [local - DAY, local, local + DAY].iter().map(|at| local - offset(*at)).filter(|ts| ts + offset(*ts) == local).collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn date(text: &str) -> Result<&str, String> {
    let ok = text.len() == 10 && day_number(text).is_some() && add_days(text, 0) == text;
    if ok { Ok(text) } else { Err("Enter the date as year-month-day".into()) }
}

fn minutes(text: &str) -> Result<u32, String> {
    let parsed = text.split_once(':').and_then(|(h, m)| {
        let (h, m): (u32, u32) = (h.parse().ok()?, m.get(..2)?.parse().ok()?);
        (h < 24 && m < 60).then_some(h * 60 + m)
    });
    parsed.ok_or_else(|| "Enter the time as hours:minutes".to_string())
}

/// The time the form says. `seen`: what the form first held and the time it stood for, so that
/// an untouched end of a timed event keeps its exact instant (on a repeated hour the clock
/// alone does not tell it). `zone` is this computer's, for an event that has none.
pub fn from_form(form: &EventForm, seen: Option<(&EventForm, &Time)>, zone: &str, offset: Offsets) -> Result<Time, String> {
    let (first, last) = (date(&form.start_date)?, date(&form.end_date)?);
    if form.all_day {
        // An end at midnight does not reach into that day: made all-day, the event stays on
        // the days it was on.
        let midnight = |f: &EventForm| f.end_time == "00:00" && f.end_date == form.end_date;
        let ends_at_midnight = match seen {
            Some((was, t)) => !t.all_day && midnight(was),
            None => midnight(form) && form.end_date == add_days(first, 1),
        };
        let last = if ends_at_midnight && last > first { add_days(last, -1) } else { last.to_string() };
        let last = last.as_str();
        if last < first {
            return Err("The event ends before it starts".into());
        }
        return Ok(Time { all_day: true, start_date: first.into(), end_date: add_days(last, 1), ..Time::default() });
    }
    let timed = seen.filter(|(_, t)| !t.all_day);
    let gap = |what| format!("The clocks skip the {what} time on that day. Choose another time");
    let start = match timed {
        Some((f, t)) if f.start_date == form.start_date && f.start_time == form.start_time => t.start_ts,
        _ => *instants(first, minutes(&form.start_time)?, offset).first().ok_or_else(|| gap("start"))?,
    };
    let end = match timed {
        Some((f, t)) if f.end_date == form.end_date && f.end_time == form.end_time => t.end_ts,
        _ => {
            let at = instants(last, minutes(&form.end_time)?, offset);
            // On a repeated hour: the first time it is, unless that is before the start.
            let pick = at.iter().copied().find(|t| *t >= start).or_else(|| at.last().copied());
            pick.ok_or_else(|| gap("end"))?
        }
    };
    if end < start {
        return Err("The event ends before it starts".into());
    }
    let keep = |own: &str| if own.is_empty() { zone.to_string() } else { own.to_string() };
    let zoned = timed.map(|(_, t)| (t.start_zone.as_str(), t.end_zone.as_str())).unwrap_or_default();
    let start_zone = keep(zoned.0);
    let end_zone = if zoned.1.is_empty() { start_zone.clone() } else { zoned.1.to_string() };
    Ok(Time { all_day: false, start_ts: start, end_ts: end, start_zone, end_zone, ..Time::default() })
}

/// Fill the date and time fields of the form. An all-day event gets working hours, for when
/// it is made a timed one.
pub fn to_form(time: &Time, form: &mut EventForm, offset: Offsets) {
    let clock = |m: u32| format!("{:02}:{:02}", m / 60, m % 60);
    form.all_day = time.all_day;
    if time.all_day {
        form.start_date = time.start_date.clone();
        form.end_date = add_days(&time.end_date, -1).max(time.start_date.clone());
        (form.start_time, form.end_time) = ("09:00".into(), "10:00".into());
    } else {
        let (start, end) = (wall(time.start_ts, offset), wall(time.end_ts, offset));
        (form.start_date, form.start_time) = (start.0, clock(start.1));
        (form.end_date, form.end_time) = (end.0, clock(end.1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;

    fn at(s: &str) -> i64 {
        DateTime::parse_from_rfc3339(s).unwrap().timestamp()
    }

    /// New York in 2027: ahead on 14 March at 02:00, back on 7 November at 02:00.
    fn eastern(ts: i64) -> i64 {
        if ts >= at("2027-03-14T07:00:00Z") && ts < at("2027-11-07T06:00:00Z") { -4 * 3600 } else { -5 * 3600 }
    }

    fn form(start: (&str, &str), end: (&str, &str)) -> EventForm {
        EventForm { start_date: start.0.into(), start_time: start.1.into(), end_date: end.0.into(), end_time: end.1.into(), ..EventForm::default() }
    }

    #[test]
    fn clock_changes_skip_and_repeat_times() {
        assert_eq!(instants("2027-03-14", 150, &eastern), Vec::<i64>::new());
        assert_eq!(instants("2027-11-07", 90, &eastern), [at("2027-11-07T05:30:00Z"), at("2027-11-07T06:30:00Z")]);
        assert_eq!(instants("2027-06-01", 600, &eastern), [at("2027-06-01T14:00:00Z")]);
        let skipped = form(("2027-03-14", "02:30"), ("2027-03-14", "03:30"));
        assert!(from_form(&skipped, None, "America/New_York", &eastern).unwrap_err().contains("skip"));
        // Across the skipped hour: one real hour.
        let across = from_form(&form(("2027-03-14", "01:30"), ("2027-03-14", "03:30")), None, "Z", &eastern).unwrap();
        assert_eq!(across.end_ts - across.start_ts, 3600);
        // Repeated: the first 01:30, and an end that would be before the start is the second.
        let twice = from_form(&form(("2027-11-07", "01:30"), ("2027-11-07", "01:45")), None, "Z", &eastern).unwrap();
        assert_eq!((twice.start_ts, twice.end_ts), (at("2027-11-07T05:30:00Z"), at("2027-11-07T05:45:00Z")));
        // An event in the second 01:xx keeps its instants when only its end is changed.
        let old = Time { start_ts: at("2027-11-07T06:30:00Z"), end_ts: at("2027-11-07T06:45:00Z"), start_zone: "Asia/Tokyo".into(), ..Time::default() };
        let mut shown = EventForm::default();
        to_form(&old, &mut shown, &eastern);
        assert_eq!((shown.start_time.as_str(), shown.end_time.as_str()), ("01:30", "01:45"));
        let mut new = shown.clone();
        new.end_time = "03:00".into();
        let time = from_form(&new, Some((&shown, &old)), "America/New_York", &eastern).unwrap();
        assert_eq!((time.start_ts, time.end_ts), (old.start_ts, at("2027-11-07T08:00:00Z")));
        // Its own zone is kept.
        assert_eq!((time.start_zone.as_str(), time.end_zone.as_str()), ("Asia/Tokyo", "Asia/Tokyo"));
    }

    // 12
    #[test]
    fn an_event_that_ends_at_midnight_is_one_day_when_made_all_day() {
        let old = Time { start_ts: at("2027-05-05T22:00:00-04:00"), end_ts: at("2027-05-06T00:00:00-04:00"), ..Time::default() };
        let mut shown = EventForm::default();
        to_form(&old, &mut shown, &eastern);
        assert_eq!((shown.end_date.as_str(), shown.end_time.as_str()), ("2027-05-06", "00:00"));
        let mut new = shown.clone();
        new.all_day = true;
        let time = from_form(&new, Some((&shown, &old)), "", &eastern).unwrap();
        assert_eq!((time.start_date.as_str(), time.end_date.as_str()), ("2027-05-05", "2027-05-06"));
        // A new one, dragged to the end of the day.
        let mut drawn = form(("2027-05-05", "22:00"), ("2027-05-06", "00:00"));
        drawn.all_day = true;
        assert_eq!(from_form(&drawn, None, "", &eastern).unwrap().end_date, "2027-05-06");
    }

    #[test]
    fn ends_lengths_and_all_day() {
        let zone = "Europe/Berlin";
        let zero = from_form(&form(("2027-05-05", "10:00"), ("2027-05-05", "10:00")), None, zone, &eastern).unwrap();
        assert_eq!(zero.start_ts, zero.end_ts);
        assert!(from_form(&form(("2027-05-05", "10:00"), ("2027-05-05", "09:59")), None, zone, &eastern).is_err());
        assert!(from_form(&form(("2027-02-30", "10:00"), ("2027-03-05", "11:00")), None, zone, &eastern).is_err());
        assert!(from_form(&form(("2027-05-05", "25:00"), ("2027-05-05", "26:00")), None, zone, &eastern).is_err());
        let mut days = form(("2027-12-31", ""), ("2027-12-31", ""));
        days.all_day = true;
        let time = from_form(&days, None, zone, &eastern).unwrap();
        assert_eq!((time.start_date.as_str(), time.end_date.as_str()), ("2027-12-31", "2028-01-01"));
        let mut back = EventForm::default();
        to_form(&time, &mut back, &eastern);
        assert_eq!((back.end_date.as_str(), back.start_time.as_str()), ("2027-12-31", "09:00"));
        days.end_date = "2027-12-30".into();
        assert!(from_form(&days, None, zone, &eastern).is_err());
    }
}
