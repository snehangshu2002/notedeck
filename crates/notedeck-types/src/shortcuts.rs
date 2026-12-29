//! Keyboard shortcuts: the commands that can have one, their default keys, and the user's
//! changes (`Config::shortcuts`). Kept here so that it can be tested without WASM, and so
//! that the backend checks what it saves with the same rules as the UI.

use std::collections::{BTreeMap, HashSet};

/// The user's changes, command id to key combinations. An empty list: no shortcut.
pub type Overrides = BTreeMap<String, Vec<String>>;

/// Most commands a config may change, keys per command, and length of a key combination.
pub const MAX_CHANGED: usize = 100;
pub const MAX_KEYS: usize = 4;
pub const MAX_COMBO_LEN: usize = 32;
const MAX_ID_LEN: usize = 40;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum When {
    /// Before the editor or viewer sees the key.
    First,
    /// Unless the editor or viewer used the key.
    Free,
    /// Only while no text is being edited.
    NotTyping,
}

/// What the ways of making and opening files and folders are called, in every menu, button and
/// list. `_DOTS`: the same, where more is asked before anything happens.
pub mod names {
    macro_rules! names {
        ($($name:ident $dots:ident $text:literal;)*) => {
            $(pub const $name: &str = $text;
              pub const $dots: &str = concat!($text, "\u{2026}");)*
        };
    }
    names! {
        NEW_FILE NEW_FILE_DOTS "New File";
        NEW_PAGE NEW_PAGE_DOTS "New Page";
        NEW_FOLDER NEW_FOLDER_DOTS "New Folder";
        OPEN_FILE OPEN_FILE_DOTS "Open File";
        OPEN_FOLDER OPEN_FOLDER_DOTS "Open Folder";
        OPEN_RECENT OPEN_RECENT_DOTS "Open Recent";
        CONNECT_SSH CONNECT_SSH_DOTS "Connect over SSH";
        JOIN_SHARED JOIN_SHARED_DOTS "Join Shared Folder";
        MANAGE_FOLDERS MANAGE_FOLDERS_DOTS "Manage Folders";
        CLOSE_FOLDER CLOSE_FOLDER_DOTS "Close Folder";
        COPY_HERE COPY_HERE_DOTS "Copy files here";
        OPEN_ITS_FOLDER OPEN_ITS_FOLDER_DOTS "Open its folder";
    }
}

pub struct Command {
    /// Stored in the config: never rename one.
    pub id: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub when: When,
    /// Default keys; none: the user can set one.
    pub keys: &'static [&'static str],
}

const fn cmd(id: &'static str, group: &'static str, label: &'static str, when: When, keys: &'static [&'static str]) -> Command {
    Command { id, group, label, when, keys }
}

const GENERAL: &str = "General";
const TABS: &str = "Tabs and history";
const VIEW: &str = "View";
const EDITING: &str = "Editing";
const MORE: &str = "More commands";

pub const GROUPS: &[&str] = &[GENERAL, TABS, VIEW, EDITING, MORE];
/// The group that lists Ctrl+1 to Ctrl+9.
pub const TAB_GROUP: &str = TABS;

use When::*;

pub const COMMANDS: &[Command] = &[
    cmd("search", GENERAL, "Search and commands", Free, &["Ctrl+K", "Ctrl+P"]),
    cmd("new-note", GENERAL, names::NEW_FILE, Free, &["Ctrl+N"]),
    cmd("open-file", GENERAL, names::OPEN_FILE, Free, &["Ctrl+O"]),
    cmd("open-folder", GENERAL, names::OPEN_FOLDER, Free, &["Ctrl+Shift+O"]),
    cmd("today", GENERAL, "Today\u{2019}s note", First, &["Alt+D"]),
    cmd("rename", GENERAL, "Rename the open file", Free, &["F2"]),
    cmd("shortcuts", GENERAL, "Keyboard shortcuts", Free, &["F1", "Ctrl+/"]),
    cmd("next-tab", TABS, "Next tab", First, &["Ctrl+Tab", "Ctrl+PageDown"]),
    cmd("prev-tab", TABS, "Previous tab", First, &["Ctrl+Shift+Tab", "Ctrl+PageUp"]),
    cmd("close-tab", TABS, "Close the tab", First, &["Ctrl+W"]),
    cmd("reopen-tab", TABS, "Reopen the last closed tab", First, &["Ctrl+Shift+T"]),
    cmd("back", TABS, "Back", First, &["Alt+Left"]),
    cmd("forward", TABS, "Forward", First, &["Alt+Right"]),
    cmd("view-edit", VIEW, "Switch between view and edit", Free, &["Ctrl+E"]),
    cmd("find", VIEW, "Find in the document", Free, &["Ctrl+F"]),
    cmd("companion-note", VIEW, "Companion note", Free, &["Alt+N"]),
    cmd("toggle-sidebar", VIEW, "Show or hide the sidebar", First, &["Ctrl+\\"]),
    cmd("sidebar-not-typing", VIEW, "Show or hide the sidebar, while not editing text", NotTyping, &["Ctrl+B"]),
    cmd("focus-mode", VIEW, "Focus mode", First, &["F11"]),
    cmd("save", EDITING, "Save", Free, &["Ctrl+S"]),
    cmd("home", MORE, "Go to the home screen", Free, &[]),
    cmd("settings", MORE, "Open settings", Free, &[]),
    cmd("open-tasks", MORE, "Open tasks", Free, &[]),
    cmd("open-calendar", MORE, "Open calendar", Free, &[]),
    cmd("open-graph", MORE, "Open link graph", Free, &[]),
    cmd("ai-assistant", MORE, "AI assistant", Free, &[]),
    cmd("source-control", MORE, "Open source control (Git)", Free, &[]),
    cmd("toggle-theme", MORE, "Switch between light and dark theme", Free, &[]),
    cmd("toggle-paper-dim", MORE, "Dim document pages in the dark theme", Free, &[]),
    cmd("collapse-all", MORE, "Collapse all folders", Free, &[]),
    cmd("new-folder", MORE, names::NEW_FOLDER, Free, &[]),
    cmd("new-page", MORE, names::NEW_PAGE, Free, &[]),
    cmd("capture", MORE, "Quick capture", Free, &[]),
    cmd("insert-template", MORE, "Insert template", Free, &[]),
    cmd("toggle-favorite", MORE, "Add or remove the open file from favorites", Free, &[]),
    cmd("version-history", MORE, "Version history of the open file", Free, &[]),
    cmd("export-html", MORE, "Export the open note as HTML", Free, &[]),
    cmd("print", MORE, "Print the open file", Free, &[]),
    cmd("open-folder-table", MORE, "Show this folder as a table", Free, &[]),
    cmd("bulk-replace", MORE, "Find and replace in all files", Free, &[]),
    cmd("bulk-tag", MORE, "Rename or merge a tag", Free, &[]),
    cmd("open-ssh", MORE, names::CONNECT_SSH, Free, &[]),
    cmd("build-files", MORE, "Show or hide LaTeX build files", Free, &[]),
    cmd("reindex", MORE, "Rebuild the search index", Free, &[]),
];

/// Keys that belong to the editor and the viewers: (group, keys separated by " / ", use).
pub const VIEWER_KEYS: &[(&str, &str, &str)] = &[
    (VIEW, "Ctrl+Plus / Ctrl+Minus / Ctrl+0", "Zoom a PDF or picture in, out, to fit"),
    (VIEW, "Ctrl+Wheel", "Zoom a PDF or picture at the pointer"),
    (EDITING, "Ctrl+E", "Markdown: switch between Live, Split and Source"),
    (EDITING, "Ctrl+B / Ctrl+I", "Markdown and LaTeX: bold, italic"),
    (EDITING, "Ctrl+K", "Markdown: link"),
    (EDITING, "Ctrl+U / Ctrl+Shift+S / Ctrl+Shift+H", "Page: underline, strikethrough, last used colour"),
    (EDITING, "Ctrl+`", "Markdown: code"),
    (EDITING, "Ctrl+Shift+M", "Markdown: comment on the selection or block"),
    (EDITING, "Ctrl+M", "LaTeX: inline math"),
    (EDITING, "Ctrl+Enter", "Markdown: tick a task. LaTeX: compile. Notebook: run the cell"),
    (EDITING, "Ctrl+J", "LaTeX: show this line in the PDF"),
    (EDITING, "F12", "LaTeX: go to the file, label or citation"),
    (EDITING, "Ctrl+Alt+1 / Ctrl+Alt+2 / Ctrl+Alt+3", "LaTeX: source, both, PDF"),
    (EDITING, "Ctrl+Alt+O", "LaTeX: contents and files"),
    (EDITING, "Click / Ctrl+Click", "LaTeX: in the PDF, go to the word in the source (click: beside the source)"),
    (EDITING, "Shift+Enter", "Notebook: run the cell and go to the next"),
    (EDITING, "Alt+Enter", "Notebook: run the cell and add one below"),
    (EDITING, "Alt+Shift+Up / Alt+Shift+Down / Ctrl+Shift+Up / Ctrl+Shift+Down", "Page: move the block up or down"),
    (EDITING, "F2 / Enter", "Spreadsheet: edit the cell"),
    (EDITING, "Ctrl+C / Ctrl+X / Ctrl+V", "Spreadsheet: copy, cut, paste cells"),
    (EDITING, "Ctrl+Z / Ctrl+Y", "Spreadsheet: undo, redo"),
];

/// Further built-in uses that the help window does not list; only for the warning.
const OTHER_KEYS: &[(&str, &str)] = &[
    ("Ctrl+S", "the text editor saves"),
    ("Ctrl+F", "the text editor finds"),
    ("Ctrl+D", "the text editor selects the next match"),
    ("Ctrl+/", "the text editor comments a line"),
    ("Ctrl+G", "the text editor finds the next match"),
    ("Ctrl+Shift+Z", "redo"),
    ("Ctrl+Left / Ctrl+Right / Ctrl+Up / Ctrl+Down / Ctrl+Home / Ctrl+End", "moving in text"),
    ("Ctrl+Backspace / Ctrl+Delete", "deleting a word"),
    ("F2", "renaming the selected file in a list"),
];

pub fn command(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

/// One key combination.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Combo {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Lower case, as in `KeyboardEvent.key`.
    pub key: String,
}

const NAMES: &[(&str, &str)] = &[
    ("arrowleft", "Left"),
    ("arrowright", "Right"),
    ("arrowup", "Up"),
    ("arrowdown", "Down"),
    ("pageup", "PageUp"),
    ("pagedown", "PageDown"),
    (" ", "Space"),
    ("+", "Plus"),
];

/// Symbols such as "/" need Shift on some keyboards, so Shift does not count for them.
fn is_symbol(key: &str) -> bool {
    let mut chars = key.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if !c.is_alphanumeric() && c != ' ')
}

fn function_key(key: &str) -> bool {
    key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=12).contains(&n))
}

impl Combo {
    pub fn new(key: &str, ctrl: bool, shift: bool, alt: bool) -> Combo {
        let key = key.to_lowercase();
        let shift = shift && !is_symbol(&key);
        Combo { ctrl, shift, alt, key }
    }

    /// "Ctrl+Shift+T". `None` when it is not one key with modifiers.
    pub fn parse(text: &str) -> Option<Combo> {
        let mut parts: Vec<&str> = text.split('+').collect();
        let name = parts.pop().filter(|k| !k.is_empty())?;
        let (mut ctrl, mut shift, mut alt) = (false, false, false);
        for part in parts {
            let flag = match part {
                "Ctrl" => &mut ctrl,
                "Shift" => &mut shift,
                "Alt" => &mut alt,
                _ => return None,
            };
            if std::mem::replace(flag, true) {
                return None;
            }
        }
        let key = match NAMES.iter().find(|(_, n)| *n == name) {
            Some((key, _)) => *key,
            None if name == "Minus" => "-",
            None => name,
        };
        Some(Combo::new(key, ctrl, shift, alt))
    }

    pub fn format(&self) -> String {
        let mut out = String::new();
        for (on, name) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")] {
            if on {
                out.push_str(name);
            }
        }
        match NAMES.iter().find(|(k, _)| *k == self.key) {
            Some((_, name)) => out.push_str(name),
            None => {
                let mut chars = self.key.chars();
                if let Some(first) = chars.next() {
                    let upper: String = first.to_uppercase().collect();
                    // Only when it comes back as the same key.
                    if upper.to_lowercase() == first.to_string() {
                        out.push_str(&upper);
                    } else {
                        out.push(first);
                    }
                    out.push_str(chars.as_str());
                }
            }
        }
        out
    }

    /// Whether this key press is this combination.
    pub fn matches(&self, key: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
        self.key == key && self.ctrl == ctrl && self.alt == alt && (self.shift == shift || is_symbol(key))
    }

    /// Why this can't be a shortcut, in words for the user.
    pub fn refusal(&self) -> Option<&'static str> {
        let key = self.key.as_str();
        match key {
            "escape" => return Some("Escape closes things, so it can\u{2019}t be a shortcut."),
            "control" | "shift" | "alt" | "meta" | "altgraph" => return Some("Press another key together with Ctrl or Alt."),
            "" | "dead" | "unidentified" | "process" | "compose" => return Some("This key can\u{2019}t be used."),
            _ => {}
        }
        if !self.ctrl && !self.alt && !function_key(key) {
            return Some("Use Ctrl or Alt with this key, or use F1 to F12, so that typing still works.");
        }
        if self.ctrl && !self.shift && !self.alt {
            if matches!(key, "c" | "x" | "v" | "a" | "z") {
                return Some("Ctrl+C, Ctrl+X, Ctrl+V, Ctrl+A and Ctrl+Z are for copying, cutting, pasting, selecting and undoing.");
            }
            if matches!(key, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9") {
                return Some("Ctrl+1 to Ctrl+9 go to a tab and can\u{2019}t be changed.");
            }
        }
        None
    }

    /// The combination for a recorded key press, or why it is refused.
    pub fn from_press(key: &str, code: &str, ctrl: bool, shift: bool, alt: bool) -> Result<Combo, &'static str> {
        let combo = Combo::new(key, ctrl, shift, alt);
        // Some layouts type another character on the digit keys; the tab keys go by position.
        let digit = code.strip_prefix("Digit").and_then(|d| d.parse::<u8>().ok()).filter(|n| *n > 0);
        if ctrl && !shift && !alt && digit.is_some() {
            return Err("Ctrl+1 to Ctrl+9 go to a tab and can\u{2019}t be changed.");
        }
        match combo.refusal() {
            Some(why) => Err(why),
            None => Ok(combo),
        }
    }
}

/// The keys in use: per command, in the order of `COMMANDS`. A key the user gave to one command
/// is taken from the default of any other, so no two commands ever share one.
pub fn effective(changes: &Overrides) -> Vec<(&'static Command, Vec<Combo>)> {
    let mut used = HashSet::new();
    let own: Vec<Option<Vec<Combo>>> = COMMANDS
        .iter()
        .map(|c| {
            changes.get(c.id).map(|list| {
                list.iter()
                    .filter_map(|k| Combo::parse(k))
                    .filter(|k| k.refusal().is_none() && used.insert(k.clone()))
                    .collect()
            })
        })
        .collect();
    COMMANDS
        .iter()
        .zip(own)
        .map(|(c, own)| {
            let keys = own.unwrap_or_else(|| defaults(c).into_iter().filter(|k| !used.contains(k)).collect());
            (c, keys)
        })
        .collect()
}

pub fn defaults(c: &Command) -> Vec<Combo> {
    c.keys.iter().filter_map(|k| Combo::parse(k)).collect()
}

pub fn keys_of(changes: &Overrides, id: &str) -> Vec<Combo> {
    effective(changes).into_iter().find(|(c, _)| c.id == id).map(|(_, k)| k).unwrap_or_default()
}

/// The command that has this key.
pub fn owner(changes: &Overrides, combo: &Combo) -> Option<&'static Command> {
    effective(changes).into_iter().find(|(_, keys)| keys.contains(combo)).map(|(c, _)| c)
}

/// Store the keys of a command; its default is not stored.
fn put(changes: &mut Overrides, id: &str, keys: &[Combo]) {
    if command(id).is_some_and(|c| defaults(c) == keys) {
        changes.remove(id);
    } else {
        changes.insert(id.to_string(), keys.iter().map(Combo::format).collect());
    }
}

/// Give a command these keys, taking them from any command that has one of them.
pub fn set_keys(changes: &mut Overrides, id: &str, keys: &[Combo]) {
    for key in keys {
        if let Some(other) = owner(changes, key).filter(|o| o.id != id) {
            let rest: Vec<Combo> = keys_of(changes, other.id).into_iter().filter(|k| k != key).collect();
            put(changes, other.id, &rest);
        }
    }
    put(changes, id, keys);
}

/// Default keys of a command that another command has now.
pub fn taken_defaults(changes: &Overrides, id: &str) -> Vec<(Combo, &'static Command)> {
    let Some(c) = command(id) else { return Vec::new() };
    defaults(c)
        .into_iter()
        .filter_map(|k| owner(changes, &k).filter(|o| o.id != id).map(|o| (k, o)))
        .collect()
}

/// Back to the default keys, taking them back from other commands (see `taken_defaults`).
pub fn reset(changes: &mut Overrides, id: &str) {
    for (key, other) in taken_defaults(changes, id) {
        let rest: Vec<Combo> = keys_of(changes, other.id).into_iter().filter(|k| *k != key).collect();
        put(changes, other.id, &rest);
    }
    changes.remove(id);
}

/// What else uses this key in the editor or a viewer (not asked for a command's own default).
pub fn fixed_use(id: &str, combo: &Combo) -> Option<&'static str> {
    if command(id).is_some_and(|c| defaults(c).contains(combo)) {
        return None;
    }
    VIEWER_KEYS
        .iter()
        .map(|(_, keys, what)| (*keys, *what))
        .chain(OTHER_KEYS.iter().copied())
        .find(|(keys, _)| keys.split(" / ").any(|k| Combo::parse(k).as_ref() == Some(combo)))
        .map(|(_, what)| what)
}

/// What the backend accepts from the UI: limited in size, and only keys that may be bound.
/// Ids it does not know are kept (a newer version may have written them).
pub fn check(changes: &Overrides) -> Result<Overrides, String> {
    if changes.len() > MAX_CHANGED {
        return Err("Too many changed shortcuts".into());
    }
    let mut out = Overrides::new();
    for (id, keys) in changes {
        if id.is_empty() || id.len() > MAX_ID_LEN || !id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err("Unknown command".into());
        }
        if keys.len() > MAX_KEYS {
            return Err(format!("A command can have at most {MAX_KEYS} keys"));
        }
        let mut list: Vec<String> = Vec::new();
        for key in keys {
            let combo = Some(key).filter(|k| k.len() <= MAX_COMBO_LEN).and_then(|k| Combo::parse(k));
            let combo = combo.ok_or_else(|| "Not a key combination".to_string())?;
            if let Some(why) = combo.refusal() {
                return Err(why.into());
            }
            let text = combo.format();
            if !list.contains(&text) {
                list.push(text);
            }
        }
        out.insert(id.clone(), list);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn combo(s: &str) -> Combo {
        Combo::parse(s).unwrap()
    }

    fn pressed(c: &str, key: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
        combo(c).matches(&key.to_lowercase(), ctrl, shift, alt)
    }

    fn changes(list: &[(&str, &[&str])]) -> Overrides {
        list.iter().map(|(id, k)| (id.to_string(), k.iter().map(|k| k.to_string()).collect())).collect()
    }

    fn names(changes: &Overrides, id: &str) -> Vec<String> {
        keys_of(changes, id).iter().map(Combo::format).collect()
    }

    #[test]
    fn combos_match_exactly() {
        assert!(pressed("Ctrl+K", "K", true, false, false));
        assert!(!pressed("Ctrl+K", "K", true, true, false));
        assert!(pressed("Ctrl+Shift+T", "T", true, true, false));
        assert!(!pressed("Ctrl+Shift+T", "t", true, false, false));
        assert!(pressed("Alt+Left", "ArrowLeft", false, false, true));
        assert!(pressed("Ctrl+PageDown", "PageDown", true, false, false));
        assert!(pressed("Ctrl+\\", "\\", true, false, false));
        // Shift+7 on a German keyboard.
        assert!(pressed("Ctrl+/", "/", true, true, false));
        assert!(pressed("F11", "F11", false, false, false));
        assert!(pressed("Ctrl+Plus", "+", true, true, false));
        // A letter with an accent is a letter.
        assert!(!pressed("Ctrl+Ö", "ö", true, true, false));
    }

    #[test]
    fn parse_and_format_round_trip() {
        for s in ["Ctrl+K", "Ctrl+Shift+Tab", "Alt+Left", "Ctrl+Alt+1", "F12", "Shift+F3", "Ctrl+Plus", "Ctrl+Space", "Ctrl+\\", "Ctrl+`", "Ctrl+PageUp", "Ctrl+Ö", "Alt+Ж"] {
            assert_eq!(combo(s).format(), s);
            assert_eq!(Combo::parse(&combo(s).format()), Some(combo(s)));
        }
        for s in ["", "Ctrl+", "Ctrl+Ctrl+K", "Meta+K", "K+Ctrl"] {
            assert_eq!(Combo::parse(s), None, "{s}");
        }
        for c in COMMANDS {
            for k in c.keys {
                assert_eq!(combo(k).format(), *k);
            }
        }
    }

    #[test]
    fn ids_are_unique_and_defaults_are_never_shared() {
        let mut ids = HashSet::new();
        let mut keys = HashSet::new();
        for c in COMMANDS {
            assert!(ids.insert(c.id), "{} twice", c.id);
            assert!(GROUPS.contains(&c.group));
            assert!(c.keys.len() <= MAX_KEYS);
            for k in c.keys {
                assert!(keys.insert(combo(k)), "{k} is bound twice");
                assert_eq!(combo(k).refusal(), None, "{k}");
            }
        }
    }

    #[test]
    fn keys_that_would_break_typing_are_refused() {
        for s in ["K", "Shift+K", "Space", "Delete", "Escape", "Ctrl+Escape", "Tab", "Shift+Tab", "Enter", "Ctrl+C", "Ctrl+X", "Ctrl+V", "Ctrl+A", "Ctrl+Z", "Ctrl+3", "F13"] {
            assert!(combo(s).refusal().is_some(), "{s}");
        }
        for s in ["F5", "Shift+F1", "Alt+K", "Ctrl+Shift+C", "Ctrl+Enter", "Ctrl+Tab", "Ctrl+Alt+3", "Ctrl+0"] {
            assert_eq!(combo(s).refusal(), None, "{s}");
        }
        assert!(Combo::from_press("Control", "ControlLeft", true, false, false).is_err());
        assert!(Combo::from_press("&", "Digit1", true, false, false).is_err(), "the tab keys on AZERTY");
        assert_eq!(Combo::from_press("?", "Slash", true, true, false).unwrap().format(), "Ctrl+?");
    }

    #[test]
    fn changes_replace_the_defaults() {
        assert_eq!(names(&Overrides::new(), "search"), ["Ctrl+K", "Ctrl+P"]);
        let c = changes(&[("search", &["Ctrl+Shift+P"]), ("save", &[]), ("open-tasks", &["Alt+T"])]);
        assert_eq!(names(&c, "search"), ["Ctrl+Shift+P"]);
        assert!(names(&c, "save").is_empty());
        assert_eq!(names(&c, "open-tasks"), ["Alt+T"]);
        assert_eq!(names(&c, "new-note"), ["Ctrl+N"]);
    }

    #[test]
    fn no_two_commands_share_a_key() {
        // As a hand-edited file might have it: the change wins over a default, and the first
        // of two changes over the second.
        let c = changes(&[("open-tasks", &["Ctrl+N"]), ("open-calendar", &["Ctrl+N", "Ctrl+C"])]);
        assert_eq!(names(&c, "open-tasks"), ["Ctrl+N"]);
        assert!(names(&c, "open-calendar").is_empty() && names(&c, "new-note").is_empty());
        let mut seen = HashSet::new();
        assert!(effective(&c).iter().flat_map(|(_, k)| k).all(|k| seen.insert(k.clone())));
    }

    #[test]
    fn conflicts_are_found_and_keys_move() {
        let mut c = Overrides::new();
        assert_eq!(owner(&c, &combo("Ctrl+P")).map(|o| o.id), Some("search"));
        assert_eq!(owner(&c, &combo("Alt+T")).map(|o| o.id), None);
        set_keys(&mut c, "open-tasks", &[combo("Ctrl+P")]);
        assert_eq!(c["search"], ["Ctrl+K"]);
        assert_eq!(owner(&c, &combo("Ctrl+P")).map(|o| o.id), Some("open-tasks"));
        let taken = taken_defaults(&c, "search");
        assert_eq!((taken.len(), taken[0].1.id), (1, "open-tasks"));
        reset(&mut c, "search");
        assert_eq!(names(&c, "search"), ["Ctrl+K", "Ctrl+P"]);
        assert!(names(&c, "open-tasks").is_empty());
        // A default is not stored.
        assert!(c.is_empty(), "{c:?}");
        set_keys(&mut c, "save", &[combo("Ctrl+S")]);
        assert!(c.is_empty());
    }

    #[test]
    fn viewer_keys_give_a_warning() {
        assert!(fixed_use("open-tasks", &combo("Ctrl+B")).is_some());
        assert!(fixed_use("open-tasks", &combo("Ctrl+Y")).is_some());
        assert!(fixed_use("open-tasks", &combo("Ctrl+Plus")).is_some());
        assert_eq!(fixed_use("open-tasks", &combo("Alt+T")), None);
        assert_eq!(fixed_use("save", &combo("Ctrl+S")), None, "its own default");
    }

    #[test]
    fn the_backend_limits_what_is_saved() {
        assert_eq!(check(&changes(&[("save", &["Ctrl+Shift+S", "Ctrl+Shift+S"]), ("from-later", &[])])).unwrap(), changes(&[("save", &["Ctrl+Shift+S"]), ("from-later", &[])]));
        assert!(check(&changes(&[("save", &["S"])])).is_err());
        assert!(check(&changes(&[("save", &["Ctrl+nonsense+S"])])).is_err());
        assert!(check(&changes(&[("save", &["Ctrl+abcdefghijklmnopqrstuvwxyzabcdefgh"])])).is_err());
        assert!(check(&changes(&[("save", &["F1", "F2", "F3", "F4", "F5"])])).is_err());
        assert!(check(&changes(&[("Not An Id", &[])])).is_err());
        let many: Overrides = (0..=MAX_CHANGED).map(|i| (format!("c{i}"), Vec::new())).collect();
        assert!(check(&many).is_err());
    }
}
