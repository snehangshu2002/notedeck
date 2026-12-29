//! Types that cross the Tauri IPC boundary, shared by `src-tauri` and `ui-wasm`.
//!
//! Serde only (no Tauri, no web-sys), so both a native and a wasm32 build can use it. The JSON
//! is exactly what the backend sent before the types were shared: fields that used to be
//! `&'static str` are `String` (same JSON), `Root::path` is a `String` (a `PathBuf` serializes
//! as a string), and `Option`/default/skip attributes are unchanged. Types the UI only reads
//! carry `#[serde(default)]` so a field the backend adds later cannot break old UI builds.

pub mod ai;
pub mod calendar;
pub mod comments;
pub mod daily;
pub mod google;
pub mod ocr;
pub mod page;
pub mod shortcuts;
pub mod updates;

mod bulk;
pub use bulk::*;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

mod tasks;
pub use tasks::*;

// ------------------------------------------------------------------ config

/// A library root (`Config::roots`). `path` is a native path, kept as a string (a `PathBuf`
/// serializes as a string, so the JSON is the same).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Root {
    pub id: u32,
    pub path: String,
    pub name: String,
}

/// Root ids from here on are single files opened without their folder. They are never saved.
pub const LOOSE_ROOT: u32 = 1 << 30;

impl Root {
    /// One file opened on its own (see `LOOSE_ROOT`).
    pub fn is_loose(&self) -> bool {
        self.id >= LOOSE_ROOT
    }

    /// A folder on a server, opened over SSH.
    pub fn is_ssh(&self) -> bool {
        self.path.starts_with("ssh://")
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TabRef {
    pub root: u32,
    pub path: String,
    /// A preview tab: the next file (or folder) opened from the tree takes its place.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview: bool,
}

/// A custom UI theme imported from a JSON file (validated by `theme::parse_theme` in the backend).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct CustomTheme {
    /// Stable id used in `Config::theme` as `custom:<id>`.
    pub id: String,
    pub name: String,
    /// "light" | "dark": the built-in palette the overrides sit on.
    pub base: String,
    /// CSS custom property (from `COLOR_KEYS`) -> validated colour.
    pub colors: BTreeMap<String, String>,
    /// CSS `font-family` value for the interface, already quoted.
    pub font_ui: Option<String>,
    /// CSS `font-family` value for code and figures, already quoted.
    pub font_mono: Option<String>,
    /// Base corner radius in px (0–16).
    pub radius: Option<u32>,
}

/// App configuration as `get_config` returns it and `config.json` stores it. Missing fields
/// take the defaults below and unknown fields are ignored, so old config files and newer
/// backends both load.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Config {
    pub roots: Vec<Root>,
    pub next_id: u32,
    /// "system" | "light" | "dark" | "custom:<id>"
    pub theme: String,
    pub font_size: u32,
    pub sidebar_width: u32,
    pub autosave: bool,
    pub default_editor_mode: String,
    pub open_tabs: Vec<TabRef>,
    /// Folders opened lately, newest first, also removed ones.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_folders: Vec<RecentFolder>,
    /// Single files opened lately, newest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_files: Vec<RecentFolder>,
    /// "auto" | "tectonic" | "pdflatex" | "xelatex" | "lualatex"
    pub latex_engine: String,
    /// Themes imported from JSON files; `theme` selects one as `custom:<id>`.
    pub custom_themes: Vec<CustomTheme>,
    /// Store companion `.notes.md` sidecars next to their source file instead of inside `.notedeck/sidecars/`.
    pub adjacent_sidecars: bool,
    /// Libraries whose git repository is pulled and pushed automatically.
    pub git_auto_sync: Vec<u32>,
    /// Shared folders: saved changes are also committed automatically.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub git_auto_commit: Vec<u32>,
    /// Seconds between automatic git syncs.
    pub git_sync_interval: u32,
    /// Main documents chosen for LaTeX projects or files (latex).
    pub latex_mains: Vec<LatexMain>,
    /// Version history: days a version is kept (0: no age limit). Not written when it is the
    /// default, so a config file only holds limits that were changed.
    #[serde(skip_serializing_if = "is_default_history_days")]
    pub history_days: u32,
    /// Version history: largest total size in MB (0: no size limit).
    #[serde(skip_serializing_if = "is_default_history_max_mb")]
    pub history_max_mb: u32,
    /// Daily notes: the library they are in (0: the only one, else not chosen yet).
    #[serde(skip_serializing_if = "is_zero")]
    pub daily_root: u32,
    /// Folder of the daily notes in that library ("": its top folder).
    #[serde(skip_serializing_if = "is_default_daily_folder")]
    pub daily_folder: String,
    /// File name of a daily note without `.md` (`daily::format_date`).
    #[serde(skip_serializing_if = "is_default_daily_format")]
    pub daily_format: String,
    /// Template for a new daily note, a path in the templates library ("": none).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub daily_template: String,
    /// Library of the templates folder (0: the daily notes library).
    #[serde(skip_serializing_if = "is_zero")]
    pub template_root: u32,
    /// Folder whose files are templates.
    #[serde(skip_serializing_if = "is_default_template_folder")]
    pub template_folder: String,
    /// Where quick capture writes: "daily" (today's note) or "inbox".
    #[serde(skip_serializing_if = "is_default_capture_target")]
    pub capture_target: String,
    /// The inbox file, a path in the daily notes library.
    #[serde(skip_serializing_if = "is_default_inbox_file")]
    pub inbox_file: String,
    /// Searches the user named, in the order they were saved.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub saved_searches: Vec<SavedSearch>,
    /// Pasted and dropped pictures go beside the note instead of into its `assets` folder.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub images_beside_note: bool,
    /// The user's own Google OAuth client ID ("": the one built into NoteDeck, if any).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub google_client_id: String,
    /// The secret of that client is in the system keyring (the secret itself is never here).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub google_client_secret_saved: bool,
    /// Folder of new meeting notes in the daily notes library ("": its top folder).
    #[serde(skip_serializing_if = "is_default_meeting_folder")]
    pub meeting_folder: String,
    /// Markdown template for a meeting note, a path in the templates library ("": the built-in
    /// layout).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub meeting_template: String,
    /// No desktop reminders before Google Calendar events (they are on once it is connected).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub event_reminders_off: bool,
    /// One desktop notification a day with the tasks that are due.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub task_summary: bool,
    /// When, as local `HH:MM`.
    #[serde(skip_serializing_if = "is_default_summary_time")]
    pub task_summary_time: String,
    /// AI clients on this computer may use NoteDeck (its MCP server answers them).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mcp_enabled: bool,
    /// The libraries open to AI clients. One without an entry is closed to them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_access: Vec<McpAccess>,
    /// AI clients may run notebook cells and compile LaTeX.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mcp_run_code: bool,
    /// AI clients may read and change the user's Google Calendar.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mcp_calendar: bool,
    /// Don't look for new versions of NoteDeck by itself.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub update_check_off: bool,
    /// The version whose news the user has seen.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub seen_version: String,
    /// Keyboard shortcuts the user changed (`shortcuts::Overrides`); the others are the defaults.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub shortcuts: shortcuts::Overrides,
}

/// An entry of `Config::recent_folders` or `recent_files`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RecentFolder {
    /// A local path, or `ssh://…` (never with a password).
    pub path: String,
    pub name: String,
    /// Unix seconds.
    pub opened: i64,
}

/// The longest either list of recents gets.
pub const RECENT_LIMIT: usize = 15;

/// Put a place at the front of a list of recents, once.
pub fn note_recent(list: &mut Vec<RecentFolder>, path: &str, name: &str, now: i64) {
    list.retain(|r| r.path != path);
    list.insert(0, RecentFolder { path: path.to_string(), name: name.to_string(), opened: now });
    list.truncate(RECENT_LIMIT);
}

/// `recent_places`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RecentPlaces {
    pub folders: Vec<RecentPlace>,
    pub files: Vec<RecentPlace>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RecentPlace {
    pub path: String,
    pub name: String,
    pub opened: i64,
    /// A local path that is not there now.
    pub missing: bool,
}

/// `open_path`: where a folder or file from outside is shown.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Opened {
    pub root: Root,
    /// `""`: the library itself.
    pub path: String,
    pub is_dir: bool,
    /// The library is new.
    pub added: bool,
    /// One file opened without its folder: `root` is not in `Config::roots`, and `path` is its name.
    pub loose: bool,
    /// Nothing was opened: this very large folder would become a library, so ask first.
    pub ask: String,
}

/// What AI clients may do in a library (`Config::mcp_access`). A library without an entry is closed to them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct McpAccess {
    pub root: u32,
    #[serde(default)]
    pub write: bool,
}

/// `mcp_setup`: what a client needs to start NoteDeck's MCP server.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct McpSetup {
    /// Client configuration (JSON) to copy.
    pub json: String,
    /// Command that adds the server to Claude Code.
    pub claude_code: String,
}

/// `mcp_activity`: one change an AI client made, or tried to. Never holds contents.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct McpActivity {
    /// Seconds since 1970.
    pub time: i64,
    /// The name the client gave itself; "" when it gave none.
    pub client: String,
    pub tool: String,
    /// The tool in plain words; filled when the list is read.
    pub title: String,
    pub library: String,
    pub path: String,
    pub new_path: String,
    /// The other library of a copy or move.
    pub to_library: String,
    pub ok: bool,
    /// Why it did not work, in a few words.
    pub error: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SavedSearch {
    pub name: String,
    pub query: String,
    pub match_case: bool,
    pub whole_word: bool,
}

const HISTORY_DAYS: u32 = 30;
const HISTORY_MAX_MB: u32 = 1024;

fn is_default_history_days(days: &u32) -> bool {
    *days == HISTORY_DAYS
}

fn is_default_history_max_mb(mb: &u32) -> bool {
    *mb == HISTORY_MAX_MB
}

fn is_default_meeting_folder(s: &str) -> bool {
    s == "Meetings"
}

fn is_default_summary_time(s: &str) -> bool {
    s == "09:00"
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_default_daily_folder(s: &str) -> bool {
    s == "Daily"
}

fn is_default_daily_format(s: &str) -> bool {
    s == "YYYY-MM-DD"
}

fn is_default_template_folder(s: &str) -> bool {
    s == "Templates"
}

fn is_default_capture_target(s: &str) -> bool {
    s == "daily"
}

fn is_default_inbox_file(s: &str) -> bool {
    s == "Inbox.md"
}

/// What became of picture files dropped on a note: link destinations relative to the note, and
/// why the others were not added.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct ImageImport {
    pub links: Vec<String>,
    pub errors: Vec<String>,
}

/// One earlier version of a file.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HistoryVersion {
    pub id: i64,
    /// Unix time, in seconds.
    pub time: i64,
    pub size: u64,
    /// Why it was kept: "save", or what was about to happen.
    pub reason: String,
}

/// A version of a file (or companion note) next to what is there now.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HistoryPreview {
    /// Version of what is there now (`""`: no file). A restore sends it back as `expected`.
    pub current: String,
    /// What is there now is exactly this version.
    pub same: bool,
    /// The version as text; `None` when it has no text form. Long text is cut.
    pub text: Option<String>,
    pub cut: bool,
    /// From the version to what is there now. Empty without a text form. One line more than
    /// `HISTORY_PREVIEW_LINES` says that more differences follow.
    pub diff: Vec<DiffLine>,
}

/// Longest preview or comparison of a version, in lines.
pub const HISTORY_PREVIEW_LINES: usize = 2000;

/// A main document chosen by hand in the LaTeX editor.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LatexMain {
    pub root: u32,
    /// A project folder with a trailing slash ("Thesis/", "/" for the library root), or one file.
    pub scope: String,
    /// Library-relative path of the main file; empty: the file itself is compiled.
    pub main: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            roots: Vec::new(),
            next_id: 1,
            theme: "system".into(),
            font_size: 15,
            sidebar_width: 290,
            autosave: true,
            default_editor_mode: "view".into(),
            open_tabs: Vec::new(),
            recent_folders: Vec::new(),
            recent_files: Vec::new(),
            latex_engine: "auto".into(),
            custom_themes: Vec::new(),
            adjacent_sidecars: false,
            git_auto_sync: Vec::new(),
            git_auto_commit: Vec::new(),
            git_sync_interval: 60,
            latex_mains: Vec::new(),
            history_days: HISTORY_DAYS,
            history_max_mb: HISTORY_MAX_MB,
            daily_root: 0,
            daily_folder: "Daily".into(),
            daily_format: "YYYY-MM-DD".into(),
            daily_template: String::new(),
            template_root: 0,
            template_folder: "Templates".into(),
            capture_target: "daily".into(),
            inbox_file: "Inbox.md".into(),
            saved_searches: Vec::new(),
            images_beside_note: false,
            google_client_id: String::new(),
            google_client_secret_saved: false,
            meeting_folder: "Meetings".into(),
            meeting_template: String::new(),
            event_reminders_off: false,
            task_summary: false,
            task_summary_time: "09:00".into(),
            mcp_enabled: false,
            mcp_access: Vec::new(),
            mcp_run_code: false,
            mcp_calendar: false,
            update_check_off: false,
            seen_version: String::new(),
            shortcuts: BTreeMap::new(),
        }
    }
}

// ------------------------------------------------------------------ git & collaboration

/// One changed file in `git status` (paths relative to the library).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GitFile {
    pub path: String,
    /// Staged status letter (`M`, `A`, `D`, `R`, `?`, `U`, or space).
    pub index: String,
    /// Unstaged status letter.
    pub worktree: String,
    /// Old path of a rename.
    pub orig: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GitStatus {
    pub is_repo: bool,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub has_remote: bool,
    pub files: Vec<GitFile>,
    /// Repository-relative paths staged outside the library folder: a commit includes them.
    #[serde(default)]
    pub outside_staged: Vec<String>,
    pub auto_sync: bool,
    /// Saved changes are committed automatically; `can_auto_commit`: the folder allows it.
    #[serde(default)]
    pub auto_commit: bool,
    #[serde(default)]
    pub can_auto_commit: bool,
    /// Both sides changed the same thing: a question is waiting.
    #[serde(default)]
    pub question: bool,
    /// What the last automatic sync did, or why it failed.
    pub last_sync: Option<String>,
    pub last_sync_ok: bool,
    pub last_sync_at: i64,
    /// Commit ids of HEAD and of the upstream branch: the commit list is read again when they change.
    #[serde(default)]
    pub head: Option<String>,
    #[serde(default)]
    pub upstream_head: Option<String>,
}

/// The git repositories of a library.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GitRepos {
    /// Folders relative to the library; "" is the library's own (possibly inside a bigger repository).
    pub repos: Vec<String>,
    /// The nearest folder with `.git` that contains the open file or folder.
    pub current: Option<String>,
}

/// One row of the commit list.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GitCommit {
    pub id: String,
    pub short: String,
    pub author: String,
    /// Author date, unix seconds.
    pub date: i64,
    pub subject: String,
    pub merge: bool,
    pub unpushed: bool,
}

/// One page of the commit history.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GitLog {
    pub commits: Vec<GitCommit>,
    /// Commits of the upstream that HEAD doesn't have (first page only).
    pub incoming: Vec<GitCommit>,
    pub incoming_more: bool,
    /// Older commits can be loaded.
    pub more: bool,
    pub shallow: bool,
    /// Where the listing started: pass it back for the next page.
    pub head: String,
}

/// A file changed by a commit; paths are relative to the repository's top folder.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GitChange {
    pub path: String,
    /// `M`, `A`, `D`, `R`, `C` or `T`.
    pub status: String,
    pub orig: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GitCommitInfo {
    pub id: String,
    pub short: String,
    pub author: String,
    pub email: String,
    pub date: i64,
    pub message: String,
    pub parents: u32,
    /// Compared with the first parent.
    pub files: Vec<GitChange>,
    /// There are more files than listed.
    pub truncated: bool,
    /// The panel's folder inside the repository ("" at the top, else ending in `/`).
    pub prefix: String,
}

/// Who you are to collaborators (from your git config).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct CollabIdentity {
    pub name: String,
    pub email: String,
}

/// Answer to joining a file's editing room.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct CollabJoin {
    /// Others already editing (0: load the text from the file).
    pub peers: u32,
    /// This client's number in the relay.
    pub id: u32,
    pub identity: CollabIdentity,
}

// ------------------------------------------------------------------ library

/// One entry of `list_tree` (folders first, hidden entries skipped).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Node {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    /// `library::kind_of`, or "folder".
    pub kind: String,
    pub size: u64,
    pub modified: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<Node>>,
}

/// Where a search term first occurs inside a file.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct MatchLocation {
    /// 1-based PDF page.
    pub page: Option<u32>,
    /// 1-based line of a Markdown, LaTeX or text file.
    pub line: Option<u32>,
}

/// One row of the search palette: a name match or a full-text hit.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SearchResult {
    pub root: u32,
    pub path: String,
    pub name: String,
    /// `library::kind_of`, or "folder".
    pub kind: String,
    #[serde(default)]
    pub is_dir: bool,
    /// HTML-escaped snippet with <mark> around matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    /// "name" (file/folder path matched), "file" (indexed contents) or "note" (companion note).
    #[serde(default)]
    pub source: String,
    /// "file" | "note" | "annotation"
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub match_kind: String,
    /// PDF page number for annotation hits (or direct page jump).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<i64>,
    /// Matching sheet name when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    /// 1-based line number when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
}

/// `get_meta`: tags, favorite flag and companion-note flag of one file.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Meta {
    pub tags: Vec<String>,
    pub favorite: bool,
    pub has_note: bool,
}

/// A favorite / recent / tagged file (`overview`, `files_with_tag`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub root: u32,
    pub path: String,
    pub name: String,
    /// `library::kind_of`, or "folder".
    pub kind: String,
    /// When it was last opened (unix seconds), for recent files; 0 otherwise.
    #[serde(default)]
    pub opened: i64,
}

/// Everything the sidebar's Favorites / Recent / Tags sections need.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Overview {
    pub favorites: Vec<Entry>,
    pub recent: Vec<Entry>,
    /// (tag, number of files)
    pub tags: Vec<(String, i64)>,
}

/// One autocomplete suggestion from `list_link_targets` (for `[[wikilink]]` completion).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct LinkTarget {
    pub path: String,
    pub name: String,
    pub title: String,
    pub ext: String,
    /// `library::kind_of`
    pub kind: String,
}

/// One incoming link returned by `get_backlinks`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Backlink {
    pub src_path: String,
    pub title: String,
    pub snippet: String,
    pub fragment: Option<String>,
    /// 'wikilink' | 'embed' | 'tex_cite' | 'tex_input'
    pub kind: String,
}

/// Canonical resolution returned by `resolve_link`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ResolvedLink {
    pub path: String,
    pub fragment: Option<String>,
}

/// One node of `get_graph_data`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GraphNode {
    pub id: String,
    pub path: String,
    pub label: String,
    pub ext: String,
    pub tag_count: usize,
    pub degree: usize,
}

/// One directed edge of `get_graph_data`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub kind: String,
}

/// Graph payload returned by `get_graph_data`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GraphData {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

/// Return value of `rename_entry` and `move_entry`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct RenameResult {
    pub path: String,
    pub updated_links: usize,
}

/// One file row returned by `query_folder_view` (Table and Gallery views).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct FolderViewRow {
    pub path: String,
    pub name: String,
    pub title: String,
    pub ext: String,
    /// `library::kind_of`
    pub kind: String,
    pub modified: i64,
    pub size: i64,
    pub favorite: bool,
    pub has_note: bool,
    pub tags: Vec<String>,
    /// Property key -> stringified value.
    pub props: BTreeMap<String, String>,
    /// Property key -> detected type (`string`, `number`, `bool`, `list`, `date`, `null`, `object`).
    pub prop_types: BTreeMap<String, String>,
    pub page_count: Option<i64>,
    pub sheet_names: Option<Vec<String>>,
    pub slide_count: Option<i64>,
}

/// Response payload returned by `query_folder_view`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct FolderViewResult {
    pub folder: String,
    pub rows: Vec<FolderViewRow>,
    pub prop_keys: Vec<String>,
    pub all_tags: Vec<String>,
    pub all_exts: Vec<String>,
}

/// One `[[link]]` in a property of the file `from`, for `resolve_relations`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[serde(default)]
pub struct RelationLink {
    pub from: String,
    /// What stands between the brackets.
    pub target: String,
}

/// The file a relation links to, with its properties.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct RelationNote {
    pub path: String,
    pub title: String,
    pub props: BTreeMap<String, String>,
    pub prop_types: BTreeMap<String, String>,
}

/// Non-destructive highlight/comment attached to a PDF page (mirrored to `.notes.md` sidecar).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct PdfAnnotation {
    pub id: String,
    pub path: String,
    pub page: i64,
    pub rect_json: String,
    pub quote: String,
    pub comment: String,
    pub color: String,
    pub updated: i64,
}

/// Cross-format live embed payload returned by `resolve_embed`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct EmbedContent {
    /// `"sheet"` | `"latex"` | `"pdf"` | `"html"` | `"image"` | `"markdown"` | `"missing"`
    /// (images and notes only say which file it is; the UI loads them)
    pub kind: String,
    pub target: String,
    pub fragment: Option<String>,
    pub html: Option<String>,
    pub latex: Option<String>,
    pub page: Option<i64>,
    pub annot_quote: Option<String>,
    pub annot_comment: Option<String>,
    pub iframe_path: Option<String>,
    pub error: Option<String>,
    /// Bytes of a video, sound or other file.
    pub size: Option<u64>,
}

/// Return value of `refresh_latex_tables`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct LatexTableRefreshResult {
    pub updated_count: usize,
    pub content: String,
    /// Version of the file after the refresh (see `TextFile::version`).
    pub version: String,
}

// ------------------------------------------------------------------ rendered documents

/// One outline entry (h1–h4) from `render_markdown_full` / `render_docx`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HeadingItem {
    pub level: u8,
    pub text: String,
    /// Same value as the heading's `id` in the rendered HTML.
    pub slug: String,
    /// 0-based source line (Markdown), 0 otherwise.
    pub line: usize,
    /// Position among the outline items (and among the h1–h4 elements of the HTML).
    pub index: usize,
}

/// `word_stats` and the `stats` of rendered documents.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct WordStats {
    pub words: usize,
    pub chars: usize,
    pub reading_mins: usize,
}

/// `render_markdown_full`: HTML, outline and statistics from one parse.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Rendered {
    pub html: String,
    pub outline: Vec<HeadingItem>,
    pub stats: WordStats,
}

/// `render_docx`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DocxPreview {
    pub html: String,
    pub outline: Vec<HeadingItem>,
    pub stats: WordStats,
    /// Pass to `drop_preview` when the viewer closes.
    pub token: String,
}

/// `render_pptx`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PptxPreview {
    pub slide_count: usize,
    /// Slide size in EMU (914400 per inch).
    pub width: i64,
    pub height: i64,
    /// One HTML fragment per slide, in presentation order.
    pub slides: Vec<String>,
    /// Pass to `drop_preview` when the viewer closes.
    pub token: String,
}

// ------------------------------------------------------------------ spreadsheets

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SheetInfo {
    pub name: String,
    pub total_rows: usize,
    pub total_cols: usize,
}

/// Start of the error a save returns when the file changed since it was read; the version now
/// stored follows it. Nothing was written.
pub const CONFLICT_PREFIX: &str = "file-changed:";

/// `read_text`. `version` goes back with the next save, so an outside change is noticed.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TextFile {
    pub text: String,
    pub version: String,
    /// False when the file isn't UTF-8: `text` is then only an approximation, never saved back.
    pub editable: bool,
}

/// `nb_read`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct NotebookFile {
    pub notebook: serde_json::Value,
    pub version: String,
}

/// One line of `diff_with_disk`: ' ' same, '-' only in the stored file, '+' only in the
/// editor, '~' unchanged lines left out here.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DiffLine {
    pub tag: char,
    pub text: String,
}

/// `sheet_info`: what the viewer needs before it asks for any cells.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct BookInfo {
    pub writable: bool,
    pub format: String,
    pub truncated: bool,
    pub sheets: Vec<SheetInfo>,
    /// See `TextFile::version`.
    pub version: String,
}

/// One non-empty cell of `read_sheet_window` / `search_sheet`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SheetCell {
    /// 0-based row index.
    pub r: usize,
    /// 0-based column index.
    pub c: usize,
    /// Display value.
    pub value: String,
    /// Formula without leading '=', when present (serialized as `null` otherwise).
    pub formula: Option<String>,
    /// "string" | "number" | "bool" | "date" | "error" | "empty"
    pub kind: String,
}

/// One edit passed to `write_sheet`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SheetEdit {
    pub sheet: String,
    /// 0-based row index.
    pub r: usize,
    /// 0-based column index.
    pub c: usize,
    pub value: String,
}

// ------------------------------------------------------------------ LaTeX

/// One compiler problem.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Diagnostic {
    /// "error" | "warning"
    pub severity: String,
    /// Library-relative path when the file is inside the library.
    pub path: Option<String>,
    /// File name as shown to the user.
    pub file: String,
    pub line: Option<u32>,
    pub message: String,
}

/// `latex_compile`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CompileResult {
    pub ok: bool,
    pub cancelled: bool,
    /// Build id; pass it to `latex_pdf`, `latex_export` and the SyncTeX commands.
    pub job: String,
    /// Engine that ran ("pdflatex", "tectonic", …).
    pub engine: String,
    pub ms: u64,
    /// True when a PDF is available for this job (possibly from an earlier run).
    pub has_pdf: bool,
    /// The PDF is from this run. With `ok` false it was made in spite of errors.
    pub updated: bool,
    /// Library-relative path of the file that was compiled (differs from the
    /// open file when it names another with `% !TEX root`).
    pub main: String,
    /// True when the buffer was not compiled because the file points at another root.
    pub redirected: bool,
    pub diagnostics: Vec<Diagnostic>,
    /// End of the compiler log.
    pub log: String,
    /// A one-line note for the status bar (e.g. Tectonic's first-run download).
    pub notice: Option<String>,
    /// Identifies the PDF of this job (its modification time in ms); 0 when there is none.
    pub stamp: u64,
}

/// `latex_project`: the document a `.tex` file belongs to, and its last build.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LatexProject {
    /// Library-relative path of the main file; None when no document can be shown for this file.
    pub main: Option<String>,
    /// Why this main file: "magic" (`% !TEX root`), "file" or "project" (chosen by hand), "auto".
    pub how: String,
    /// The main file automatic detection finds.
    pub auto_main: Option<String>,
    /// False when the main document doesn't include this file.
    pub included: bool,
    /// The file can be compiled on its own.
    pub standalone: bool,
    /// Other main files of the project.
    pub candidates: Vec<String>,
    /// Files of the document, in document order (the main file first).
    pub files: Vec<String>,
    /// The `\input`/`\include` line that would add this file to the main file.
    pub include_line: Option<String>,
    pub job: String,
    pub has_pdf: bool,
    pub stamp: u64,
    /// The PDF was built from the files as they are on disk: nothing to compile.
    pub fresh: bool,
    /// Result of the last successful build, when `fresh`.
    pub result: Option<CompileResult>,
}

/// `latex_outline`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LatexOutline {
    pub items: Vec<LatexHeading>,
    pub files: Vec<LatexFile>,
}

/// A sectioning command of a LaTeX document.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LatexHeading {
    /// 0 part, 1 chapter, 2 section, 3 subsection, 4 subsubsection, 5 paragraph.
    pub level: u8,
    pub text: String,
    pub path: String,
    /// 1-based.
    pub line: u32,
}

/// A file of a LaTeX project.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LatexFile {
    pub path: String,
    /// Nesting of the includes (0 for the main file).
    pub depth: u8,
    /// "tex", "bib" or "unused" (a `.tex` file of the folder that the document doesn't include).
    pub kind: String,
    /// Included, but there is no such file.
    pub missing: bool,
}

/// `latex_engines`: one TeX engine and whether it is installed.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct EngineInfo {
    pub name: String,
    pub available: bool,
}

/// `latex_export`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ExportResult {
    pub path: String,
    pub exists: bool,
    pub written: bool,
}

/// `latex_forward` (SyncTeX): a place in the PDF.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PdfLoc {
    pub page: u32,
    /// Left edge, bp from the page's left.
    pub x: f64,
    /// Top edge of the text, bp from the page's top.
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// `latex_inverse` (SyncTeX): a place in the source.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SourceLoc {
    pub path: String,
    pub line: u32,
}

// ------------------------------------------------------------------ notebooks

/// Event emitted over Tauri channel/event (`nb-event`) from a running Jupyter kernel.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct NbEvent {
    pub kernel: String,
    pub parent_msg_id: String,
    pub kind: String,
    pub data: serde_json::Value,
}

/// One selectable Python environment or Jupyter kernelspec for running a notebook.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct NbKernelChoice {
    pub id: String,
    pub label: String,
    /// "venv" | "notedeck" | "kernelspec"
    pub kind: String,
    pub python: Option<String>,
    pub spec_name: Option<String>,
    pub language: Option<String>,
    pub has_ipykernel: bool,
    pub is_default: bool,
}

/// Return value when starting a Jupyter kernel.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct NbKernelStartResult {
    pub kernel_id: String,
    pub label: String,
    pub language: Option<String>,
}

/// Status of `uv` and NoteDeck's managed Jupyter Python environment (`<cache>/jupyter/env`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct NbEnvStatus {
    pub uv_path: Option<String>,
    pub env_path: String,
    pub env_ready: bool,
    pub env_python: Option<String>,
    pub running: bool,
}

/// Progress line emitted on the `nb-setup` event while setting up the managed Python env.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct NbSetupEvent {
    pub line: String,
    pub done: bool,
    pub ok: bool,
    pub error: Option<String>,
}

/// Both sides of a shared folder changed the same thing.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct MergeQuestion {
    /// The two commits it is about.
    pub head: String,
    pub upstream: String,
    pub files: Vec<MergeFile>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct MergeFile {
    pub path: String,
    /// "text" | "binary" | "deleted by me" | "deleted by them"
    pub kind: String,
    /// Clashing text as (mine, theirs).
    pub passages: Vec<(String, String)>,
}

/// What "Share folder" is about to do.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct ShareCheck {
    /// Set when the folder is shared already: nothing needs to be sent.
    pub link: Option<String>,
    pub files: u64,
    pub bytes: u64,
    /// Companion note files saved next to the files (a setting): they are sent too.
    pub notes: u64,
}

// ------------------------------------------------------------------ file kinds

/// File category by its lowercase extension: chooses the viewer and what is indexed.
pub fn kind_of_ext(ext: &str) -> &'static str {
    match ext {
        "html" | "htm" | "xhtml" => "html",
        "md" | "markdown" | "mdown" | "mkd" => "markdown",
        "pdf" => "pdf",
        "tex" | "ltx" | "latex" => "latex",
        "ipynb" => "notebook",
        "canvas" => "canvas",
        "docx" => "docx",
        "xlsx" | "xlsm" | "xls" | "ods" | "csv" | "tsv" => "sheet",
        "pptx" => "pptx",
        "doc" | "odt" | "rtf" | "ppt" | "odp" | "pps" | "ppsx" => "office",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "avif" | "ico" => "image",
        "txt" | "text" | "log" | "json" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "conf"
        | "xml" | "css" | "js" | "ts" | "py" | "rs" | "c" | "h" | "cpp" | "hpp" | "java"
        | "go" | "sh" | "bash" | "sql" | "org" | "rst" | "bib" | "sty" | "cls" | "lua" | "rb" | "php"
        | "kt" | "swift" | "cs" => "text",
        _ => "other",
    }
}

/// `kind_of_ext` for a path with '/'.
pub fn kind_of(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map_or("", |(_, ext)| ext);
    kind_of_ext(&ext.to_lowercase())
}

/// Kinds that have an editor.
pub const EDITABLE: &[&str] = &["markdown", "html", "text", "sheet", "latex", "notebook", "canvas"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recents_are_newest_first_once_and_few() {
        let mut list = Vec::new();
        for i in 0..RECENT_LIMIT + 3 {
            note_recent(&mut list, &format!("/p{i}"), "p", i as i64);
        }
        note_recent(&mut list, "/p9", "again", 100);
        assert_eq!(list.len(), RECENT_LIMIT);
        assert_eq!((list[0].path.as_str(), list[0].name.as_str(), list[0].opened), ("/p9", "again", 100));
        assert_eq!(list[1].path, format!("/p{}", RECENT_LIMIT + 2));
        assert_eq!(list.iter().filter(|r| r.path == "/p9").count(), 1);
        assert!(!list.iter().any(|r| r.path == "/p0"), "the oldest went");
    }

    #[test]
    fn node_round_trips_backend_json() {
        let json = r#"{"name":"a","path":"d/a.md","is_dir":false,"kind":"markdown","size":3,"modified":7}"#;
        let n: Node = serde_json::from_str(json).unwrap();
        assert_eq!(n.kind, "markdown");
        assert_eq!(serde_json::to_string(&n).unwrap(), json);
    }

    #[test]
    fn config_tolerates_missing_and_unknown_fields() {
        let c: Config = serde_json::from_str(r#"{"roots":[{"id":1,"path":"/x","name":"X"}],"future_field":1}"#).unwrap();
        assert_eq!(c.roots[0].name, "X");
        assert!(c.open_tabs.is_empty());
    }

    #[test]
    fn config_defaults_match_the_backend() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c, Config::default());
        // Fields added for Google sign-in: absent from old files, and not written while unused.
        assert!(c.google_client_id.is_empty() && !c.google_client_secret_saved);
        assert_eq!((c.meeting_folder.as_str(), c.meeting_template.as_str(), c.task_summary_time.as_str()), ("Meetings", "", "09:00"));
        assert!(!c.event_reminders_off && !c.task_summary);
        // Defaults are not written.
        let written = serde_json::to_string(&Config::default()).unwrap();
        assert!(!written.contains("meeting_") && !written.contains("task_summary") && !written.contains("event_reminders"), "{written}");
        assert!(!serde_json::to_string(&c).unwrap().contains("google"));
        // AI clients get nothing until the user allows it.
        assert!(!c.mcp_enabled && c.mcp_access.is_empty() && !c.mcp_run_code && !c.mcp_calendar);
        assert!(!written.contains("mcp_"), "{written}");
        let open: Config = serde_json::from_str(r#"{"mcp_enabled":true,"mcp_access":[{"root":3}]}"#).unwrap();
        assert_eq!(open.mcp_access, [McpAccess { root: 3, write: false }], "no level means read only");
        assert_eq!(serde_json::from_str::<Config>(&serde_json::to_string(&open).unwrap()).unwrap(), open);
        assert_eq!((c.next_id, c.theme.as_str(), c.font_size, c.sidebar_width), (1, "system", 15, 290));
        assert!(c.autosave);
        assert_eq!((c.default_editor_mode.as_str(), c.latex_engine.as_str()), ("view", "auto"));
        // The legacy file from before autosave / tabs / engines existed.
        let old: Config = serde_json::from_str(r#"{"roots":[],"next_id":2,"theme":"dark","font_size":16,"sidebar_width":300}"#).unwrap();
        assert!(old.autosave && old.open_tabs.is_empty() && old.custom_themes.is_empty());
        assert!(!old.images_beside_note, "pictures keep going to assets/");
        assert_eq!((old.next_id, old.theme.as_str(), old.latex_engine.as_str()), (2, "dark", "auto"));
        assert!(!old.adjacent_sidecars);
    }

    #[test]
    fn config_without_shortcuts_loads_and_changes_round_trip() {
        let old: Config = serde_json::from_str(r#"{"roots":[],"theme":"dark"}"#).unwrap();
        assert!(old.shortcuts.is_empty());
        assert!(!serde_json::to_string(&old).unwrap().contains("shortcuts"));
        let c: Config = serde_json::from_str(r#"{"shortcuts":{"save":[],"open-tasks":["Alt+T"]}}"#).unwrap();
        assert_eq!(c.shortcuts["open-tasks"], ["Alt+T"]);
        assert_eq!(serde_json::from_str::<Config>(&serde_json::to_string(&c).unwrap()).unwrap(), c);
    }

    #[test]
    fn old_config_loads_without_auto_commit() {
        let c: Config = serde_json::from_str(r#"{"git_auto_sync":[3]}"#).unwrap();
        assert!(c.git_auto_commit.is_empty());
    }

    #[test]
    fn config_round_trips_with_custom_themes() {
        let json = r##"{"roots":[{"id":3,"path":"/home/u/notes","name":"notes"}],"next_id":4,"theme":"custom:sepia","font_size":15,"sidebar_width":290,"autosave":false,"default_editor_mode":"split","open_tabs":[{"root":3,"path":"a/b.md"}],"latex_engine":"xelatex","custom_themes":[{"id":"sepia","name":"Sepia","base":"light","colors":{"--bg":"#f6f1e7"},"font_ui":"\"IBM Plex Sans\"","font_mono":null,"radius":8}],"adjacent_sidecars":false,"git_auto_sync":[3],"git_sync_interval":300,"latex_mains":[{"root":3,"scope":"Thesis/","main":"Thesis/main.tex"}]}"##;
        let c: Config = serde_json::from_str(json).unwrap();
        assert_eq!(c.custom_themes[0].colors["--bg"], "#f6f1e7");
        assert_eq!(c.custom_themes[0].radius, Some(8));
        assert!(!c.autosave);
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_value(&c).unwrap(), v);
    }

    #[test]
    fn tab_refs_load_with_and_without_the_preview_flag() {
        let old: TabRef = serde_json::from_str(r#"{"root":1,"path":"a.md"}"#).unwrap();
        assert!(!old.preview);
        assert_eq!(serde_json::to_string(&old).unwrap(), r#"{"root":1,"path":"a.md"}"#);
        let preview = TabRef { preview: true, ..old };
        let json = serde_json::to_string(&preview).unwrap();
        assert_eq!(serde_json::from_str::<TabRef>(&json).unwrap(), preview);
    }

    #[test]
    fn search_result_without_snippet_omits_it() {
        let json = r#"{"root":1,"path":"a/b.md","name":"b.md","kind":"markdown","is_dir":false,"source":"name"}"#;
        let r: SearchResult = serde_json::from_str(json).unwrap();
        assert!(r.snippet.is_none());
        assert_eq!(serde_json::to_string(&r).unwrap(), json);
        let with = r#"{"root":1,"path":"a","name":"a","kind":"folder","is_dir":true,"snippet":"<mark>x</mark>","source":"file"}"#;
        let r: SearchResult = serde_json::from_str(with).unwrap();
        assert_eq!(r.snippet.as_deref(), Some("<mark>x</mark>"));
        assert_eq!(serde_json::to_string(&r).unwrap(), with);
    }

    #[test]
    fn node_children_are_optional_and_nest() {
        let json = r#"{"name":"d","path":"d","is_dir":true,"kind":"folder","size":0,"modified":1,"children":[{"name":"a","path":"d/a.md","is_dir":false,"kind":"markdown","size":3,"modified":7}]}"#;
        let n: Node = serde_json::from_str(json).unwrap();
        assert_eq!(n.children.as_ref().unwrap()[0].children, None);
        assert_eq!(serde_json::to_string(&n).unwrap(), json);
    }

    #[test]
    fn overview_and_meta_shapes() {
        let o: Overview = serde_json::from_str(
            r#"{"favorites":[{"root":1,"path":"a.md","name":"a.md","kind":"markdown"}],"recent":[],"tags":[["physics",3]]}"#,
        )
        .unwrap();
        assert_eq!(o.tags, vec![("physics".to_string(), 3)]);
        assert_eq!(o.favorites[0].kind, "markdown");
        let m: Meta = serde_json::from_str(r#"{"tags":["x"],"favorite":true,"has_note":false}"#).unwrap();
        assert!(m.favorite && !m.has_note);
    }

    #[test]
    fn sheet_cell_keeps_null_formula() {
        let json = r#"{"r":0,"c":1,"value":"3","formula":null,"kind":"number"}"#;
        let c: SheetCell = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&c).unwrap(), json);
        let e: SheetEdit = serde_json::from_str(r#"{"sheet":"S","r":1,"c":2,"value":"v"}"#).unwrap();
        assert_eq!((e.r, e.c), (1, 2));
    }

    #[test]
    fn latex_compile_result_round_trips() {
        let json = r#"{"ok":false,"cancelled":false,"job":"j1","engine":"tectonic","ms":1200,"has_pdf":true,"updated":true,"main":"thesis/main.tex","redirected":false,"diagnostics":[{"severity":"error","path":"thesis/main.tex","file":"main.tex","line":12,"message":"Undefined control sequence."},{"severity":"warning","path":null,"file":"","line":null,"message":"Overfull hbox"}],"log":"...","notice":null,"stamp":0}"#;
        let r: CompileResult = serde_json::from_str(json).unwrap();
        assert_eq!(r.diagnostics.len(), 2);
        assert_eq!(r.diagnostics[0].line, Some(12));
        assert_eq!(r.diagnostics[1].path, None);
        assert!(r.notice.is_none());
        assert_eq!(serde_json::to_string(&r).unwrap(), json);
        // Missing fields fall back to defaults.
        let min: CompileResult = serde_json::from_str(r#"{"ok":true,"job":"j"}"#).unwrap();
        assert!(min.ok && min.diagnostics.is_empty());
        let loc: PdfLoc = serde_json::from_str(r#"{"page":2,"x":72.0,"y":100.5,"width":30.0,"height":9.0}"#).unwrap();
        assert_eq!(loc.page, 2);
    }

    #[test]
    fn rendered_documents_round_trip() {
        let json = r#"{"html":"<h1 id=\"a\">A</h1>","outline":[{"level":1,"text":"A","slug":"a","line":0,"index":0}],"stats":{"words":1,"chars":1,"reading_mins":1}}"#;
        let r: Rendered = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&r).unwrap(), json);
        let d: DocxPreview = serde_json::from_str(&json.replace("}}", "},\"token\":\"t\"}")).unwrap();
        assert_eq!(d.token, "t");
        let p: PptxPreview = serde_json::from_str(r#"{"slide_count":1,"width":9144000,"height":5143500,"slides":["<div/>"],"token":"t"}"#).unwrap();
        assert_eq!(p.slides.len(), 1);
    }

    #[test]
    fn link_target_round_trips() {
        let json = r#"{"path":"notes/alpha.md","name":"alpha.md","title":"Alpha Notes","ext":"md","kind":"markdown"}"#;
        let t: LinkTarget = serde_json::from_str(json).unwrap();
        assert_eq!(t.title, "Alpha Notes");
        assert_eq!(serde_json::to_string(&t).unwrap(), json);
    }

    #[test]
    fn phase3_link_and_graph_types_round_trip() {
        let bl: Backlink = serde_json::from_str(
            r#"{"src_path":"a.md","title":"A","snippet":"see [[b]]","fragment":"sec","kind":"wikilink"}"#,
        )
        .unwrap();
        assert_eq!(bl.fragment.as_deref(), Some("sec"));

        let rl: ResolvedLink = serde_json::from_str(r#"{"path":"notes/b.md","fragment":"intro"}"#).unwrap();
        assert_eq!(rl.path, "notes/b.md");

        let gd: GraphData = serde_json::from_str(
            r#"{"nodes":[{"id":"a.md","path":"a.md","label":"A","ext":"md","tag_count":2,"degree":1}],"edges":[{"source":"a.md","target":"b.md","kind":"wikilink"}]}"#,
        )
        .unwrap();
        assert_eq!(gd.nodes[0].degree, 1);
        assert_eq!(gd.edges[0].kind, "wikilink");

        let rr: RenameResult = serde_json::from_str(r#"{"path":"notes/new.md","updated_links":3}"#).unwrap();
        assert_eq!(rr.updated_links, 3);
    }

    #[test]
    fn phase4_folder_view_types_round_trip() {
        let json = r#"{"folder":"papers","rows":[{"path":"papers/a.pdf","name":"a.pdf","title":"Paper A","ext":"pdf","kind":"pdf","modified":10,"size":20,"favorite":true,"has_note":false,"tags":["ml"],"props":{"status":"read"},"prop_types":{"status":"string"},"page_count":12,"sheet_names":null,"slide_count":null}],"prop_keys":["status"],"all_tags":["ml"],"all_exts":["pdf"]}"#;
        let res: FolderViewResult = serde_json::from_str(json).unwrap();
        assert_eq!(res.rows.len(), 1);
        assert_eq!(res.rows[0].page_count, Some(12));
        assert_eq!(res.rows[0].props.get("status").map(String::as_str), Some("read"));
        assert_eq!(serde_json::to_string(&res).unwrap(), json);
    }

    #[test]
    fn phase5_types_round_trip() {
        let ann: PdfAnnotation = serde_json::from_str(
            r#"{"id":"a1","path":"p.pdf","page":2,"rect_json":"[]","quote":"q","comment":"c","color":"yellow","updated":1}"#,
        )
        .unwrap();
        assert_eq!(ann.page, 2);

        let emb: EmbedContent = serde_json::from_str(
            r#"{"kind":"sheet","target":"d.xlsx","fragment":"S!A1:B2","html":"<table/>"}"#,
        )
        .unwrap();
        assert_eq!(emb.kind, "sheet");

        let ref_res: LatexTableRefreshResult =
            serde_json::from_str(r#"{"updated_count":2,"content":"ok"}"#).unwrap();
        assert_eq!(ref_res.updated_count, 2);
    }

    #[test]
    fn phase6_search_result_faceted_fields_round_trip() {
        let json = r#"{"root":1,"path":"paper.pdf","name":"paper.pdf","kind":"pdf","is_dir":false,"snippet":"<mark>euler</mark>","source":"note","match_kind":"annotation","page":4}"#;
        let r: SearchResult = serde_json::from_str(json).unwrap();
        assert_eq!(r.match_kind, "annotation");
        assert_eq!(r.page, Some(4));
        assert_eq!(r.sheet, None);
        assert_eq!(r.line, None);
        assert_eq!(serde_json::to_string(&r).unwrap(), json);
    }

    #[test]
    fn notebook_types_round_trip() {
        let ev: NbEvent = serde_json::from_str(
            r#"{"kernel":"k1","parent_msg_id":"m1","kind":"stream","data":{"name":"stdout","text":"hi"}}"#,
        )
        .unwrap();
        assert_eq!(ev.kernel, "k1");
        assert_eq!(ev.kind, "stream");

        let ch: NbKernelChoice = serde_json::from_str(
            r#"{"id":"venv:/a","label":"venv","kind":"venv","python":"/a/bin/python","spec_name":null,"language":"python","has_ipykernel":true,"is_default":true}"#,
        )
        .unwrap();
        assert!(ch.has_ipykernel && ch.is_default);

        let sr: NbKernelStartResult = serde_json::from_str(
            r#"{"kernel_id":"k1","label":"Python 3","language":"python"}"#,
        )
        .unwrap();
        assert_eq!(sr.kernel_id, "k1");

        let env: NbEnvStatus = serde_json::from_str(
            r#"{"uv_path":"/usr/bin/uv","env_path":"/cache/jupyter/env","env_ready":true,"env_python":"/cache/jupyter/env/bin/python","running":false}"#,
        )
        .unwrap();
        assert!(env.env_ready && !env.running);

        let se: NbSetupEvent = serde_json::from_str(
            r#"{"line":"Installing ipykernel...","done":false,"ok":false,"error":null}"#,
        )
        .unwrap();
        assert_eq!(se.line, "Installing ipykernel...");
    }

    #[test]
    fn canvas_kind_and_editable() {
        assert_eq!(kind_of_ext("canvas"), "canvas");
        assert_eq!(kind_of("boards/Architecture.CANVAS"), "canvas");
        assert!(EDITABLE.contains(&"canvas"));
    }
}

// ---------------------------------------------------------------- unsaved drafts

/// Unsaved work, as kept for crash recovery.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DraftContent {
    /// The whole text of a text editor or companion note.
    Text { text: String },
    /// The unsaved cells of a spreadsheet.
    Sheet { edits: Vec<SheetEdit> },
    Notebook { notebook: serde_json::Value },
}

/// One draft of an earlier run, as listed by `draft_list`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DraftInfo {
    pub id: String,
    /// The library's name, or its address if it is no longer a library here.
    pub library: String,
    pub path: String,
    /// The draft is of the file's companion note.
    pub note: bool,
    /// When it was written, in seconds since 1970.
    pub time: i64,
    /// The draft file can't be read: `path` is where it is kept.
    pub damaged: bool,
}

/// What `draft_restore` did.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "result", rename_all = "lowercase")]
pub enum DraftOutcome {
    /// The draft is on disk at `path` of library `root`; it can be removed once shown.
    Done { root: u32, path: String },
    /// The file changed since the draft was started, and nothing was written.
    Changed { overwrite: bool, copy: bool },
    /// Nothing was written and the draft is kept. `copy`: saving it as a copy still works.
    Kept { why: String, copy: bool },
}

/// The part after the last dot, if it reads as a file extension: "v1.2" and "v1.2 notes" have none.
fn extension(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    let plausible = !stem.is_empty()
        && (1..=10).contains(&ext.len())
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
        && ext.chars().any(|c| c.is_ascii_alphabetic());
    plausible.then_some(ext)
}

/// The name a renamed file gets: a file that had an extension keeps it when the new name has
/// none, so that it stays readable. Another extension is taken as meant.
pub fn keep_extension(old: &str, new: &str) -> String {
    match (extension(old), extension(new)) {
        (Some(ext), None) if !new.trim_end_matches(['.', ' ']).is_empty() => {
            format!("{}.{ext}", new.trim_end_matches(['.', ' ']))
        }
        _ => new.to_string(),
    }
}

#[cfg(test)]
mod rename_tests {
    use super::keep_extension;

    #[test]
    fn a_renamed_file_keeps_its_extension_unless_given_another() {
        assert_eq!(keep_extension("Soil.md", "Soil and minerals"), "Soil and minerals.md");
        assert_eq!(keep_extension("Soil.md", "Soil."), "Soil.md");
        assert_eq!(keep_extension("a.md", "v1.2 notes"), "v1.2 notes.md");
        assert_eq!(keep_extension("a.md", "v1.2"), "v1.2.md");
        assert_eq!(keep_extension("v1.2 notes.md", "v1.3 notes.md"), "v1.3 notes.md");
        assert_eq!(keep_extension("a.txt", "a.md"), "a.md");
        assert_eq!(keep_extension("Makefile", "Buildfile"), "Buildfile");
        assert_eq!(keep_extension(".gitignore", "ignored"), "ignored");
        assert_eq!(keep_extension("a.md", ""), "");
    }
}

/// The block behind a `![[Note#^id]]` copy.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SyncedBlock {
    /// The note it is in; empty when there is none.
    pub path: String,
    /// The first line of the block (1-based).
    pub line: u32,
    /// The block drawn for the app's page: nothing in it runs or navigates.
    pub html: String,
    /// Its Markdown without ids, with links made relative to the viewing note.
    pub markdown: String,
    /// Why there is nothing to show.
    pub error: Option<String>,
}

/// A block of a note that a copy can be made of.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BlockItem {
    /// Its first line (1-based).
    pub line: u32,
    pub text: String,
    pub id: Option<String>,
}

/// What a web page says of itself, for a bookmark. Plain text.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BookmarkInfo {
    pub title: String,
    pub description: String,
}
