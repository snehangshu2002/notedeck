//! New versions of NoteDeck: what the backend tells the UI, and the small part of Markdown that
//! `CHANGELOG.md` and release notes are written in.

use serde::{Deserialize, Serialize};

/// How this copy of NoteDeck gets a new version.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum UpdateWay {
    /// NoteDeck downloads and installs it (Windows setup, AppImage).
    Itself,
    /// apt installs it; the website shows the command.
    Apt,
    /// The user downloads it, or another package manager brings it.
    #[default]
    Manual,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum UpdatePhase {
    /// Nothing newer is known.
    #[default]
    None,
    /// There is a newer version, and the user has to get it.
    Available,
    Downloading,
    /// Downloaded and checked: a relaunch installs it.
    Ready,
    /// A package manager has already replaced the program: a relaunch is all that is left.
    Installed,
}

/// `update_status`, and the payload of the `update-status` event.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateStatus {
    pub current: String,
    pub way: UpdateWay,
    pub phase: UpdatePhase,
    /// The newer version and what changed in it ("" while `phase` is `None`).
    pub version: String,
    pub notes: String,
    /// Of the download.
    pub percent: u8,
    pub checking: bool,
    /// When the last check got an answer, in Unix seconds (0: not since the start).
    pub checked_at: i64,
    /// Why the last check or download failed ("": it didn't).
    pub error: String,
    /// Checks happen by themselves.
    pub automatic: bool,
    /// What changed in this version, until the user has looked at it after an update.
    pub news: String,
}

/// The text under the heading of `version` in a changelog (`## 1.2.3 (2026-01-31)`).
pub fn section<'a>(changelog: &'a str, version: &str) -> Option<&'a str> {
    let mut start = None;
    let mut at = 0;
    for line in changelog.split_inclusive('\n') {
        if let Some(title) = line.strip_prefix("## ") {
            if let Some(start) = start {
                return Some(changelog[start..at].trim());
            }
            if title.split_whitespace().next() == Some(version) {
                start = Some(at + line.len());
            }
        }
        at += line.len();
    }
    start.map(|s| changelog[s..].trim())
}

/// A piece of text inside a line.
#[derive(Clone, Debug, PartialEq)]
pub enum Span {
    Plain(String),
    Bold(String),
    Code(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Heading(String),
    Items(Vec<Vec<Span>>),
    Text(Vec<Span>),
}

/// `**bold**` and `` `code` ``; a mark without its partner is ordinary text.
fn spans(mut text: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut plain = String::new();
    while !text.is_empty() {
        let found = [("**", true), ("`", false)].into_iter().find_map(|(mark, bold)| {
            let rest = text.strip_prefix(mark)?;
            let end = rest.find(mark).filter(|&e| e > 0)?;
            Some((rest[..end].to_string(), bold, &rest[end + mark.len()..]))
        });
        if let Some((inner, bold, rest)) = found {
            if !plain.is_empty() {
                out.push(Span::Plain(std::mem::take(&mut plain)));
            }
            out.push(if bold { Span::Bold(inner) } else { Span::Code(inner) });
            text = rest;
        } else {
            let c = text.chars().next().unwrap_or_default();
            plain.push(c);
            text = &text[c.len_utf8()..];
        }
    }
    if !plain.is_empty() {
        out.push(Span::Plain(plain));
    }
    out
}

/// Release notes as blocks. Everything that is not a heading or a list is plain text, so notes
/// can never bring markup of their own into the app.
pub fn blocks(notes: &str) -> Vec<Block> {
    #[derive(PartialEq)]
    enum Open {
        No,
        Item,
        Text,
    }
    let mut raw: Vec<(Open, String)> = Vec::new();
    let mut open = Open::No;
    for line in notes.lines() {
        let t = line.trim();
        if t.is_empty() {
            open = Open::No;
        } else if t.starts_with('#') {
            raw.push((Open::No, t.trim_start_matches('#').trim().to_string()));
            open = Open::No;
        } else if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            raw.push((Open::Item, item.trim().to_string()));
            open = Open::Item;
        } else if open != Open::No {
            // A line that goes on.
            if let Some((_, text)) = raw.last_mut() {
                text.push(' ');
                text.push_str(t);
            }
        } else {
            raw.push((Open::Text, t.to_string()));
            open = Open::Text;
        }
    }
    let mut out: Vec<Block> = Vec::new();
    for (kind, text) in raw {
        match (kind, out.last_mut()) {
            (Open::No, _) => out.push(Block::Heading(text)),
            (Open::Text, _) => out.push(Block::Text(spans(&text))),
            (Open::Item, Some(Block::Items(items))) => items.push(spans(&text)),
            (Open::Item, _) => out.push(Block::Items(vec![spans(&text)])),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "# Changelog\n\nIntro.\n\n## Unreleased\n\n- Soon\n\n## 0.4.0 (2027-01-05)\n\n### New\n\n- One\n- Two\n\n## 0.3.1 (2026-12-23)\n- Old\n";

    #[test]
    fn a_version_has_its_own_section() {
        assert_eq!(section(LOG, "0.4.0"), Some("### New\n\n- One\n- Two"));
        assert_eq!(section(LOG, "0.3.1"), Some("- Old"));
        assert_eq!(section(LOG, "0.3"), None);
        assert_eq!(section(LOG, "0.4.1"), None);
    }

    #[test]
    fn notes_become_blocks_of_text() {
        let plain = |s: &str| Span::Plain(s.into());
        assert_eq!(
            blocks("### New\n\n- **Fast** start\n  and `code`\n- Two\n\nThe end <b>x</b>"),
            [
                Block::Heading("New".into()),
                Block::Items(vec![
                    vec![Span::Bold("Fast".into()), plain(" start and "), Span::Code("code".into())],
                    vec![plain("Two")],
                ]),
                Block::Text(vec![plain("The end <b>x</b>")]),
            ]
        );
        assert_eq!(blocks("2 ** 3 and ` alone, é"), [Block::Text(vec![plain("2 ** 3 and ` alone, é")])]);
        assert!(blocks("\n\n").is_empty());
    }
}
