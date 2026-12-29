//! Comments on a note. They are kept in the library's data, never in the note's file.

use serde::{Deserialize, Serialize};

/// Longest text of one comment, in characters.
pub const MAX_BODY: usize = 10_000;
/// Longest quoted text an anchor keeps, in characters (a longer one keeps its start and end).
pub const MAX_QUOTE: usize = 600;
/// Longest text kept before and after the quote, and of its end.
pub const MAX_CONTEXT: usize = 80;

/// Where a thread belongs. The text is the visible text of the note: without Markdown marks,
/// white space runs as one space (`editor/src/anchor.js`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct CommentAnchor {
    /// "text", "block" (a whole block) or "page".
    pub kind: String,
    /// The commented text, or its first `MAX_QUOTE` characters.
    pub quote: String,
    pub before: String,
    pub after: String,
    /// The end of a quote that was cut, and the whole length then.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tail: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub len: u32,
    /// Approximate place in the visible text.
    pub pos: u32,
    /// The block id of the block the text is in, if it has one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub block: String,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// One comment as the app shows it. Times are milliseconds since 1970.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct NoteComment {
    pub id: String,
    /// The id of the thread's first comment (its own id for that one).
    pub thread: String,
    pub body: String,
    pub created: i64,
    pub edited: i64,
    /// When the thread was resolved; 0 while it is open. Only the first comment has it.
    pub resolved: i64,
    /// Only the first comment of a thread has one.
    pub anchor: Option<CommentAnchor>,
}

/// A new anchor for a thread (`comment_anchors`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct CommentMove {
    pub id: String,
    pub anchor: CommentAnchor,
}
