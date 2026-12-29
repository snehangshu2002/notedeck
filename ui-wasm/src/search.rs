//! Search palette (`Ctrl+K` / `Ctrl+P`): files, contents, companion notes and tags from the
//! backend's `search`, commands (`>` lists only them), and recent files while the query is empty.

use leptos::prelude::*;
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::dialogs::{focused, prompt_text, refocus};
use crate::folder::{home_time, FlEntry};
use crate::folder_views::FolderMode;
use notedeck_types::shortcuts::names;
use crate::state::{use_store, SearchRow, Store};
use notedeck_types::{MatchLocation, Node, SavedSearch, SearchResult};
use crate::tauri::invoke;
use crate::util::{by_id, entry_display_name, icon_view, kind_icon_static, parent_path, query, sleep, spawn, timeout, toast, toast_err};

/// Filter buttons: label, the words they add to the query, and what they do.
const SEARCH_CHIPS: &[(&str, &str, &str)] = &[
    ("Markdown", "ext:md", "Only Markdown notes"),
    ("PDF", "ext:pdf", "Only PDF files"),
    ("LaTeX", "ext:tex", "Only LaTeX files"),
    ("Spreadsheets", "ext:xlsx ext:csv", "Only Excel and CSV files"),
    ("My notes", "in:note", "Only companion notes and PDF highlights"),
    ("Tag\u{2026}", "tag:", "Only files with a tag"),
];
/// Recent files offered while the query is empty.
const RECENT_ROWS: usize = 8;
const FUZZY_ROWS: usize = 6;

thread_local! {
    static OPENER: std::cell::RefCell<Option<web_sys::HtmlElement>> = const { std::cell::RefCell::new(None) };
}

struct CmdDef {
    id: &'static str,
    label: &'static str,
    icon: &'static str,
}

const COMMANDS: &[CmdDef] = &[
    CmdDef { id: "bulk-replace", label: "Find and replace in all files\u{2026}", icon: "search" },
    CmdDef { id: "bulk-tag", label: "Rename or merge a tag\u{2026}", icon: "list" },
    CmdDef { id: "new-page", label: names::NEW_PAGE, icon: "plus" },
    CmdDef { id: "new-note", label: names::NEW_FILE_DOTS, icon: "filePlus" },
    CmdDef { id: "today", label: "Today\u{2019}s note", icon: "clock" },
    CmdDef { id: "capture", label: "Quick capture\u{2026}", icon: "note" },
    CmdDef { id: "insert-template", label: "Insert template\u{2026}", icon: "file" },
    CmdDef { id: "new-folder", label: names::NEW_FOLDER_DOTS, icon: "folderPlus" },
    CmdDef { id: "open-file", label: names::OPEN_FILE_DOTS, icon: "file" },
    CmdDef { id: "open-folder", label: names::OPEN_FOLDER_DOTS, icon: "folderOpen" },
    CmdDef { id: "open-recent", label: names::OPEN_RECENT_DOTS, icon: "clock" },
    CmdDef { id: "open-ssh", label: names::CONNECT_SSH_DOTS, icon: "server" },
    CmdDef { id: "join-shared", label: names::JOIN_SHARED_DOTS, icon: "users" },
    CmdDef { id: "manage-folders", label: names::MANAGE_FOLDERS_DOTS, icon: "settings" },
    CmdDef { id: "home", label: "Go to the home screen", icon: "library" },
    CmdDef { id: "shortcuts", label: "Keyboard shortcuts", icon: "list" },
    CmdDef { id: "settings", label: "Open settings", icon: "settings" },
    CmdDef { id: "toggle-theme", label: "Switch between light and dark theme", icon: "eye" },
    CmdDef { id: "toggle-paper-dim", label: "Dim document pages in the dark theme", icon: "file" },
    CmdDef { id: "version-history", label: "Version history of the open file", icon: "clock" },
    CmdDef { id: "export-html", label: "Export the open note as HTML", icon: "external" },
    CmdDef { id: "print", label: "Print the open file", icon: "file" },
    CmdDef { id: "toggle-sidebar", label: "Show or hide the sidebar", icon: "panelLeft" },
    CmdDef { id: "source-control", label: "Open source control", icon: "gitBranch" },
    CmdDef { id: "ai-assistant", label: "AI assistant", icon: "sparkle" },
    CmdDef { id: "open-graph", label: "Open link graph", icon: "link" },
    CmdDef { id: "open-tasks", label: "Open tasks", icon: "check" },
    CmdDef { id: "open-calendar", label: "Open calendar", icon: "calendar" },
    CmdDef { id: "open-folder-table", label: "Show this folder as a table", icon: "sheet" },
    CmdDef { id: "collapse-all", label: "Collapse all folders", icon: "collapseAll" },
    CmdDef { id: "build-files", label: "Show or hide LaTeX build files", icon: "tex" },
    CmdDef { id: "reindex", label: "Rebuild the search index", icon: "refresh" },
];

/// `tag:` stands for any `tag:…` word; other filters must match a word exactly.
fn is_token(word: &str, token: &str) -> bool {
    let w = word.to_ascii_lowercase();
    if token == "tag:" { w.starts_with("tag:") } else { w == token }
}

fn has_chip(q: &str, tokens: &str) -> bool {
    tokens.split(' ').all(|t| q.split_whitespace().any(|w| is_token(w, t)))
}

/// Add the filter words to the query, or remove them if they are there.
fn toggle_chip(q: &str, tokens: &str) -> String {
    let on = has_chip(q, tokens);
    let mut words: Vec<&str> = q.trim_start_matches('>').split_whitespace().filter(|w| !tokens.split(' ').any(|t| is_token(w, t))).collect();
    if !on {
        words.extend(tokens.split(' '));
    }
    let out = words.join(" ");
    // "tag:" waits for its name right behind the colon.
    if out.is_empty() || (!on && tokens == "tag:") { out } else { format!("{out} ") }
}

/// Whether `q` says more than which words to find: filters, quotes, `OR`, `NOT`, `-word`.
fn has_syntax(q: &str) -> bool {
    q.contains([':', '"', '('])
        || q.split_whitespace().any(|w| matches!(w, "OR" | "NOT" | "AND") || (w.len() > 1 && w.starts_with('-')))
}

/// The start of the tag being typed at the end of the query (`tag:wo`).
fn tag_being_typed(q: &str) -> Option<String> {
    let last = q.rsplit(char::is_whitespace).next()?.to_lowercase();
    last.strip_prefix("tag:").map(|t| t.trim_start_matches('#').to_string())
}

/// Whether `q` can be spelled with the beginnings of words of `name`, in order: "grpr" finds
/// "Grant proposal.md". Returns how many words were used (fewer is a better match).
fn word_prefix_match(name: &str, q: &str) -> Option<usize> {
    let mut words: Vec<Vec<char>> = Vec::new();
    let mut prev = ' ';
    for c in name.chars() {
        let starts = c.is_alphanumeric()
            && (!prev.is_alphanumeric() || (c.is_uppercase() && prev.is_lowercase()) || c.is_ascii_digit() != prev.is_ascii_digit());
        if starts {
            words.push(Vec::new());
        }
        if c.is_alphanumeric() {
            if let Some(w) = words.last_mut() {
                w.extend(c.to_lowercase());
            }
        }
        prev = c;
    }
    fn go(words: &[Vec<char>], q: &[char], used: usize) -> Option<usize> {
        if q.is_empty() {
            return Some(used);
        }
        let mut best: Option<usize> = None;
        for (i, w) in words.iter().enumerate() {
            let common = w.iter().zip(q).take_while(|(a, b)| a == b).count();
            for n in (1..=common).rev() {
                if let Some(u) = go(&words[i + 1..], &q[n..], used + 1) {
                    best = Some(best.map_or(u, |b| b.min(u)));
                    break;
                }
            }
        }
        best
    }
    let q: Vec<char> = q.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
    if q.len() < 2 || q.len() > 24 { None } else { go(&words, &q, 0) }
}

fn row(section: &'static str, source: &str) -> SearchRow {
    SearchRow {
        root: 0,
        path: String::new(),
        name: String::new(),
        kind: String::new(),
        is_dir: false,
        snippet: None,
        source: source.into(),
        section,
        match_kind: String::new(),
        page: None,
        sheet: None,
        line: None,
    }
}

fn current_folder(store: Store) -> Option<(u32, String)> {
    store.drop_target()
}

pub(crate) fn run_command(store: Store, id: &str) {
    match id {
        "new-page" => store.new_page_here(),
        "new-note" => store.new_file_here(),
        "today" | "capture" | "insert-template" => crate::daily::run_command(store, id),
        "bulk-replace" => store.open_bulk(false),
        "bulk-tag" => store.open_bulk(true),
        "new-folder" => store.new_folder_here(),
        "open-file" => spawn(async move { store.open_file().await }),
        "open-folder" => spawn(async move { store.add_root().await }),
        "open-recent" => spawn(async move { store.open_recent().await }),
        "manage-folders" => store.open_settings_at("libraries"),
        "open-ssh" => store.show_ssh_panel(),
        "join-shared" => spawn(async move { store.join_shared().await }),
        "home" => spawn(async move {
            if store.confirm_leave().await {
                store.show_home();
            }
        }),
        "settings" => store.open_settings_at("appearance"),
        "source-control" => {
            if store.sidebar_collapsed.get_untracked() || store.side_pane.with_untracked(|p| p != "git") {
                store.show_pane("git");
            }
        }
        "shortcuts" => store.open_shortcuts(),
        "collapse-all" => store.collapse_all(),
        "build-files" => {
            let on = !store.show_build.get_untracked();
            store.set_show_build(on);
            toast(if on { "LaTeX build files are shown" } else { "LaTeX build files are hidden" }, "info");
        }
        "toggle-theme" => {
            let next = if store.theme.get_untracked() == "dark" { "light" } else { "dark" };
            store.config.update(|c| c.theme = next.to_string());
            store.apply_theme();
            spawn(async move {
                let _ = crate::tauri::invoke_unit("set_settings", &json!({"theme": next})).await;
            });
        }
        "toggle-paper-dim" => {
            let on = store.toggle_paper_dim();
            toast(if on { "Document pages are dimmed in the dark theme" } else { "Document pages keep their own colours" }, "info");
        }
        "ai-assistant" => crate::ai_panel::open(store),
        "open-graph" => spawn(async move { store.open_graph().await }),
        "open-tasks" => spawn(async move { store.open_tasks().await }),
        "open-calendar" => spawn(async move { store.open_calendar().await }),
        "open-folder-table" => {
            store.set_folder_mode(FolderMode::Table);
            if let Some((root, dir)) = current_folder(store) {
                store.reveal_in_tree(root, &dir);
                spawn(async move { store.open_entry(root, &dir, None).await });
            }
        }
        "version-history" => crate::versions::show_for_open_file(store),
        "export-html" => crate::export::command(store, false),
        "print" => crate::export::command(store, true),
        "toggle-sidebar" => store.toggle_sidebar(),
        "reindex" => {
            let root = current_folder(store).map(|(r, _)| r);
            if let Some(r) = root {
                spawn(async move {
                    if let Err(e) = crate::tauri::invoke_unit("reindex", &json!({"root": r})).await {
                        toast_err(e);
                    } else {
                        toast("Rebuilding the search index in the background\u{2026}", "info");
                    }
                });
            }
        }
        _ => {}
    }
}

/// `key`: the shortcut of a command, which the palette names by the same id.
fn cmd_rows(filter: &str, key: impl Fn(&str) -> Option<String>) -> Vec<SearchRow> {
    let words: Vec<String> = filter.to_lowercase().split_whitespace().map(String::from).collect();
    COMMANDS
        .iter()
        .filter(|c| {
            let label = c.label.to_lowercase();
            // Each word starts a word of the label.
            words.iter().all(|w| label.starts_with(w.as_str()) || label.contains(&format!(" {w}")))
        })
        .map(|c| SearchRow {
            path: c.id.into(),
            name: c.label.into(),
            kind: c.icon.into(),
            snippet: key(c.id),
            ..row("Commands", "cmd")
        })
        .collect()
}

fn input_el() -> Option<web_sys::HtmlInputElement> {
    by_id("search-input").and_then(|e| e.dyn_into().ok())
}

impl Store {
    pub fn open_search(self) {
        if !self.search_open.get_untracked() {
            OPENER.with(|o| *o.borrow_mut() = focused());
            // A new search starts from the recent files.
            self.search_query.set(String::new());
            self.search_case.set(false);
            self.search_word.set(false);
        }
        self.search_open.set(true);
        timeout(0, move || {
            if let Some(i) = input_el() {
                i.select();
                let _ = i.focus();
            }
        });
        self.run_search();
        spawn(async move {
            if let Ok(list) = invoke::<_, Vec<SavedSearch>>("saved_searches", &json!({})).await {
                self.set_saved(list);
            }
        });
    }

    /// The backend's list of saved searches, shown at once if the query is empty.
    fn set_saved(self, list: Vec<SavedSearch>) {
        if self.config.with_untracked(|c| c.saved_searches != list) {
            self.config.update(|c| c.saved_searches = list);
            if self.search_open.get_untracked() && self.search_query.with_untracked(|q| q.is_empty()) {
                self.run_search();
            }
        }
    }

    fn save_current_search(self) {
        let query = self.search_query.get_untracked().trim().to_string();
        let (match_case, whole_word) = (self.search_case.get_untracked(), self.search_word.get_untracked());
        self.close_search();
        spawn(async move {
            let Some(name) = prompt_text("Save search", "Name (an existing name is replaced)", &query).await else { return };
            let search = SavedSearch { name, query, match_case, whole_word };
            match invoke::<_, Vec<SavedSearch>>("save_search", &json!({ "search": search })).await {
                Ok(list) => {
                    self.set_saved(list);
                    toast("Saved. It is listed when you open search.", "info");
                }
                Err(e) => toast_err(e),
            }
        });
    }

    fn delete_saved_search(self, name: String) {
        spawn(async move {
            match invoke::<_, Vec<SavedSearch>>("delete_search", &json!({ "name": name })).await {
                Ok(list) => self.set_saved(list),
                Err(e) => toast_err(e),
            }
        });
    }

    pub fn close_search(self) {
        if self.search_open.get_untracked() {
            self.search_open.set(false);
            refocus(OPENER.with(|o| o.borrow_mut().take()));
        }
    }

    /// Debounced (120 ms) search of the current input value; recent files and commands need no
    /// waiting.
    pub fn run_search(self) {
        if self.search_query.with_untracked(|q| q.trim().is_empty() || q.starts_with('>')) {
            self.search_timer.with_value(|t| t.clear());
            spawn(async move { self.search_now().await });
            return;
        }
        self.search_busy.set(true);
        self.search_timer.with_value(|t| {
            t.set(120, move || spawn(async move { self.search_now().await }))
        });
    }

    async fn search_now(self) {
        let q = self.search_query.get_untracked().trim().to_string();
        let rows: Vec<SearchRow> = if let Some(cmd_q) = q.strip_prefix('>') {
            cmd_rows(cmd_q, |id| self.key_of_untracked(id))
        } else if q.is_empty() {
            self.recent_rows()
        } else {
            let args = json!({"query": q, "matchCase": self.search_case.get_untracked(), "wholeWord": self.search_word.get_untracked()});
            let hits = match invoke::<_, Vec<SearchResult>>("search", &args).await {
                Ok(h) => h,
                Err(e) => {
                    toast_err(e);
                    Vec::new()
                }
            };
            if self.search_query.get_untracked().trim() != q {
                return;
            }
            self.result_rows(&q, hits)
        };
        self.search_busy.set(false);
        self.search_sel.set(0);
        self.search_results.set(rows);
        if let Some(l) = by_id("search-results") {
            l.set_scroll_top(0);
        }
    }

    /// Recent files (but the open one, so that Enter goes to the previous file), then commands.
    fn recent_rows(self) -> Vec<SearchRow> {
        let recent = self.overview.with_untracked(|o| o.recent.clone());
        let mut out: Vec<SearchRow> = self.config.with_untracked(|c| {
            c.saved_searches
                .iter()
                .map(|s| SearchRow { name: s.name.clone(), path: s.name.clone(), snippet: Some(s.query.clone()), ..row("Saved searches", "saved") })
                .collect()
        });
        let recent_rows: Vec<SearchRow> = recent
            .into_iter()
            .filter(|e| !self.is_current(e.root, &e.path))
            .take(RECENT_ROWS)
            .map(|e| SearchRow {
                root: e.root,
                is_dir: e.kind == "folder",
                snippet: Some(home_time(e.opened)),
                path: e.path,
                name: e.name,
                kind: e.kind,
                ..row("Recent files", "recent")
            })
            .collect();
        out.extend(recent_rows);
        out.extend(cmd_rows("", |id| self.key_of_untracked(id)));
        out
    }

    fn result_rows(self, q: &str, hits: Vec<SearchResult>) -> Vec<SearchRow> {
        let mut out = Vec::new();
        // Finish the tag that is being typed.
        if let Some(start) = tag_being_typed(q) {
            let tags = self.overview.with_untracked(|o| o.tags.clone());
            if !tags.iter().any(|(t, _)| t.to_lowercase() == start) {
                out.extend(tags.into_iter().filter(|(t, _)| t.to_lowercase().starts_with(&start) && !t.contains(' ')).map(|(t, n)| SearchRow {
                    name: format!("#{t}"),
                    path: t,
                    kind: "tag".into(),
                    snippet: Some(format!("{n} file{}", if n == 1 { "" } else { "s" })),
                    ..row("Tags", "tag")
                }));
            }
        }
        let hits: Vec<SearchResult> = hits.into_iter().filter(|h| !self.is_hidden_build_file(h.root, &h.path)).collect();
        let (more, hits): (Vec<_>, Vec<_>) = hits.into_iter().partition(|h| h.source == "more");
        let (names, inside): (Vec<_>, Vec<_>) = hits.into_iter().partition(|h| h.source == "name");
        let to_row = |h: SearchResult| SearchRow {
            section: match (h.match_kind.as_str(), h.source.as_str()) {
                ("annotation", _) => "PDF highlights",
                ("comment", _) => "Comments",
                (_, "name") => "Files and folders",
                (_, "note") => "Companion notes",
                _ => "In files",
            },
            // The text is worth a line when it shows the match, not when it is just the start
            // of a file found by its name, or the path that is already there.
            snippet: h.snippet.filter(|s| h.source != "name" && *s != crate::util::esc(&h.path) || s.contains("<mark>")),
            root: h.root,
            path: h.path,
            name: h.name,
            kind: h.kind,
            is_dir: h.is_dir,
            source: h.source,
            match_kind: h.match_kind,
            page: h.page,
            sheet: h.sheet,
            line: h.line,
        };
        out.extend(names.into_iter().map(to_row));
        let found = out.len();
        // Guessing at names would ignore filters, operators and the exact-match options.
        let filtered = has_syntax(q) || self.search_case.get_untracked() || self.search_word.get_untracked();
        if !filtered && found < FUZZY_ROWS {
            let fuzzy = self.fuzzy_names(q, &out);
            out.extend(fuzzy);
        }
        // Sections stay together: contents, companion notes, highlights.
        let mut inside: Vec<SearchRow> = inside.into_iter().map(to_row).filter(|r| !out.iter().any(|o| o.source == "name" && o.root == r.root && o.path == r.path && r.source == "file")).collect();
        inside.sort_by_key(|r| match r.section { "In files" => 0, "Companion notes" => 1, _ => 2 });
        let commands = if has_syntax(q) { Vec::new() } else { cmd_rows(q, |id| self.key_of_untracked(id)) };
        out.extend(inside);
        out.extend(more.into_iter().map(|h| SearchRow { name: h.name, ..row("More", "more") }));
        out.extend(commands);
        out
    }

    /// Files whose words start with the letters of the query, which the backend's plain name
    /// search does not find.
    fn fuzzy_names(self, q: &str, have: &[SearchRow]) -> Vec<SearchRow> {
        fn walk(nodes: &[Node], root: u32, q: &str, out: &mut Vec<(usize, usize, FlEntry)>) {
            for n in nodes {
                if let Some(used) = word_prefix_match(&n.name, q) {
                    out.push((used, n.name.chars().count(), FlEntry::from_node(root, n, true)));
                }
                walk(n.children.as_deref().unwrap_or_default(), root, q, out);
            }
        }
        let mut found = Vec::new();
        self.trees.with_untracked(|t| t.iter().filter(|(root, _)| !self.is_loose(**root)).for_each(|(root, nodes)| walk(nodes, *root, q, &mut found)));
        found.sort_by(|a, b| (a.0, a.1, &a.2.path).cmp(&(b.0, b.1, &b.2.path)));
        found
            .into_iter()
            .map(|f| f.2)
            .filter(|f| !have.iter().any(|r| r.root == f.root && r.path == f.path) && !self.is_hidden_build_file(f.root, &f.path))
            .take(FUZZY_ROWS)
            .map(|f| SearchRow { root: f.root, path: f.path, name: f.name, kind: f.kind, is_dir: f.is_dir, ..row("Files and folders", "name") })
            .collect()
    }

    /// Open result `i`; with `to_edit`, in the editor.
    pub fn pick_search(self, i: usize, to_edit: bool) {
        let Some(r) = self.search_results.with_untracked(|v| v.get(i).cloned()) else { return };
        let query = self.search_query.get_untracked();
        if r.source == "more" {
            return;
        }
        if r.source == "saved" {
            let found = self.config.with_untracked(|c| c.saved_searches.iter().find(|s| s.name == r.path).cloned());
            if let Some(s) = found {
                self.search_query.set(s.query);
                self.search_case.set(s.match_case);
                self.search_word.set(s.whole_word);
                self.run_search();
                if let Some(i) = input_el() {
                    let _ = i.focus();
                }
            }
            return;
        }
        if r.source == "tag" {
            let q = query.trim_end();
            let keep = q.rfind(char::is_whitespace).map_or("", |i| &q[..i + 1]);
            self.search_query.set(format!("{keep}tag:{} ", r.path));
            self.run_search();
            if let Some(i) = input_el() {
                let _ = i.focus();
            }
            return;
        }
        self.close_search();
        if r.source == "cmd" {
            run_command(self, &r.path);
            return;
        }
        self.reveal_in_tree(r.root, &r.path);
        let mut target_jump = r.page.or(r.line).filter(|&n| n > 0).map(|n| n as u32);
        let open_comments = r.match_kind == "comment";
        let open_notes = !open_comments && (r.source == "note" || r.match_kind == "annotation");
        spawn(async move {
            // A match inside the file: ask where it is. Lines are only addressable in the
            // editor, so they are looked up before opening. A large PDF takes a while to
            // search, so it opens first and jumps when the page is known.
            let wants_match = target_jump.is_none() && r.source == "file" && !r.is_dir;
            let pdf = r.kind == "pdf";
            let args = serde_json::json!({"root": r.root, "path": r.path, "query": query});
            let mut edit = to_edit.then_some(true);
            if wants_match && !pdf {
                if let Ok(at) = invoke::<_, MatchLocation>("locate_match", &args).await {
                    target_jump = at.line;
                    edit = at.line.map(|_| true).or(edit);
                }
            }
            self.open_entry(r.root, &r.path, edit).await;
            if open_comments {
                self.show_comments(true);
            }
            if wants_match && pdf {
                if let Ok(at) = invoke::<_, MatchLocation>("locate_match", &args).await {
                    if !self.is_current(r.root, &r.path) {
                        return;
                    }
                    target_jump = at.page;
                }
            }
            if open_notes {
                self.toggle_notes(Some(true));
            }
            if let Some(pos) = target_jump {
                for _ in 0..80 {
                    if let Some(go) = self.viewer.get_value().and_then(|v| v.goto_line) {
                        go(pos);
                        break;
                    }
                    sleep(50).await;
                }
            }
        });
    }
}

#[component]
pub fn SearchOverlay() -> impl IntoView {
    let store = use_store();
    let on_key = move |ev: web_sys::KeyboardEvent| {
        let n = store.search_results.with_untracked(|r| r.len());
        let in_input = ev.target().is_some_and(|t| t.dyn_ref::<web_sys::HtmlInputElement>().is_some());
        match ev.key().as_str() {
            "Tab" => crate::dialogs::trap_tab(&ev, ".search-panel"),
            "ArrowDown" | "ArrowUp" | "PageDown" | "PageUp" if n > 0 => {
                ev.prevent_default();
                let cur = store.search_sel.get_untracked();
                store.search_sel.set(match ev.key().as_str() {
                    "ArrowDown" => (cur + 1) % n,
                    "ArrowUp" => (cur + n - 1) % n,
                    "PageDown" => (cur + 8).min(n - 1),
                    _ => cur.saturating_sub(8),
                });
                timeout(0, || {
                    if let Some(el) = query(".sr.sel") {
                        crate::util::scroll_nearest(&el);
                    }
                });
            }
            "Delete" if store.search_query.with_untracked(|q| q.is_empty()) => {
                let row = store.search_results.with_untracked(|r| r.get(store.search_sel.get_untracked()).cloned());
                if let Some(r) = row.filter(|r| r.source == "saved") {
                    ev.prevent_default();
                    store.delete_saved_search(r.path);
                }
            }
            "Enter" if in_input => {
                ev.prevent_default();
                store.pick_search(store.search_sel.get_untracked(), ev.ctrl_key() || ev.meta_key());
            }
            "Escape" => {
                ev.prevent_default();
                ev.stop_propagation();
                store.close_search();
            }
            _ => {}
        }
    };
    let list = move || {
        let rows = store.search_results.get();
        if rows.is_empty() {
            let q = store.search_query.with(|q| q.trim().to_string());
            if store.search_busy.get() {
                return view! { <div class="sr-empty">"Searching\u{2026}"</div> }.into_any();
            }
            if q.starts_with('>') {
                return view! { <div class="sr-empty"><p>"No command with that name."</p></div> }.into_any();
            }
            let filtered = q.split_whitespace().any(|w| w.contains(':'));
            let words = q.split_whitespace().filter(|w| !w.contains(':')).collect::<Vec<_>>().join(" ");
            let name: String = words.chars().filter(|c| !"/\\:*?\"<>|".contains(*c)).collect();
            let hint = if filtered { "Try it without the filters above, or with fewer words." } else { "Check the spelling, or try fewer words or just the start of one." };
            let folder = current_folder(store).filter(|_| !name.is_empty());
            return view! {
                <div class="sr-empty">
                    <p>{if words.is_empty() { "No matching files".to_string() } else { format!("No results for \u{201c}{words}\u{201d}") }}</p>
                    <p class="small">{hint}</p>
                    {folder.map(|(root, dir)| {
                        let label = format!("Create a note called \u{201c}{name}\u{201d}");
                        view! {
                            <button class="btn small" on:click=move |_| {
                                store.close_search();
                                let (dir, name) = (dir.clone(), name.clone());
                                spawn(async move { store.new_note_named(root, &dir, &name).await });
                            }>{icon_view("plus", "")}{label}</button>
                        }
                    })}
                </div>
            }
            .into_any();
        }
        let mut last = "";
        let mut out = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            if r.section != last {
                out.push(view! { <div class="sr-section">{r.section}</div> }.into_any());
                last = r.section;
            }
            if r.source == "more" {
                out.push(view! { <div class="sr-empty small">{r.name.clone()}". Add words or filters to narrow the search."</div> }.into_any());
                continue;
            }
            if r.source == "saved" {
                let name = r.path.clone();
                out.push(
                    view! {
                        <div class="sr sr-cmd" role="option" id=format!("sr-{i}") aria-selected=move || (store.search_sel.get() == i).to_string()
                            class:sel=move || store.search_sel.get() == i data-i=i>
                            {icon_view("search", "")}
                            <div class="sr-body">
                                <div class="sr-name"><span>{r.name.clone()}</span><span class="sr-path">{r.snippet.clone()}</span></div>
                            </div>
                            <button class="btn small" title="Delete this saved search (Delete key)"
                                on:click=move |ev: web_sys::MouseEvent| {
                                    ev.stop_propagation();
                                    store.delete_saved_search(name.clone());
                                }>"Delete"</button>
                        </div>
                    }
                    .into_any(),
                );
                continue;
            }
            if r.source == "cmd" || r.source == "tag" {
                let tag = r.source == "tag";
                let shortcut = r.snippet.clone().filter(|s| !s.is_empty()).map(|s| if tag {
                    view! { <span class="sr-path">{s}</span> }.into_any()
                } else {
                    view! { <kbd class="sr-shortcut">{s}</kbd> }.into_any()
                });
                out.push(
                    view! {
                        <div class="sr sr-cmd" role="option" id=format!("sr-{i}") aria-selected=move || (store.search_sel.get() == i).to_string()
                            class:sel=move || store.search_sel.get() == i data-i=i>
                            {icon_view(&r.kind, "")}
                            <div class="sr-body">
                                <div class="sr-name">{r.name.clone()}{shortcut}</div>
                            </div>
                        </div>
                    }
                    .into_any(),
                );
                continue;
            }
            let path = store.place_name(r.root, parent_path(&r.path));
            let jump_pill = if let Some(p) = r.page.filter(|&p| p > 0) {
                Some(view! { <span class="search-jump-pill">{format!("p. {p}")}</span> })
            } else if let Some(sh) = r.sheet.as_ref().filter(|s| !s.is_empty()) {
                Some(view! { <span class="search-jump-pill">{sh.clone()}</span> })
            } else if let Some(l) = r.line.filter(|&l| l > 0) {
                Some(view! { <span class="search-jump-pill">{format!("L{l}")}</span> })
            } else {
                None
            };
            let recent = r.source == "recent";
            let when = recent.then(|| r.snippet.clone()).flatten().map(|s| view! { <span class="sr-when">{s}</span> });
            let snip = r.snippet.clone().filter(|s| !recent && !s.is_empty()).map(|s| view! { <div class="sr-snip" inner_html=s></div> });
            let label = entry_display_name(&r.name, r.is_dir).to_string();
            let (icon_root, icon_path, icon_kind, icon_is_dir) = (r.root, r.path.clone(), r.kind.clone(), r.is_dir);
            let sr_icon = move || match (!icon_is_dir).then(|| store.page_icon(icon_root, &icon_path)).flatten() {
                Some(emoji) => view! { <span class="nd-page-icon-sm" aria-hidden="true">{emoji}</span> }.into_any(),
                None => kind_icon_static(&icon_kind).into_any(),
            };
            out.push(
                view! {
                    <div class="sr" role="option" id=format!("sr-{i}") aria-selected=move || (store.search_sel.get() == i).to_string()
                        title=r.path.clone() class:sel=move || store.search_sel.get() == i data-i=i>
                        {sr_icon}
                        <div class="sr-body">
                            <div class="sr-name"><span>{label}</span>{jump_pill}<span class="sr-path">{path}</span>{when}</div>
                            {snip}
                        </div>
                    </div>
                }
                .into_any(),
            );
        }
        out.collect_view().into_any()
    };
    view! {
        <div id="search-overlay" class:open=move || store.search_open.get()
            on:mousedown=move |ev: web_sys::MouseEvent| { if ev.target() == ev.current_target() { store.close_search(); } }>
            <div class="search-panel" role="dialog" aria-modal="true" aria-label="Search" on:keydown=on_key>
                <div class="search-head">
                    {icon_view("search", "")}
                    <input id="search-input" placeholder="Search files and their contents" role="combobox" aria-expanded="true"
                        aria-controls="search-results" aria-activedescendant=move || format!("sr-{}", store.search_sel.get()) spellcheck="false" autocomplete="off"
                        prop:value=move || store.search_query.get()
                        on:input=move |ev| { store.search_query.set(event_target_value(&ev)); store.run_search(); }/>
                    <span class="search-busy" hidden=move || !store.search_busy.get() || store.search_results.with(|r| r.is_empty())></span>
                    <kbd>"Esc"</kbd>
                </div>
                <div class="search-chips" role="group" aria-label="Search filters">
                    {SEARCH_CHIPS.iter().map(|&(label, tokens, about)| {
                        let on = move || has_chip(&store.search_query.get(), tokens);
                        view! {
                            <button class="search-chip" class:active=on aria-pressed=move || on().to_string()
                                title=format!("{about} (you can also type {tokens})")
                                on:click=move |_| {
                                    let cur = store.search_query.get_untracked();
                                    store.search_query.set(toggle_chip(&cur, tokens));
                                    store.run_search();
                                    if let Some(el) = input_el() {
                                        let _ = el.focus();
                                    }
                                }
                            >{label}</button>
                        }
                    }).collect_view()}
                    {[("Match case", store.search_case), ("Whole word", store.search_word)].map(|(label, on)| view! {
                        <button class="search-chip" class:active=move || on.get() aria-pressed=move || on.get().to_string()
                            on:click=move |_| {
                                on.update(|v| *v = !*v);
                                store.run_search();
                                if let Some(el) = input_el() {
                                    let _ = el.focus();
                                }
                            }
                        >{label}</button>
                    }).collect_view()}
                    <button class="search-chip" title="Keep this search and its options"
                        hidden=move || store.search_query.with(|q| q.trim().is_empty() || q.starts_with('>'))
                        on:click=move |_| store.save_current_search()>"Save search"</button>
                </div>
                <div id="search-results" role="listbox" aria-label="Results"
                    on:pointermove=move |ev: web_sys::PointerEvent| {
                        // Pointer and arrow keys move the same selection.
                        let e: web_sys::Event = ev.into();
                        let i = crate::util::closest(&e, ".sr").and_then(|r| crate::util::attr(&r, "data-i").parse::<usize>().ok());
                        if let Some(i) = i.filter(|i| *i != store.search_sel.get_untracked()) {
                            store.search_sel.set(i);
                        }
                    }
                    on:click=move |ev: web_sys::MouseEvent| {
                    let edit = ev.ctrl_key() || ev.meta_key();
                    let e: web_sys::Event = ev.into();
                    if let Some(r) = crate::util::closest(&e, ".sr") {
                        if let Ok(i) = crate::util::attr(&r, "data-i").parse::<usize>() { store.pick_search(i, edit); }
                    }
                }>{list}</div>
                <footer class="search-foot">
                    <span><kbd>"\u{2191}"</kbd><kbd>"\u{2193}"</kbd>" choose"</span>
                    <span><kbd>"Enter"</kbd>" open"</span>
                    <span><kbd>"Ctrl Enter"</kbd>" edit"</span>
                    <span><kbd>">"</kbd>" commands only"</span>
                </footer>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_prefixes_find_names() {
        for q in ["grpr", "gp", "grantprop", "prop", "Grant proposal"] {
            assert!(word_prefix_match("Grant proposal.md", q).is_some(), "{q}");
        }
        assert!(word_prefix_match("Week 12 notes.md", "w12").is_some());
        assert!(word_prefix_match("LinearAlgebra.tex", "linalg").is_some());
        // Letters from the middle of a word do not count, nor does another order.
        for q in ["rant", "propgrant", "gx", "g"] {
            assert!(word_prefix_match("Grant proposal.md", q).is_none(), "{q}");
        }
        assert!(word_prefix_match("Grant proposal.md", "grant") < word_prefix_match("Grant proposal.md", "grpr"));
    }

    #[test]
    fn chips_toggle_their_words() {
        assert_eq!(toggle_chip("budget", "ext:xlsx ext:csv"), "budget ext:xlsx ext:csv ");
        assert_eq!(toggle_chip("budget ext:xlsx ext:csv", "ext:xlsx ext:csv"), "budget ");
        assert_eq!(toggle_chip("", "tag:"), "tag:");
        assert_eq!(toggle_chip("a tag:work", "tag:"), "a ");
        assert_eq!(tag_being_typed("x tag:#Wo").as_deref(), Some("wo"));
        assert_eq!(tag_being_typed("tag:work "), None);
    }
}
