//! Optional Google Tasks and Calendar sync. No token or client secret ever crosses to the UI,
//! so none of these types holds one.

use serde::{Deserialize, Serialize};

/// The parts of Google the user can allow separately.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GoogleParts {
    pub tasks: bool,
    pub calendar: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GoogleAccount {
    pub email: String,
    /// What the user asked for when signing in.
    pub wanted: GoogleParts,
    /// What Google allowed, which can be less.
    pub granted: GoogleParts,
    /// There is no usable keyring: the sign-in is forgotten when NoteDeck closes.
    pub session_only: bool,
    /// Google no longer accepts the sign-in (or it is gone): sign in again. Data is kept.
    pub needs_reconnect: bool,
    /// The OAuth client of the sign-in (not a secret).
    pub client_id: String,
    /// That client is NoteDeck's own.
    pub uses_builtin: bool,
}

/// What `google_status` returns; `google-changed` says to ask again.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GoogleStatus {
    /// This build has NoteDeck's own OAuth client.
    pub builtin_client: bool,
    /// The user's own client ID ("": none).
    pub own_client_id: String,
    pub own_secret_saved: bool,
    /// There is no usable keyring: the saved secret is forgotten when NoteDeck closes.
    pub own_secret_session_only: bool,
    /// A sign-in is waiting for the browser.
    pub connecting: bool,
    /// The stored data is damaged or from a newer NoteDeck; it can only be removed.
    pub unreadable: bool,
    pub account: Option<GoogleAccount>,
    /// Why the last sign-in failed, or why Google can't be used at all.
    pub error: Option<String>,
    /// Changes not sent to Google yet; a disconnect drops them (notes keep their text).
    pub waiting: u32,
    /// Of those, changes of events that can't be sent because Calendar is not allowed now.
    pub calendar_blocked: u32,
}

/// What `google_disconnect` returns. The local data is gone either way.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GoogleDisconnected {
    /// Something the user still has to do by hand.
    pub warning: Option<String>,
}

// ------------------------------------------------------------------ Tasks sync

/// What `google_sync_status` and `google_sync_now` return.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SyncStatus {
    /// Unix seconds of the last round that got through.
    pub last_sync: Option<u64>,
    pub running: bool,
    /// Changes made here that Google does not have yet.
    pub waiting: u32,
    /// Of those, changes of events that can't be sent because Calendar is not allowed now.
    pub calendar_blocked: u32,
    /// Questions without an answer (`google_questions`).
    pub questions: u32,
    pub error: Option<String>,
    /// The same two for Google Calendar, which syncs on its own.
    pub calendar_last_sync: Option<u64>,
    pub calendar_error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TaskListInfo {
    pub id: String,
    pub title: String,
    /// Its tasks are listed in NoteDeck.
    pub shown: bool,
    /// Sent tasks go here.
    pub target: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SendState {
    #[default]
    Sent,
    /// Linked, and sent later.
    Waiting,
    /// Nothing was done.
    Failed,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SendResult {
    pub state: SendState,
    pub message: Option<String>,
}

/// A task that is only in Google.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GoogleTask {
    pub id: String,
    pub list_id: String,
    pub list: String,
    pub title: String,
    pub checked: bool,
    pub due: Option<String>,
    /// A change of it is still to be sent.
    pub waiting: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GoogleTaskList {
    /// The tasks of the chosen bucket.
    pub tasks: Vec<GoogleTask>,
    /// In the order of `Bucket::ALL`.
    pub counts: [usize; 5],
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum GoogleTaskChange {
    Checked(bool),
    /// `None` removes the date.
    Due(Option<String>),
    /// Ask the user first.
    Delete,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuestionKind {
    /// Both sides changed `field`. Answers: `UseNote`, `UseGoogle`.
    #[default]
    Conflict,
    /// The linked line is gone from the notes. Answers: `DeleteInGoogle`, `Unlink`.
    Gone,
    /// Two lines have the same ID. Answers: `Line` (when `lines` can be chosen), `Unlink`.
    Duplicate,
    /// The linked line can't be found. Answer: `Unlink`.
    NotFound,
    /// A task that was to be deleted changed in Google since. Answers: `DeleteInGoogle`,
    /// `UseGoogle` (keep it).
    DeleteChanged,
    /// A field of an event was changed here and in Google. Answers: `UseNote` (my change),
    /// `UseGoogle`.
    EventConflict,
    /// An event with a waiting change was deleted in Google. Answers: `LetGo`, `CreateAgain`.
    EventDeleted,
    /// An event has guests the user was not asked about. Answers: `Email`, `LetGo`.
    EventGuests,
    /// An event that was to be deleted changed in Google since. Answers: `DeleteInGoogle`,
    /// `UseGoogle` (keep it).
    EventDeleteChanged,
    /// Google (or NoteDeck) refused a change of an event. Answers: `Retry`, `LetGo`.
    EventFailed,
    /// A single event repeats now, or a series does not repeat as it did. Answers: `LetGo`,
    /// and `UseNote` where the change of the series can still be made.
    EventRepeatChanged,
    /// The ID was taken off the linked line, which is still there. Answers: `Line` (link that
    /// line again, when `lines` can be chosen), `Unlink`.
    IdRemoved,
}

/// One field of an event that differs.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct EventDiff {
    /// `Title`, `Place`, `Description` or `Time`.
    pub field: String,
    pub mine: String,
    pub google: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct QuestionLine {
    pub root: u32,
    pub path: String,
    pub line: u32,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Question {
    pub id: i64,
    pub kind: QuestionKind,
    /// The task's title.
    pub title: String,
    /// The note it is linked in; `None` for a task only in Google.
    pub root: Option<u32>,
    pub path: String,
    /// `title`, `due` or `done` for a conflict.
    pub field: String,
    /// The value in the note (or, for a task only in Google, the one chosen here): a title, a
    /// `YYYY-MM-DD` date ("" for none), or `true` / `false` for done.
    pub note_value: String,
    pub google_value: String,
    /// Why one side can't be written, when that is so.
    pub detail: String,
    pub lines: Vec<QuestionLine>,
    /// `Line` answers are possible.
    pub choose_line: bool,
    /// What was asked, as one value: `google_answer` takes it back.
    pub revision: String,
    /// A conflict where `UseNote` / `UseGoogle` can be carried out.
    pub can_use_note: bool,
    pub can_use_google: bool,
    /// For a question about an event.
    pub fields: Vec<EventDiff>,
    /// `CreateAgain` is possible.
    pub can_create_again: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Answer {
    UseNote,
    UseGoogle,
    DeleteInGoogle,
    Unlink,
    Line { root: u32, path: String, line: u32 },
    LetGo,
    CreateAgain,
    Email(bool),
    Retry,
}

/// The meeting note there is of an event.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MeetingFound {
    pub note: crate::daily::NoteRef,
    /// The name of its library when that is not the one meeting notes are made in: such a
    /// note is only opened after asking.
    pub library: Option<String>,
}
