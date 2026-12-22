//! Bulk changes to many files (find and replace, tag renaming): preview, apply, undo.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BulkOp {
    /// Plain text: nothing in `find` or `with` is special.
    Replace { find: String, with: String, match_case: bool, whole_word: bool },
    /// Rename the tag `old` to `new` everywhere, merging if `new` exists.
    Tag { old: String, new: String },
}

/// One place that can be changed. `start..end` are byte offsets in the file.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkMatch {
    pub start: u64,
    pub end: u64,
    /// 1-based.
    pub line: u32,
    /// The text of the line around the match.
    pub before: String,
    pub text: String,
    pub after: String,
    /// What takes its place. Empty: it is removed.
    pub result: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkFile {
    pub root: u32,
    pub path: String,
    /// Version of the content the matches were found in; empty if no file is written.
    pub version: String,
    pub matches: Vec<BulkMatch>,
    /// Matches in this file that are not listed, and so are not changed.
    pub hidden: u32,
    /// Stored tags of this file that would be renamed.
    pub stored: Vec<String>,
}

/// A file that was left alone, and why.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkSkip {
    pub root: u32,
    /// Empty: the whole library.
    pub path: String,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkPreview {
    pub files: Vec<BulkFile>,
    pub skipped: Vec<BulkSkip>,
    /// Things to know before applying (matches not listed, places left alone).
    pub notes: Vec<String>,
}

/// What the user ticked of one previewed file.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkPick {
    pub root: u32,
    pub path: String,
    pub version: String,
    pub ranges: Vec<(u64, u64)>,
    pub stored: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkDone {
    pub root: u32,
    pub path: String,
    /// Places changed (or restored).
    pub count: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkReport {
    pub changed: Vec<BulkDone>,
    pub skipped: Vec<BulkSkip>,
    pub notes: Vec<String>,
    /// There is something Undo can put back.
    pub can_undo: bool,
}
