//! The logic behind the Board, List, Timeline and Chart folder views and the relation and
//! rollup columns of the table. Nothing here touches the page, so it is tested on the host.

use std::cmp::Ordering;

use notedeck_types::page::{is_header_property, is_settings_property};
use notedeck_types::{date_of, day_number, FolderViewRow};

use crate::table_formulas::{compute_agg, parse_number, AggKind};

// ---------------------------------------------------------------- order

/// Case-insensitive order in which "Week 2" comes before "Week 10".
pub fn natural(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut digits = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        digits.push(c);
                        it.next();
                    }
                    digits.trim_start_matches('0').to_string()
                };
                let (m, n) = (take(&mut x), take(&mut y));
                let ord = m.len().cmp(&n.len()).then_with(|| m.cmp(&n));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(&d);
                }
                x.next();
                y.next();
            }
        }
    }
}

// ---------------------------------------------------------------- relations

/// One `[[link]]` in a property value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WikiRef {
    /// What stands between the brackets, as the backend resolves it.
    pub target: String,
    pub alias: Option<String>,
}

fn wiki_ref(inner: &str) -> Option<WikiRef> {
    let inner = inner.trim();
    let (name, alias) = match inner.split_once('|') {
        Some((n, a)) => (n.trim(), Some(a.trim().to_string()).filter(|a| !a.is_empty())),
        None => (inner, None),
    };
    (!name.is_empty()).then(|| WikiRef { target: inner.to_string(), alias })
}

fn scan_links(text: &str, out: &mut Vec<WikiRef>) {
    let mut rest = text;
    while let Some(open) = rest.find("[[") {
        let after = &rest[open + 2..];
        let Some(close) = after.find("]]") else { return };
        // "[[[a]]" links to "a".
        let inner = after[..close].rsplit("[[").next().unwrap_or_default();
        out.extend(wiki_ref(inner));
        rest = &after[close + 2..];
    }
}

/// Unquoted `[[Name]]` in front matter is read as a list in a list.
fn yaml_link(v: &serde_json::Value) -> Option<&str> {
    match v.as_array()?.as_slice() {
        [serde_json::Value::Array(inner)] => match inner.as_slice() {
            [serde_json::Value::String(s)] => Some(s),
            _ => None,
        },
        _ => None,
    }
}

fn list_items(v: &serde_json::Value, out: &mut Vec<String>) {
    if let Some(name) = yaml_link(v) {
        out.push(format!("[[{name}]]"));
        return;
    }
    match v {
        serde_json::Value::Array(items) => items.iter().for_each(|i| list_items(i, out)),
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Null => {}
        other => out.push(other.to_string()),
    }
}

/// A property value as one line of text; a list is its items with commas.
pub fn display_value(value: &str, value_type: &str) -> String {
    if value_type == "list" {
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(value) {
            let mut items = Vec::new();
            list_items(&json, &mut items);
            return items.join(", ");
        }
    }
    value.trim().to_string()
}

/// The `[[links]]` of a property value.
pub fn wiki_refs(value: &str, value_type: &str) -> Vec<WikiRef> {
    let mut out = Vec::new();
    scan_links(&display_value(value, value_type), &mut out);
    out
}

/// One cell of a rollup: the linked notes' values, aggregated.
pub fn rollup(values: &[String], kind: AggKind) -> String {
    if values.is_empty() {
        return String::new();
    }
    match compute_agg(kind, values) {
        Some(r) => r.value,
        None => values.iter().filter(|v| !v.is_empty()).cloned().collect::<Vec<_>>().join(", "),
    }
}

/// Whether the text of a cell is a number, which is written at the right of its column.
pub fn is_number(text: &str) -> bool {
    parse_number(text.trim().trim_end_matches('%')).is_some()
}

// ---------------------------------------------------------------- properties of a row

/// Whether a property can be used to group files.
pub fn can_group(key: &str) -> bool {
    !(key == "tags" || key == "title" || key == "editor" || is_header_property(key) || is_settings_property(key))
}

fn prop<'a>(row: &'a FolderViewRow, key: &str) -> (&'a str, &'a str) {
    (row.props.get(key).map_or("", String::as_str), row.prop_types.get(key).map_or("", String::as_str))
}

pub fn row_value(row: &FolderViewRow, key: &str) -> String {
    let (value, kind) = prop(row, key);
    display_value(value, kind)
}

/// A list or a mapping, which a plain value must not replace.
pub fn is_compound(row: &FolderViewRow, key: &str) -> bool {
    matches!(prop(row, key).1, "list" | "object") && !row_value(row, key).is_empty()
}

pub fn is_locked(row: &FolderViewRow) -> bool {
    row.props.get("locked").is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

/// A column or group heading: links without their brackets.
pub fn value_label(prop_name: &str, value: &str) -> String {
    if value.is_empty() {
        return format!("No {prop_name}");
    }
    let mut out = String::new();
    let mut rest = value;
    while let Some(open) = rest.find("[[") {
        let Some(close) = rest[open + 2..].find("]]") else { break };
        let inner = &rest[open + 2..open + 2 + close];
        out.push_str(&rest[..open]);
        out.push_str(inner.split_once('|').map_or(inner, |(_, alias)| alias));
        rest = &rest[open + 4 + close..];
    }
    out.push_str(rest);
    out
}

/// The property to group by: the remembered one (kept even when no file has it any more, so the
/// board doesn't change under a card), else "status", else the first one with few, plain values.
pub fn default_group(saved: &str, keys: &[String], rows: &[FolderViewRow]) -> String {
    if !saved.is_empty() {
        return saved.to_string();
    }
    if let Some(k) = keys.iter().find(|k| k.eq_ignore_ascii_case("status")) {
        return k.clone();
    }
    keys.iter()
        .find(|k| {
            let mut seen = std::collections::HashSet::new();
            rows.iter().all(|r| {
                let v = row_value(r, k);
                if !v.is_empty() {
                    seen.insert(v);
                }
                !matches!(prop(r, k).1, "list" | "object" | "date") && seen.len() <= 20
            }) && !seen.is_empty()
        })
        .cloned()
        .unwrap_or_else(|| "status".into())
}

// ---------------------------------------------------------------- groups

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    /// Empty for the files without the property.
    pub value: String,
    /// Holds lists, so a card can't be moved into it.
    pub compound: bool,
    /// Indexes into the rows, in their order.
    pub rows: Vec<usize>,
}

/// One group per value of `key`. The "no value" group comes first (or last); then the values in
/// natural order, then the columns the user added, in the order they were added. `always_empty`
/// keeps the "no value" group when nothing is in it, but then after all the others.
pub fn groups(rows: &[FolderViewRow], key: &str, added: &[String], empty_last: bool, always_empty: bool) -> Vec<Group> {
    let mut none = Group::default();
    let mut found: std::collections::HashMap<String, Group> = std::collections::HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let value = row_value(row, key);
        if value.is_empty() {
            none.rows.push(i);
            continue;
        }
        let g = found.entry(value.clone()).or_insert_with(|| Group { value, ..Group::default() });
        g.compound |= is_compound(row, key);
        g.rows.push(i);
    }
    let mut extra = Vec::new();
    for value in added.iter().map(|v| v.trim()).filter(|v| !v.is_empty()) {
        if extra.iter().any(|g: &Group| g.value == value) {
            continue;
        }
        extra.push(found.remove(value).unwrap_or_else(|| Group { value: value.to_string(), ..Group::default() }));
    }
    let mut out: Vec<Group> = found.into_values().collect();
    out.sort_by(|a, b| natural(&a.value, &b.value).then_with(|| a.value.cmp(&b.value)));
    out.extend(extra);
    if always_empty || !none.rows.is_empty() {
        if empty_last || none.rows.is_empty() {
            out.push(none);
        } else {
            out.insert(0, none);
        }
    }
    out
}

// ---------------------------------------------------------------- timeline

/// The most days a timeline draws (about ten years).
pub const MAX_DAYS: i64 = 3660;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Zoom {
    Week,
    #[default]
    Month,
    Quarter,
}

impl Zoom {
    pub const ALL: [(Zoom, &'static str, &'static str); 3] =
        [(Zoom::Week, "week", "Week"), (Zoom::Month, "month", "Month"), (Zoom::Quarter, "quarter", "Quarter")];

    pub fn from_key(s: &str) -> Self {
        Self::ALL.iter().find(|z| z.1 == s).map_or(Zoom::Month, |z| z.0)
    }

    pub fn day_px(self) -> i64 {
        match self {
            Zoom::Week => 32,
            Zoom::Month => 11,
            Zoom::Quarter => 4,
        }
    }
}

/// The day of a `YYYY-MM-DD` value, with or without a time after it.
pub fn parse_day(value: &str) -> Option<i64> {
    let value = value.trim();
    let date = value.get(..10)?;
    let rest = &value[10..];
    let timed = rest.strip_prefix(['T', 't', ' ']).is_some_and(|t| {
        let b = t.trim_start().as_bytes();
        b.len() >= 5 && b[0].is_ascii_digit() && b[1].is_ascii_digit() && b[2] == b':' && b[3].is_ascii_digit() && b[4].is_ascii_digit()
    });
    (rest.is_empty() || timed).then(|| day_number(date)).flatten()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub row: usize,
    pub start: i64,
    pub end: i64,
    /// The end was before the start; they are drawn the other way round.
    pub swapped: bool,
}

/// The dated rows by start date, and the rows with neither date. One date alone is a single day.
pub fn spans(rows: &[FolderViewRow], start_key: &str, end_key: &str) -> (Vec<Span>, Vec<usize>) {
    let mut dated = Vec::new();
    let mut undated = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let start = row.props.get(start_key).and_then(|v| parse_day(v));
        let end = row.props.get(end_key).and_then(|v| parse_day(v));
        match (start.or(end), end.or(start)) {
            (Some(a), Some(b)) => dated.push(Span { row: i, start: a.min(b), end: a.max(b), swapped: b < a }),
            _ => undated.push(i),
        }
    }
    dated.sort_by_key(|s| (s.start, s.end, s.row));
    (dated, undated)
}

/// The first and last day drawn: all the bars and today with some room around them, but never
/// more than `MAX_DAYS`. A longer range is cut around today, or around the middle bar when
/// today is outside the dates. `spans` must be sorted by start.
pub fn day_range(spans: &[Span], today: i64) -> (i64, i64) {
    let min = spans.iter().map(|s| s.start).min().unwrap_or(today);
    let max = spans.iter().map(|s| s.end).max().unwrap_or(today);
    let (lo, hi) = (min.min(today) - 7, max.max(today) + 21);
    if hi - lo < MAX_DAYS {
        return (lo, hi);
    }
    let anchor = if (min..=max).contains(&today) { today } else { spans.get(spans.len() / 2).map_or(today, |s| s.start) };
    let first = (anchor - MAX_DAYS / 2).clamp(lo, hi - MAX_DAYS + 1);
    (first, first + MAX_DAYS - 1)
}

/// Where a bar is drawn, as days from the first day; `None` if it is wholly outside.
pub fn bar(span: &Span, (first, last): (i64, i64)) -> Option<(i64, i64)> {
    if span.end < first || span.start > last {
        return None;
    }
    let start = span.start.max(first);
    Some((start - first, span.end.min(last) - start + 1))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonthMark {
    pub offset: i64,
    pub days: i64,
    pub label: String,
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The months of the range, the first and last ones cut to it.
pub fn month_marks((first, last): (i64, i64)) -> Vec<MonthMark> {
    let mut out: Vec<MonthMark> = Vec::new();
    let mut day = first;
    while day <= last {
        let date = date_of(day);
        let (year, rest) = date.split_at(date.len() - 6);
        let month: usize = rest[1..3].parse().unwrap_or(1);
        let dom: i64 = rest[4..].parse().unwrap_or(1);
        let next_month = if month == 12 { (year.parse::<i64>().unwrap_or(0) + 1, 1) } else { (year.parse().unwrap_or(0), month + 1) };
        let next = day_number(&format!("{:04}-{:02}-01", next_month.0, next_month.1)).unwrap_or(day + 32 - dom);
        out.push(MonthMark { offset: day - first, days: next.min(last + 1) - day, label: format!("{} {year}", MONTHS[month - 1]) });
        day = next;
    }
    out
}

/// A span as text, for tooltips and screen readers.
pub fn span_text(span: &Span) -> String {
    if span.start == span.end {
        date_of(span.start)
    } else {
        format!("{} to {}", date_of(span.start), date_of(span.end))
    }
}

// ---------------------------------------------------------------- chart

/// The most bars or slices before the smallest are put together as "Other".
pub const MAX_SLICES: usize = 12;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Measure {
    #[default]
    Count,
    Sum,
    Avg,
}

impl Measure {
    pub const ALL: [(Measure, &'static str, &'static str); 3] =
        [(Measure::Count, "count", "Count"), (Measure::Sum, "sum", "Sum"), (Measure::Avg, "avg", "Average")];

    pub fn from_key(s: &str) -> Self {
        Self::ALL.iter().find(|m| m.1 == s).map_or(Measure::Count, |m| m.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slice {
    pub label: String,
    pub value: f64,
}

/// The width of a text in average letters: Chinese, Japanese and Korean ones take two.
fn letters(text: &str) -> usize {
    text.chars().map(|c| if ('\u{1100}'..='\u{115f}').contains(&c) || c >= '\u{2e80}' { 2 } else { 1 }).sum()
}

/// `text` cut to `max` letters.
pub fn short(text: &str, max: usize) -> String {
    if letters(text) <= max {
        return text.to_string();
    }
    let (kept, _) = split_at_width(text, max.saturating_sub(1));
    format!("{}\u{2026}", kept.trim_end())
}

fn split_at_width(text: &str, max: usize) -> (&str, &str) {
    let mut used = 0;
    let end = text.char_indices().find(|(_, c)| {
        used += letters(c.encode_utf8(&mut [0; 4]));
        used > max
    });
    text.split_at(end.map_or(text.len(), |(i, _)| i))
}

/// A chart label on at most two lines of `max` letters, broken between words where that works.
pub fn label_lines(label: &str, max: usize) -> Vec<String> {
    if letters(label) <= max {
        return vec![label.to_string()];
    }
    let (head, tail) = split_at_width(label, max);
    let at = if tail.starts_with(' ') { head.len() } else { head.rfind(' ').filter(|i| *i > 0).unwrap_or(head.len()) };
    let (first, rest) = label.split_at(at);
    vec![first.trim_end().to_string(), short(rest.trim_start(), max)]
}

/// Width of one letter of a chart label, in pixels.
const LETTER: f64 = 6.4;

/// The room for each bar of an upright chart, in pixels, and for its label, in letters: enough
/// for the longest label while the chart stays about as wide as a window.
pub fn bar_step(data: &[Slice]) -> (f64, usize) {
    const LEAST: f64 = 64.0;
    let longest = data.iter().map(|s| letters(&s.label)).max().unwrap_or(0) as f64 * LETTER + 10.0;
    let most = (840.0 / data.len().max(1) as f64).clamp(LEAST, 160.0);
    let step = longest.clamp(LEAST, most).round();
    (step, ((step - 6.0) / LETTER) as usize)
}

/// The measure of some rows; `values` holds one text per row of the view.
fn measure_of(rows: &[usize], values: &[String], measure: Measure) -> Option<f64> {
    if measure == Measure::Count {
        return Some(rows.len() as f64);
    }
    let picked: Vec<String> = rows.iter().map(|&i| values.get(i).cloned().unwrap_or_default()).collect();
    let kind = if measure == Measure::Sum { AggKind::Sum } else { AggKind::Avg };
    compute_agg(kind, &picked).and_then(|r| parse_number(&r.value))
}

/// One slice per group that has a value to show, in the groups' order, with the smallest put
/// together as "Other" when there are more than `MAX_SLICES`.
pub fn slices(groups: &[Group], prop_name: &str, values: &[String], measure: Measure) -> Vec<Slice> {
    let all: Vec<(&Group, f64)> = groups
        .iter()
        .filter(|g| !g.rows.is_empty())
        .filter_map(|g| measure_of(&g.rows, values, measure).map(|v| (g, v)))
        .collect();
    let slice = |(g, value): &(&Group, f64)| Slice { label: value_label(prop_name, &g.value), value: *value };
    if all.len() <= MAX_SLICES {
        return all.iter().map(slice).collect();
    }
    let mut by_size: Vec<usize> = (0..all.len()).collect();
    by_size.sort_by(|&a, &b| all[b].1.abs().total_cmp(&all[a].1.abs()).then(a.cmp(&b)));
    let keep: std::collections::HashSet<usize> = by_size.into_iter().take(MAX_SLICES - 1).collect();
    let mut out: Vec<Slice> = all.iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, s)| slice(s)).collect();
    let rest: Vec<usize> = all.iter().enumerate().filter(|(i, _)| !keep.contains(i)).flat_map(|(_, (g, _))| g.rows.clone()).collect();
    if let Some(value) = measure_of(&rest, values, measure) {
        out.push(Slice { label: "Other".into(), value });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(props: &[(&str, &str, &str)]) -> FolderViewRow {
        let mut r = FolderViewRow::default();
        for (k, v, t) in props {
            r.props.insert(k.to_string(), v.to_string());
            r.prop_types.insert(k.to_string(), t.to_string());
        }
        r
    }

    fn status(v: &str) -> FolderViewRow {
        row(&[("status", v, "string")])
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn day(s: &str) -> i64 {
        day_number(s).unwrap()
    }

    #[test]
    fn natural_order_reads_numbers() {
        let mut v = vec!["week 10", "Week 2", "apple", "Week 02b"];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, ["apple", "Week 2", "Week 02b", "week 10"]);
    }

    #[test]
    fn groups_order_and_keep_added_columns() {
        let rows = [status("todo"), status(""), status("done"), status("todo"), FolderViewRow::default()];
        let g = groups(&rows, "status", &strings(&["later", "done", "later"]), false, true);
        let names: Vec<&str> = g.iter().map(|g| g.value.as_str()).collect();
        assert_eq!(names, ["", "todo", "later", "done"]);
        assert_eq!(g[0].rows, [1, 4]);
        assert_eq!(g[1].rows, [0, 3]);
        assert!(g[2].rows.is_empty());
        assert_eq!(g[3].rows, [2]);
        let last = groups(&rows, "status", &[], true, true);
        assert_eq!(last.last().unwrap().value, "");
        assert!(groups(&rows[..1], "status", &[], false, false).iter().all(|g| !g.value.is_empty()));
        assert_eq!(groups(&[], "status", &[], false, true).len(), 1);
        // Empty, it is only there to drop cards into, and never comes before the real columns.
        let names: Vec<String> = groups(&rows[..1], "status", &strings(&["later"]), false, true).into_iter().map(|g| g.value).collect();
        assert_eq!(names, ["todo", "later", ""]);
    }

    #[test]
    fn lists_are_their_full_text_and_not_movable() {
        let rows = [row(&[("who", r#"["ann","bo"]"#, "list")]), row(&[("who", "[]", "list")]), row(&[("who", r#"[["Ann"]]"#, "list")])];
        assert_eq!(row_value(&rows[0], "who"), "ann, bo");
        assert!(is_compound(&rows[0], "who"));
        assert!(!is_compound(&rows[1], "who"));
        assert_eq!(row_value(&rows[2], "who"), "[[Ann]]");
        let g = groups(&rows, "who", &[], false, false);
        assert_eq!(g.len(), 3);
        assert!(g[1].compound && g[2].compound);
        assert_eq!(value_label("who", "[[Ann|A]], [[Bo]]"), "A, Bo");
        assert_eq!(value_label("who", ""), "No who");
    }

    #[test]
    fn grouping_property_defaults() {
        let keys = strings(&["due", "kind", "status"]);
        let rows = [row(&[("due", "2026-01-01", "date"), ("kind", "a", "string")])];
        assert_eq!(default_group("", &keys, &rows), "status");
        assert_eq!(default_group("kind", &keys, &rows), "kind");
        assert_eq!(default_group("gone", &keys, &rows), "gone");
        assert_eq!(default_group("", &keys[..2], &rows), "kind");
        assert_eq!(default_group("", &[], &rows), "status");
        assert!(can_group("status") && can_group("kind"));
        for k in ["tags", "title", "editor", "icon", "cover", "cover_pos", "font", "locked", "full_width", "small_text"] {
            assert!(!can_group(k), "{k}");
        }
        assert!(is_locked(&row(&[("locked", "true", "bool")])));
        assert!(!is_locked(&row(&[("locked", "false", "bool")])));
    }

    #[test]
    fn links_in_values() {
        let t = |v: &str, ty: &str| wiki_refs(v, ty).into_iter().map(|r| (r.target, r.alias)).collect::<Vec<_>>();
        assert_eq!(t("see [[A]] and [[b/C#Top|the C]]", "string"), [("A".to_string(), None), ("b/C#Top|the C".to_string(), Some("the C".to_string()))]);
        assert_eq!(t(r#"[["A"]]"#, "list"), [("A".to_string(), None)]);
        assert_eq!(t(r#"[[["A"]],[["B"]],"[[C]]"]"#, "list").len(), 3);
        assert!(t("[[ ]] and [[open", "string").is_empty());
        assert!(t(r#"["a","b"]"#, "list").is_empty());
    }

    #[test]
    fn rollups_aggregate_linked_values() {
        let v = strings(&["2", "", "4"]);
        assert_eq!(rollup(&v, AggKind::Sum), "6");
        assert_eq!(rollup(&v, AggKind::Avg), "3");
        assert_eq!(rollup(&v, AggKind::CountAll), "3");
        assert_eq!(rollup(&v, AggKind::None), "2, 4");
        assert_eq!(rollup(&[], AggKind::Sum), "");
    }

    #[test]
    fn numbers_are_told_from_text() {
        for yes in ["6", "-2.5", "$1,000", "50%", " 3 "] {
            assert!(is_number(yes), "{yes}");
        }
        for no in ["", "2, 4", "2026-05-01", "North", "%", "3 days"] {
            assert!(!is_number(no), "{no}");
        }
    }

    #[test]
    fn chart_labels_are_cut_only_without_room() {
        assert_eq!(label_lines("in progress", 11), ["in progress"]);
        assert_eq!(label_lines("in progress", 9), ["in", "progress"]);
        assert_eq!(label_lines("waiting for review", 11), ["waiting for", "review"]);
        assert_eq!(label_lines("waiting for a second review", 11), ["waiting for", "a second r\u{2026}"]);
        assert_eq!(label_lines("incomprehensible", 9), ["incompreh", "ensible"]);
        assert_eq!(label_lines("\u{65e5}\u{672c}\u{8a9e}\u{306e}", 5), ["\u{65e5}\u{672c}", "\u{8a9e}\u{306e}"]);
        assert_eq!(short("planned", 7), "planned");
        assert_eq!(short("planned", 5), "plan\u{2026}");

        let bars = |n: usize, label: &str| bar_step(&vec![Slice { label: label.into(), value: 1.0 }; n]);
        assert_eq!(bars(3, "a").0, 64.0);
        let (step, max) = bars(4, "in progress");
        assert!(step < 100.0 && label_lines("in progress", max).len() == 1);
        assert!(bars(12, "waiting for review").0 * 12.0 <= 840.0);
        assert!(bars(2, &"long ".repeat(50)).0 <= 160.0);
        bar_step(&[]);
    }

    #[test]
    fn days_and_spans() {
        assert_eq!(parse_day("2026-03-05"), Some(day("2026-03-05")));
        assert_eq!(parse_day(" 2026-03-05T09:30:00 "), Some(day("2026-03-05")));
        assert_eq!(parse_day("2026-03-05 09:30"), Some(day("2026-03-05")));
        for bad in ["2026-02-30", "2026-3-5", "2026-03-05x", "2026-03-05 soon", "soon", ""] {
            assert_eq!(parse_day(bad), None, "{bad}");
        }
        let rows = [
            row(&[("s", "2026-05-10", "date"), ("e", "2026-05-01", "date")]),
            row(&[("e", "2026-04-02", "date")]),
            row(&[("s", "nope", "string")]),
            row(&[("s", "2026-04-01", "date")]),
        ];
        let (dated, undated) = spans(&rows, "s", "e");
        assert_eq!(undated, [2]);
        assert_eq!(dated.iter().map(|s| s.row).collect::<Vec<_>>(), [3, 1, 0]);
        assert!(dated[2].swapped && dated[2].start == day("2026-05-01") && dated[2].end == day("2026-05-10"));
        assert_eq!(dated[0].start, dated[0].end);
        assert_eq!(span_text(&dated[2]), "2026-05-01 to 2026-05-10");
        // No end property chosen.
        assert_eq!(spans(&rows, "s", "").0.len(), 2);
    }

    #[test]
    fn ranges_are_padded_and_capped() {
        let s = |a: &str, b: &str| Span { row: 0, start: day(a), end: day(b), swapped: false };
        let today = day("2026-06-15");
        assert_eq!(day_range(&[], today), (today - 7, today + 21));
        let one = [s("2026-07-01", "2026-07-03")];
        assert_eq!(day_range(&one, today), (today - 7, day("2026-07-03") + 21));
        // Around today when the dates surround it.
        let long = [s("1900-01-01", "1900-01-02"), s("2200-01-01", "2200-01-02")];
        let r = day_range(&long, today);
        assert_eq!(r.1 - r.0 + 1, MAX_DAYS);
        assert!(r.0 <= today && today <= r.1);
        assert_eq!(bar(&long[0], r), None);
        // Around the data when today is far from all of it.
        let old = [s("1900-01-01", "1900-01-02"), s("1901-03-01", "1901-03-02"), s("1902-01-01", "1902-01-02")];
        let r = day_range(&old, today);
        assert!(bar(&old[1], r).is_some());
        assert_eq!(r.1 - r.0 + 1, MAX_DAYS);
        // A bar running over the edges is cut to them.
        assert_eq!(bar(&s("2000-01-01", "2100-01-01"), (day("2026-01-01"), day("2026-01-10"))), Some((0, 10)));
    }

    #[test]
    fn months_cover_the_range() {
        let range = (day("2025-12-30"), day("2026-02-02"));
        let m = month_marks(range);
        assert_eq!(m.iter().map(|m| (m.offset, m.days, m.label.as_str())).collect::<Vec<_>>(), [
            (0, 2, "Dec 2025"),
            (2, 31, "Jan 2026"),
            (33, 2, "Feb 2026"),
        ]);
        assert_eq!(m.iter().map(|m| m.days).sum::<i64>(), range.1 - range.0 + 1);
        assert_eq!(Zoom::from_key("week"), Zoom::Week);
        assert_eq!(Zoom::from_key("?"), Zoom::Month);
    }

    #[test]
    fn chart_buckets() {
        let rows = [status("a"), status("b"), status("a"), status("")];
        let g = groups(&rows, "status", &strings(&["empty"]), false, true);
        let values = strings(&["$1,000", "x", "3", "5"]);
        let out = |m| slices(&g, "status", &values, m).into_iter().map(|s| (s.label, s.value)).collect::<Vec<_>>();
        assert_eq!(out(Measure::Count), [("No status".to_string(), 1.0), ("a".to_string(), 2.0), ("b".to_string(), 1.0)]);
        assert_eq!(out(Measure::Sum), [("No status".to_string(), 5.0), ("a".to_string(), 1003.0)]);
        assert_eq!(out(Measure::Avg)[1], ("a".to_string(), 501.5));

        let many: Vec<FolderViewRow> = (0..15).flat_map(|i| std::iter::repeat_with(move || status(&format!("v{i}"))).take(if i < 4 { 1 } else { 2 })).collect();
        let g = groups(&many, "status", &[], false, false);
        let out = slices(&g, "status", &[], Measure::Count);
        assert_eq!(out.len(), MAX_SLICES);
        assert_eq!(out.last().unwrap().label, "Other");
        assert_eq!(out.iter().map(|s| s.value).sum::<f64>(), many.len() as f64);
        assert_eq!(out[0].label, "v4");
    }
}
