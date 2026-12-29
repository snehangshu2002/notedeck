//! Spaced repetition / flashcards (`Q :: A` and `Q:`/`A:`) with SM-2 scheduling.
//!
//! Scans Markdown files in a library without ever modifying the user's notes, and persists
//! scheduling state atomically in `<root>/.notedeck/flashcards.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{Duration, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::fsutil;
use crate::library;
use crate::state::{safe_join, to_rel, AppState};

const STORE_REL: &str = ".notedeck/flashcards.json";
const STORE_VERSION: u32 = 1;
const DEFAULT_EASE: f64 = 2.5;
const MIN_EASE: f64 = 1.3;
const MAX_NOTE_BYTES: u64 = 5 * 1024 * 1024;
const CARD_ID_HEX_LEN: usize = 24;

/// SM-2 review rating chosen by the user.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Rating {
    Again = 1,
    Hard = 2,
    Good = 3,
    Easy = 4,
}

impl Rating {
    pub fn from_u8(v: u8) -> Result<Self, String> {
        match v {
            1 => Ok(Self::Again),
            2 => Ok(Self::Hard),
            3 => Ok(Self::Good),
            4 => Ok(Self::Easy),
            _ => Err("Invalid rating: expected 1 (Again), 2 (Hard), 3 (Good), or 4 (Easy)".into()),
        }
    }
}

/// Human-readable next-interval previews for each rating button.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct IntervalPreviews {
    pub again: String,
    pub hard: String,
    pub good: String,
    pub easy: String,
}

/// Persisted SM-2 scheduling state for a single flashcard.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct FlashcardState {
    pub reps: u32,
    pub interval_days: u32,
    pub ease: f64,
    pub due_date: String,
    pub lapses: u32,
    pub last_reviewed: Option<String>,
}

impl Default for FlashcardState {
    fn default() -> Self {
        Self {
            reps: 0,
            interval_days: 0,
            ease: DEFAULT_EASE,
            due_date: String::new(),
            lapses: 0,
            last_reviewed: None,
        }
    }
}

/// A scanned flashcard merged with its current SM-2 scheduling state.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FlashcardItem {
    pub id: String,
    pub deck: String,
    pub path: String,
    pub line: usize,
    pub question: String,
    pub answer: String,
    pub tags: Vec<String>,
    pub due_date: String,
    pub interval_days: u32,
    pub ease: f64,
    pub reps: u32,
    pub lapses: u32,
    pub is_due: bool,
    pub is_new: bool,
    pub previews: IntervalPreviews,
}

/// Library-wide flashcards snapshot returned to the UI.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FlashcardsSnapshot {
    pub cards: Vec<FlashcardItem>,
    pub decks: Vec<String>,
    pub total: usize,
    pub due: usize,
    pub new_count: usize,
    pub reviewed_today: u32,
    pub today: String,
}

/// On-disk JSON store inside `<root>/.notedeck/flashcards.json`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
struct FlashcardsStore {
    version: u32,
    cards: BTreeMap<String, FlashcardState>,
    review_date: Option<String>,
    reviewed_count: u32,
}

/// A card extracted purely from Markdown text before attaching scheduling state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCard {
    pub line: usize,
    pub question: String,
    pub answer: String,
    pub tags: Vec<String>,
}

// ------------------------------------------------------------------ dates & SM-2

fn today_naive() -> NaiveDate {
    Local::now().date_naive()
}

fn format_date(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// Format an interval (in days) as a concise label such as `"<10m"`, `"1d"`, `"2.5mo"`, `"1.2y"`.
pub fn format_interval(days: u32) -> String {
    if days == 0 {
        "<10m".into()
    } else if days < 30 {
        format!("{days}d")
    } else if days < 365 {
        format_scaled(days as f64 / 30.0, "mo")
    } else {
        format_scaled(days as f64 / 365.0, "y")
    }
}

fn format_scaled(val: f64, unit: &str) -> String {
    let rounded = (val * 10.0).round() / 10.0;
    if (rounded - rounded.trunc()).abs() < f64::EPSILON {
        format!("{}{unit}", rounded as u32)
    } else {
        format!("{rounded:.1}{unit}")
    }
}

fn sanitize_ease(ease: f64) -> f64 {
    if ease.is_finite() {
        ease.max(MIN_EASE)
    } else {
        DEFAULT_EASE
    }
}

/// Apply one SM-2 review step on `current` for `rating` on calendar date `today`.
pub fn sm2_review(current: &FlashcardState, rating: Rating, today: NaiveDate) -> FlashcardState {
    let ease = sanitize_ease(current.ease);
    let reps = current.reps;
    let interval = current.interval_days;
    let mut lapses = current.lapses;

    let (next_reps, next_interval, next_ease) = match rating {
        Rating::Again => {
            lapses = lapses.saturating_add(1);
            (0, 0, (ease - 0.20).max(MIN_EASE))
        }
        Rating::Hard => {
            let days = match reps {
                0 => 1,
                1 => 3,
                _ => ((interval as f64) * 1.2).round().max((interval.saturating_add(1)) as f64) as u32,
            };
            (reps.saturating_add(1), days, (ease - 0.15).max(MIN_EASE))
        }
        Rating::Good => {
            let days = match reps {
                0 => 1,
                1 => 6,
                _ => ((interval as f64) * ease).round().max((interval.saturating_add(1)) as f64) as u32,
            };
            (reps.saturating_add(1), days, ease)
        }
        Rating::Easy => {
            let days = match reps {
                0 => 4,
                1 => 10,
                _ => ((interval as f64) * ease * 1.3).round().max((interval.saturating_add(2)) as f64) as u32,
            };
            (reps.saturating_add(1), days, (ease + 0.15).max(MIN_EASE))
        }
    };

    let due = today + Duration::days(i64::from(next_interval));
    FlashcardState {
        reps: next_reps,
        interval_days: next_interval,
        ease: (next_ease * 100.0).round() / 100.0,
        due_date: format_date(due),
        lapses,
        last_reviewed: Some(format_date(today)),
    }
}

/// Preview the next-interval label for all four SM-2 ratings.
pub fn interval_previews(current: &FlashcardState, today: NaiveDate) -> IntervalPreviews {
    IntervalPreviews {
        again: format_interval(sm2_review(current, Rating::Again, today).interval_days),
        hard: format_interval(sm2_review(current, Rating::Hard, today).interval_days),
        good: format_interval(sm2_review(current, Rating::Good, today).interval_days),
        easy: format_interval(sm2_review(current, Rating::Easy, today).interval_days),
    }
}

// ------------------------------------------------------------------ card ids & deck

fn normalize_question(q: &str) -> String {
    q.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Stable flashcard ID: hex prefix of `SHA-256(rel_path + "\n" + normalized_q)`.
pub fn card_id(rel_path: &str, question: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(rel_path.as_bytes());
    hasher.update(b"\n");
    hasher.update(normalize_question(question).as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(CARD_ID_HEX_LEN);
    for byte in &digest[..CARD_ID_HEX_LEN / 2] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Derive deck name from the first folder segment of a relative path, or `"General"` at root.
pub fn deck_of(rel_path: &str) -> String {
    let trimmed = rel_path.trim_matches('/');
    match trimmed.split_once('/') {
        Some((first, _)) if !first.is_empty() => first.to_string(),
        _ => "General".into(),
    }
}

// ------------------------------------------------------------------ markdown scanner

fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// Parse a fenced code block opener (` ``` ` or `~~~`, up to 3 leading spaces).
fn parse_fence_open(line: &str) -> Option<(char, usize)> {
    let leading = line.bytes().take_while(|&b| b == b' ').count();
    if leading > 3 {
        return None;
    }
    let rest = &line[leading..];
    let first = rest.as_bytes().first().copied()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = rest.bytes().take_while(|&b| b == first).count();
    if count >= 3 {
        Some((first as char, count))
    } else {
        None
    }
}

fn is_fence_close(line: &str, ch: char, min_len: usize) -> bool {
    let leading = line.bytes().take_while(|&b| b == b' ').count();
    if leading > 3 {
        return false;
    }
    let rest = &line[leading..];
    let target = ch as u8;
    let count = rest.bytes().take_while(|&b| b == target).count();
    count >= min_len && rest[count..].trim().is_empty()
}

/// Strip common single-line Markdown list/blockquote prefixes before checking card syntax.
fn strip_list_prefix(s: &str) -> &str {
    let mut t = s.trim_start();
    while let Some(after) = t.strip_prefix("> ") {
        t = after.trim_start();
    }
    if let Some(after) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("+ ")) {
        return after.trim_start();
    }
    // Ordered list marker like "1. " or "12) "
    let digits = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &t[digits..];
        if let Some(after) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return after.trim_start();
        }
    }
    t
}

/// Find the byte index of a valid `::` flashcard separator outside inline backtick spans.
/// Prefers ` :: ` (whitespace around `::`). Bare `::` is accepted only when not part of `:::`
/// and not directly flanked by identifier/colon characters (so `std::fmt` and `::before` are ignored).
fn find_separator(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut tick_len: usize = 0;
    let mut fallback: Option<usize> = None;

    while i < len {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if tick_len == 0 {
                tick_len = run;
            } else if run == tick_len {
                tick_len = 0;
            }
            i += run;
            continue;
        }

        if tick_len == 0 && i + 1 < len && bytes[i] == b':' && bytes[i + 1] == b':' {
            let prev = if i > 0 { line[..i].chars().next_back() } else { None };
            let next = line[i + 2..].chars().next();
            let prev_is_colon = prev == Some(':');
            let next_is_colon = next == Some(':');

            if !prev_is_colon && !next_is_colon {
                let prev_ws = prev.is_some_and(char::is_whitespace);
                let next_ws = next.is_some_and(char::is_whitespace);
                if prev_ws && next_ws {
                    return Some(i);
                }
                let prev_ident = prev.is_some_and(|c| c.is_alphanumeric() || c == '_');
                let next_ident = next.is_some_and(|c| c.is_alphanumeric() || c == '_');
                let is_leading_colon = (prev.is_none() || prev_ws) && next_ident;
                if fallback.is_none() && !(prev_ident && next_ident) && !is_leading_colon {
                    fallback = Some(i);
                }
            }
            i += 2;
            continue;
        }

        i += 1;
    }

    fallback
}

/// Extract deduplicated inline `#tags` (ignoring `#` inside words/URLs and hex colors).
fn extract_tags(text: &str) -> Vec<String> {
    let mut tags = BTreeSet::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (_, ch) = chars[i];
        if ch == '#' {
            let prev_ok = i == 0 || chars[i - 1].1.is_whitespace() || matches!(chars[i - 1].1, '(' | '[' | ',' | ';');
            if prev_ok && i + 1 < chars.len() {
                let mut j = i + 1;
                let mut has_alpha = false;
                while j < chars.len() {
                    let c = chars[j].1;
                    if c.is_alphanumeric() || matches!(c, '_' | '-' | '/') {
                        if c.is_alphabetic() {
                            has_alpha = true;
                        }
                        j += 1;
                    } else {
                        break;
                    }
                }
                if j > i + 1 && has_alpha {
                    let start = chars[i + 1].0;
                    let end = if j < chars.len() { chars[j].0 } else { text.len() };
                    let tag = text[start..end].trim_end_matches(['-', '_', '/']);
                    if !tag.is_empty() {
                        tags.insert(tag.to_lowercase());
                    }
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
    tags.into_iter().collect()
}

/// The text of a card without the tags at its end, which are shown below it. A text of nothing
/// but tags stays as it is.
fn without_end_tags(text: &str) -> &str {
    let is_tag = |word: &str| {
        word.strip_prefix('#').is_some_and(|t| {
            t.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/')) && t.chars().any(char::is_alphabetic)
        })
    };
    let mut rest = text.trim_end();
    loop {
        let start = rest.rfind(char::is_whitespace).map_or(0, |i| i + rest[i..].chars().next().map_or(1, char::len_utf8));
        // Between tags there may be commas.
        let word = if rest.len() < text.trim_end().len() { rest[start..].trim_end_matches([',', ';']) } else { &rest[start..] };
        if !is_tag(word) {
            return rest;
        }
        if start == 0 {
            return text;
        }
        rest = rest[..start].trim_end();
    }
}

fn strip_prefix_label<'a>(trimmed: &'a str, label: &str) -> Option<&'a str> {
    let rest = trimmed.strip_prefix(label)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

fn is_heading(trimmed: &str) -> bool {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ')
}

/// Detect YAML front matter bounds; returns the index of the first line after front matter.
fn skip_front_matter(lines: &[&str]) -> usize {
    let Some(first) = lines.first() else { return 0 };
    let first_clean = first.strip_prefix('\u{feff}').unwrap_or(first);
    if first_clean.trim() != "---" {
        return 0;
    }
    for (idx, line) in lines.iter().enumerate().skip(1) {
        let t = line.trim();
        if t == "---" || t == "..." {
            return idx + 1;
        }
    }
    0
}

/// Scan Markdown content and return parsed flashcards with 1-indexed line numbers.
pub fn scan_markdown(content: &str) -> Vec<ParsedCard> {
    let lines: Vec<&str> = content.lines().collect();
    let start = skip_front_matter(&lines);
    let mut cards = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut i = start;

    while i < lines.len() {
        let raw = lines[i].strip_prefix('\u{feff}').unwrap_or(lines[i]);
        let trimmed = raw.trim();

        if let Some((ch, min_len)) = fence {
            if is_fence_close(raw, ch, min_len) {
                fence = None;
            }
            i += 1;
            continue;
        }

        if let Some(open) = parse_fence_open(raw) {
            fence = Some(open);
            i += 1;
            continue;
        }

        if trimmed.is_empty() || trimmed.starts_with('|') {
            i += 1;
            continue;
        }

        // 1. Multi-line `Q:` / `A:` pair
        if let Some(q_first) = strip_prefix_label(trimmed, "Q:") {
            let q_line = i + 1;
            let mut q_parts = Vec::new();
            if !q_first.is_empty() {
                q_parts.push(q_first.to_string());
            }
            let mut j = i + 1;
            let mut saw_blank_before_a = false;
            let mut found_a = false;

            while j < lines.len() {
                let lj = lines[j];
                let tj = lj.trim();
                if parse_fence_open(lj).is_some() || is_heading(tj) {
                    break;
                }
                if strip_prefix_label(tj, "A:").is_some() {
                    found_a = true;
                    break;
                }
                if strip_prefix_label(tj, "Q:").is_some() {
                    break;
                }
                if tj.is_empty() {
                    if saw_blank_before_a {
                        break;
                    }
                    saw_blank_before_a = true;
                    j += 1;
                    continue;
                }
                if saw_blank_before_a {
                    break;
                }
                q_parts.push(tj.to_string());
                j += 1;
            }

            if found_a {
                let a_first = strip_prefix_label(lines[j].trim(), "A:").unwrap_or_default();
                let mut a_parts = Vec::new();
                if !a_first.is_empty() {
                    a_parts.push(a_first.to_string());
                }
                let mut k = j + 1;
                while k < lines.len() {
                    let lk = lines[k];
                    let tk = lk.trim();
                    if tk.is_empty() || is_heading(tk) || parse_fence_open(lk).is_some() || strip_prefix_label(tk, "Q:").is_some() {
                        break;
                    }
                    a_parts.push(tk.to_string());
                    k += 1;
                }

                let question = q_parts.join("\n").trim().to_string();
                let answer = a_parts.join("\n").trim().to_string();
                if !question.is_empty() && !answer.is_empty() {
                    let combined = format!("{question}\n{answer}");
                    cards.push(ParsedCard {
                        line: q_line,
                        question,
                        answer,
                        tags: extract_tags(&combined),
                    });
                }
                i = k;
                continue;
            }
        }

        // 2. Single-line `Question :: Answer`
        let candidate = strip_list_prefix(raw);
        if !candidate.starts_with('|') {
            if let Some(sep) = find_separator(candidate) {
                let question = candidate[..sep].trim();
                let answer = candidate[sep + 2..].trim();
                if !question.is_empty() && !answer.is_empty() {
                    let combined = format!("{question} {answer}");
                    cards.push(ParsedCard {
                        line: i + 1,
                        question: question.to_string(),
                        answer: answer.to_string(),
                        tags: extract_tags(&combined),
                    });
                }
            }
        }

        i += 1;
    }

    cards
}

/// Scan all Markdown files in a library folder, skipping ignored/hidden directories.
pub fn scan_library(root: &Path) -> Vec<(String, ParsedCard)> {
    let mut out = Vec::new();
    let walker = WalkDir::new(root)
        .follow_links(false)
        .max_depth(65)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !library::is_skipped(e.path(), &e.file_name().to_string_lossy()));

    for entry in walker.filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() || !is_markdown_file(entry.path()) {
            continue;
        }
        if entry.metadata().is_ok_and(|m| m.len() > MAX_NOTE_BYTES) {
            continue;
        }
        let Some(rel) = to_rel(root, entry.path()) else { continue };
        let Ok(content) = fs::read_to_string(entry.path()) else { continue };
        for card in scan_markdown(&content) {
            out.push((rel.clone(), card));
        }
    }

    out
}

// ------------------------------------------------------------------ persistence

fn store_path(root: &Path) -> Result<PathBuf, String> {
    safe_join(root, STORE_REL)
}

fn load_store(root: &Path) -> Result<FlashcardsStore, String> {
    let path = store_path(root)?;
    let Some(bytes) = fsutil::read_opt(&path)? else {
        return Ok(FlashcardsStore {
            version: STORE_VERSION,
            ..Default::default()
        });
    };
    let mut store: FlashcardsStore =
        serde_json::from_slice(&bytes).map_err(|e| format!("Cannot read flashcards state: {e}"))?;
    if store.version == 0 {
        store.version = STORE_VERSION;
    }
    for st in store.cards.values_mut() {
        st.ease = sanitize_ease(st.ease);
    }
    Ok(store)
}

fn save_store(root: &Path, store: &FlashcardsStore) -> Result<(), String> {
    let path = store_path(root)?;
    let json = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    fsutil::atomic_write(&path, json.as_bytes())
}

fn reviewed_today_count(store: &FlashcardsStore, today: &str) -> u32 {
    if store.review_date.as_deref() == Some(today) {
        store.reviewed_count
    } else {
        0
    }
}

fn bump_reviewed_today(store: &mut FlashcardsStore, today: &str) {
    if store.review_date.as_deref() == Some(today) {
        store.reviewed_count = store.reviewed_count.saturating_add(1);
    } else {
        store.review_date = Some(today.to_string());
        store.reviewed_count = 1;
    }
}

// ------------------------------------------------------------------ core helpers

fn list_cards_at(root: &Path, today: NaiveDate) -> Result<FlashcardsSnapshot, String> {
    let store = load_store(root)?;
    let scanned = scan_library(root);
    let today_str = format_date(today);

    let mut seen_ids = BTreeSet::new();
    let mut deck_set = BTreeSet::new();
    let mut cards = Vec::with_capacity(scanned.len());
    let mut due_count = 0usize;
    let mut new_count = 0usize;

    for (rel_path, parsed) in scanned {
        let id = card_id(&rel_path, &parsed.question);
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        let deck = deck_of(&rel_path);
        deck_set.insert(deck.clone());

        let state = store.cards.get(&id).cloned().unwrap_or_default();
        // Only what is shown: the id above is made of the whole question.
        let (question, answer) = (without_end_tags(&parsed.question), without_end_tags(&parsed.answer));
        let in_text = extract_tags(&format!("{question}\n{answer}"));
        let is_new = state.reps == 0 && state.last_reviewed.is_none();
        let is_due = is_new || state.due_date.is_empty() || state.due_date.as_str() <= today_str.as_str();
        if is_new {
            new_count += 1;
        }
        if is_due {
            due_count += 1;
        }

        cards.push(FlashcardItem {
            id,
            deck,
            path: rel_path,
            line: parsed.line,
            question: question.to_string(),
            answer: answer.to_string(),
            tags: parsed.tags.into_iter().filter(|t| !in_text.contains(t)).collect(),
            due_date: state.due_date.clone(),
            interval_days: state.interval_days,
            ease: sanitize_ease(state.ease),
            reps: state.reps,
            lapses: state.lapses,
            is_due,
            is_new,
            previews: interval_previews(&state, today),
        });
    }

    // Due review cards first, then due new cards, then upcoming sorted by due date.
    cards.sort_by(|a, b| {
        let rank = |c: &FlashcardItem| match (c.is_due, c.is_new) {
            (true, false) => 0u8,
            (true, true) => 1u8,
            _ => 2u8,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.due_date.cmp(&b.due_date))
            .then_with(|| a.deck.cmp(&b.deck))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
    });

    let total = cards.len();
    Ok(FlashcardsSnapshot {
        cards,
        decks: deck_set.into_iter().collect(),
        total,
        due: due_count,
        new_count,
        reviewed_today: reviewed_today_count(&store, &today_str),
        today: today_str,
    })
}

fn review_card_at(root: &Path, card_id_str: &str, rating: Rating, today: NaiveDate) -> Result<FlashcardState, String> {
    let id = card_id_str.trim();
    if id.is_empty() {
        return Err("Card ID cannot be empty".into());
    }
    let mut store = load_store(root)?;
    let prev = store.cards.get(id).cloned().unwrap_or_default();
    let next = sm2_review(&prev, rating, today);
    let today_str = format_date(today);
    store.cards.insert(id.to_string(), next.clone());
    bump_reviewed_today(&mut store, &today_str);
    save_store(root, &store)?;
    Ok(next)
}

fn reset_deck_at(root: &Path, deck: Option<&str>) -> Result<u32, String> {
    let mut store = load_store(root)?;
    let target = deck.map(str::trim).filter(|s| !s.is_empty());

    let removed = match target {
        None => {
            let n = store.cards.len() as u32;
            store.cards.clear();
            store.review_date = None;
            store.reviewed_count = 0;
            n
        }
        Some(deck_name) => {
            let ids_to_remove: BTreeSet<String> = scan_library(root)
                .into_iter()
                .filter(|(rel, _)| deck_of(rel) == deck_name)
                .map(|(rel, card)| card_id(&rel, &card.question))
                .collect();
            let before = store.cards.len();
            store.cards.retain(|id, _| !ids_to_remove.contains(id));
            (before - store.cards.len()) as u32
        }
    };

    if removed > 0 || target.is_none() {
        save_store(root, &store)?;
    }
    Ok(removed)
}

// ------------------------------------------------------------------ public API for commands.rs

/// List all flashcards in a library along with SM-2 status, previews, and deck summary counts.
pub fn list_cards(state: &AppState, root: u32) -> Result<FlashcardsSnapshot, String> {
    let root_path = state.root_path(root)?;
    list_cards_at(&root_path, today_naive())
}

/// Record an SM-2 review rating (`1` Again, `2` Hard, `3` Good, `4` Easy) for a card.
pub fn review_card(state: &AppState, root: u32, card_id: String, rating: u8) -> Result<FlashcardState, String> {
    let parsed = Rating::from_u8(rating)?;
    let root_path = state.root_path(root)?;
    review_card_at(&root_path, &card_id, parsed, today_naive())
}

/// Reset scheduling progress for one deck, or all decks when `deck` is `None`.
pub fn reset_deck(state: &AppState, root: u32, deck: Option<String>) -> Result<u32, String> {
    let root_path = state.root_path(root)?;
    reset_deck_at(&root_path, deck.as_deref())
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn scans_single_line_and_skips_code_frontmatter_and_tables() {
        let md = "\u{feff}---\ntitle: Test :: Not a card\ntags: [a]\n---\n\
            # Notes\n\
            What is ATP? :: Adenosine triphosphate #bio\n\
            - Capital of Japan :: Tokyo #geo/asia\n\
            | Col :: Val | Other |\n\
            Inline code `foo :: bar` is ignored.\n\
            Rust path std::fmt::Display stays ignored.\n\
            CSS pseudo ::before stays ignored.\n\
            ```md\n\
            Inside fence :: ignored\n\
            ```\n\
            ~~~text\n\
            Also ignored :: yes\n\
            ~~~\n\
            Code before separator `x` :: Answer with `a :: b`\n\
            Empty side :: \n\
             :: Missing question\n";

        let cards = scan_markdown(md);
        assert_eq!(cards.len(), 3, "{cards:#?}");

        assert_eq!(cards[0].line, 6);
        assert_eq!(cards[0].question, "What is ATP?");
        assert_eq!(cards[0].answer, "Adenosine triphosphate #bio");
        assert_eq!(cards[0].tags, vec!["bio"]);

        assert_eq!(cards[1].line, 7);
        assert_eq!(cards[1].question, "Capital of Japan");
        assert_eq!(cards[1].answer, "Tokyo #geo/asia");
        assert_eq!(cards[1].tags, vec!["geo/asia"]);

        assert_eq!(cards[2].line, 18);
        assert_eq!(cards[2].question, "Code before separator `x`");
        assert_eq!(cards[2].answer, "Answer with `a :: b`");
        assert!(cards[2].tags.is_empty());
    }

    #[test]
    fn scans_multiline_q_a_pairs() {
        let md = "\
Intro line

Q: What are the three states of matter?
(at standard conditions)
A: Solid, liquid, and gas.
Plus plasma at high energy. #physics

Q: Separated by blank line?

A: Yes, still paired!

# Next heading

Q: Incomplete question without answer

Regular paragraph.
";
        let cards = scan_markdown(md);
        assert_eq!(cards.len(), 2, "{cards:#?}");

        assert_eq!(cards[0].line, 3);
        assert_eq!(cards[0].question, "What are the three states of matter?\n(at standard conditions)");
        assert_eq!(cards[0].answer, "Solid, liquid, and gas.\nPlus plasma at high energy. #physics");
        assert_eq!(cards[0].tags, vec!["physics"]);

        assert_eq!(cards[1].line, 8);
        assert_eq!(cards[1].question, "Separated by blank line?");
        assert_eq!(cards[1].answer, "Yes, still paired!");
    }

    #[test]
    fn ignores_unmatched_q_with_double_blank_or_heading() {
        let md = "\
Q: Question?


A: Too far away.

Q: Another?
# Heading
A: Interrupted.
";
        assert!(scan_markdown(md).is_empty());
    }

    #[test]
    fn sm2_progressions_and_ease_floor() {
        let day = d(2026, 12, 29);
        let fresh = FlashcardState::default();

        // New card previews
        let previews = interval_previews(&fresh, day);
        assert_eq!(previews.again, "<10m");
        assert_eq!(previews.hard, "1d");
        assert_eq!(previews.good, "1d");
        assert_eq!(previews.easy, "4d");

        // Good progression: 1d -> 6d -> 15d
        let r1 = sm2_review(&fresh, Rating::Good, day);
        assert_eq!((r1.reps, r1.interval_days, r1.ease, r1.lapses), (1, 1, 2.5, 0));
        assert_eq!(r1.due_date, "2026-12-30");

        let r2 = sm2_review(&r1, Rating::Good, d(2026, 12, 30));
        assert_eq!((r2.reps, r2.interval_days, r2.ease), (2, 6, 2.5));
        assert_eq!(r2.due_date, "2027-01-05");

        let r3 = sm2_review(&r2, Rating::Good, d(2027, 1, 5));
        assert_eq!((r3.reps, r3.interval_days, r3.ease), (3, 15, 2.5));

        // Easy increases ease and stretches interval
        let easy = sm2_review(&r3, Rating::Easy, d(2027, 1, 20));
        assert_eq!(easy.reps, 4);
        assert!(easy.ease > 2.5);
        assert!(easy.interval_days > 30);

        // Hard reduces ease slightly and increases interval mildly
        let hard = sm2_review(&r3, Rating::Hard, d(2027, 1, 20));
        assert_eq!(hard.reps, 4);
        assert!((hard.ease - 2.35).abs() < 1e-9);
        assert_eq!(hard.interval_days, 18);

        // Repeated Again clamps ease at 1.3 and increments lapses
        let mut st = fresh.clone();
        for _ in 0..10 {
            st = sm2_review(&st, Rating::Again, day);
        }
        assert_eq!(st.reps, 0);
        assert_eq!(st.interval_days, 0);
        assert_eq!(st.lapses, 10);
        assert_eq!(st.due_date, "2026-12-29");
        assert!((st.ease - MIN_EASE).abs() < 1e-9);
    }

    #[test]
    fn stable_card_ids_and_deck_names() {
        let a = card_id("Biology/cells.md", "What is   ATP?");
        let b = card_id("Biology/cells.md", " what is atp? ");
        let c = card_id("Chemistry/cells.md", "What is ATP?");
        assert_eq!(a, b);
        assert_eq!(a.len(), CARD_ID_HEX_LEN);
        assert_ne!(a, c);

        assert_eq!(deck_of("root.md"), "General");
        assert_eq!(deck_of("Biology/Cells/mitosis.md"), "Biology");
    }

    #[test]
    fn tags_are_shown_once_and_the_card_keeps_its_id() {
        assert_eq!(without_end_tags("The energy currency #bio"), "The energy currency");
        assert_eq!(without_end_tags("Two lines\nof text\n#a/b, #c-d  "), "Two lines\nof text");
        for same in ["Use #dna here", "C# and F#", "Room #12", "#only", "#one #two", "a#b", "", "Cells,"] {
            assert_eq!(without_end_tags(same), same);
        }

        let dir = crate::fsutil::tests::temp_dir("flashcard-tags");
        fs::write(dir.join("a.md"), "What is ATP? #bio :: #cells need it for work #exam\nWhich tag? :: #only\n").unwrap();
        let today = d(2026, 12, 29);
        let snap = list_cards_at(&dir, today).unwrap();
        let card = snap.cards.iter().find(|c| c.line == 1).unwrap();
        assert_eq!((card.question.as_str(), card.answer.as_str()), ("What is ATP?", "#cells need it for work"));
        assert_eq!(card.tags, ["bio", "exam"]);
        // As before the tags were taken out, so that nobody's progress is lost.
        assert_eq!(card.id, card_id("a.md", "What is ATP? #bio"));
        let only = snap.cards.iter().find(|c| c.line == 2).unwrap();
        assert_eq!((only.answer.as_str(), only.tags.len()), ("#only", 0));

        review_card_at(&dir, &card.id, Rating::Good, today).unwrap();
        assert_eq!(list_cards_at(&dir, today).unwrap().due, 1);
        assert_eq!(reset_deck_at(&dir, Some("General")).unwrap(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn atomic_persistence_roundtrip_and_deck_reset() {
        let dir = crate::fsutil::tests::temp_dir("flashcards");
        let bio = dir.join("Biology");
        fs::create_dir_all(&bio).unwrap();
        fs::create_dir_all(dir.join("node_modules")).unwrap();
        fs::write(dir.join("root.md"), "Root Q :: Root A\n").unwrap();
        fs::write(bio.join("cell.md"), "Powerhouse? :: Mitochondria\n").unwrap();
        fs::write(dir.join("node_modules/skip.md"), "Ignored :: Yes\n").unwrap();

        let note_before = fs::read_to_string(bio.join("cell.md")).unwrap();
        let today = d(2026, 12, 29);

        let snap = list_cards_at(&dir, today).unwrap();
        assert_eq!(snap.total, 2);
        assert_eq!(snap.due, 2);
        assert_eq!(snap.new_count, 2);
        assert_eq!(snap.reviewed_today, 0);
        assert_eq!(snap.decks, vec!["Biology", "General"]);

        let bio_card = snap.cards.iter().find(|c| c.deck == "Biology").unwrap();
        let updated = review_card_at(&dir, &bio_card.id, Rating::Good, today).unwrap();
        assert_eq!(updated.reps, 1);
        assert_eq!(updated.interval_days, 1);
        assert_eq!(updated.due_date, "2026-12-30");

        // User's Markdown note is never modified
        assert_eq!(fs::read_to_string(bio.join("cell.md")).unwrap(), note_before);
        // Persisted JSON exists in .notedeck/flashcards.json
        assert!(dir.join(".notedeck/flashcards.json").is_file());

        let snap2 = list_cards_at(&dir, today).unwrap();
        assert_eq!(snap2.due, 1);
        assert_eq!(snap2.new_count, 1);
        assert_eq!(snap2.reviewed_today, 1);

        // Reset only Biology deck
        let removed = reset_deck_at(&dir, Some("Biology")).unwrap();
        assert_eq!(removed, 1);
        let snap3 = list_cards_at(&dir, today).unwrap();
        assert_eq!(snap3.due, 2);
        assert_eq!(snap3.new_count, 2);

        // Reset all
        review_card_at(&dir, &bio_card.id, Rating::Easy, today).unwrap();
        let removed_all = reset_deck_at(&dir, None).unwrap();
        assert_eq!(removed_all, 1);
        let snap4 = list_cards_at(&dir, today).unwrap();
        assert_eq!(snap4.reviewed_today, 0);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rating_validation_rejects_out_of_range() {
        assert!(Rating::from_u8(0).is_err());
        assert!(Rating::from_u8(5).is_err());
        assert_eq!(Rating::from_u8(1).unwrap(), Rating::Again);
        assert_eq!(Rating::from_u8(4).unwrap(), Rating::Easy);
    }

    #[test]
    fn interval_formatting() {
        assert_eq!(format_interval(0), "<10m");
        assert_eq!(format_interval(1), "1d");
        assert_eq!(format_interval(10), "10d");
        assert_eq!(format_interval(30), "1mo");
        assert_eq!(format_interval(45), "1.5mo");
        assert_eq!(format_interval(365), "1y");
        assert_eq!(format_interval(548), "1.5y");
    }
}
