//! App state (port of `S` in `ui/app.js`) as Leptos signals, passed around as a `Copy` handle.
//!
//! Contract for every UI module: get it with `use_store()` (components) or capture the `Store`
//! value in closures and async blocks (context is not available there); never keep a second
//! copy of these values. Keys of open folders are `key(root, path)` strings, stored under the
//! same localStorage keys as the JS UI ("expanded", "collapsedRoots") so both UIs share them.

use std::collections::{HashMap, HashSet};

use leptos::leptos_dom::helpers::TimeoutHandle;
use leptos::prelude::*;
use notedeck_types::{Config, HeadingItem, Meta, Node, Overview, WordStats};

use crate::util::{storage_get, storage_set, Timer};
use crate::viewers::{FindCount, ViewerApi};

/// What the main area shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Current {
    Entry { root: u32, path: String, kind: String, is_dir: bool },
    Tag(String),
}

impl Current {
    pub fn key(&self) -> Option<String> {
        match self {
            Current::Entry { root, path, .. } => Some(key(*root, path)),
            Current::Tag(_) => None,
        }
    }
}

pub fn key(root: u32, path: &str) -> String {
    format!("{root}:{path}")
}

/// What is rendered inside `#viewer`. `File(epoch)` is a viewer mount; bumping the epoch
/// remounts it (open, edit/view switch, external change).
#[derive(Clone, Debug, PartialEq)]
pub enum MainView {
    Home,
    Folder,
    Tag(String),
    Graph,
    Tasks,
    Calendar,
    File(u64),
    Missing(String),
}

/// One open tab / one history entry (`{root, path, kind, isDir}`).
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub root: u32,
    pub path: String,
    pub kind: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Hist {
    Entry(Target),
    Tag(String),
}

/// Row of the search palette.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchRow {
    pub root: u32,
    pub path: String,
    pub name: String,
    pub kind: String,
    pub is_dir: bool,
    pub snippet: Option<String>,
    pub source: String,
    pub section: &'static str,
    pub match_kind: String,
    pub page: Option<i64>,
    pub sheet: Option<String>,
    pub line: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortCol {
    Name,
    Type,
    Size,
    Modified,
}

// ------------------------------------------------------------------ the store

#[derive(Clone, Copy)]
pub struct Store {
    pub config: RwSignal<Config>,
    /// root id -> tree from `list_tree`
    pub trees: RwSignal<HashMap<u32, Vec<Node>>>,
    /// Files open on their own, by root id (`files.rs`). Never saved.
    pub loose: RwSignal<HashMap<u32, crate::files::LooseFile>>,
    pub expanded: RwSignal<HashSet<String>>,
    pub collapsed_roots: RwSignal<HashSet<u32>>,
    pub current: RwSignal<Option<Current>>,
    /// Status bar text.
    pub status: RwSignal<String>,
    pub dirty: RwSignal<bool>,
    pub edit: RwSignal<bool>,
    /// The open viewer's controller (find, save, outline …), set by the viewer when it mounts.
    pub viewer: StoredValue<Option<ViewerApi>, LocalStorage>,

    // --- shell
    pub main: RwSignal<MainView>,
    pub viewer_class: RwSignal<String>,
    pub epoch: StoredValue<u64>,
    pub has_libreoffice: RwSignal<bool>,
    /// Resolved "light" | "dark" (feeds `ViewerCtx.theme`).
    pub theme: RwSignal<String>,
    /// Whether rendered document pages (PDF/LaTeX/Word/PPTX) use the Night Paper dim filter in dark mode.
    pub paper_dim: RwSignal<bool>,
    pub preview_vars: RwSignal<Option<serde_json::Value>>,
    pub theme_props: StoredValue<Vec<String>>,
    pub overview: RwSignal<Overview>,
    pub meta: RwSignal<Meta>,
    pub modified: StoredValue<i64>,
    pub sidebar_collapsed: RwSignal<bool>,
    /// Sidebar pane: "files", "git" or "ssh".
    pub side_pane: RwSignal<String>,
    /// Recent SSH destinations, newest first.
    pub ssh_recent: RwSignal<Vec<crate::actions::SshRecent>>,
    /// Activity rail buttons the user hid (ids such as "graph", "git").
    pub rail_hidden: RwSignal<Vec<String>>,
    pub kb_focus: RwSignal<String>,
    pub just_dragged: StoredValue<bool>,
    pub drop_overlay: RwSignal<Option<String>>,

    // tabs and history
    pub tabs: RwSignal<Vec<Target>>,
    pub history: RwSignal<Vec<Hist>>,
    pub hist_idx: RwSignal<i32>,
    pub navigating: StoredValue<bool>,

    // folder view
    pub folder_sort: RwSignal<(SortCol, bool)>,
    pub folder_filter: RwSignal<String>,
    /// Bumped whenever a library's index changed.
    pub index_rev: RwSignal<u64>,
    /// Page emoji icons indexed from YAML front matter: `(root, rel_path) -> sanitized emoji`.
    pub page_icons: RwSignal<HashMap<(u32, String), String>>,

    // status bar
    pub words: RwSignal<Option<WordStats>>,

    // find / outline
    pub find_open: RwSignal<bool>,
    pub find_query: RwSignal<String>,
    pub find_count: RwSignal<Option<FindCount>>,
    pub outline_open: RwSignal<bool>,
    pub outline_items: RwSignal<Vec<HeadingItem>>,

    // companion notes
    pub notes_open: RwSignal<bool>,
    pub comments: crate::comments::Comments,
    pub notes_preview: RwSignal<bool>,
    pub notes_target: RwSignal<Option<(u32, String)>>,
    pub notes_body: RwSignal<String>,
    /// Bumped when a PDF highlight is added, edited or deleted.
    pub annot_rev: RwSignal<u64>,
    pub notes_dirty: StoredValue<bool>,
    pub notes_status: RwSignal<String>,
    pub notes_html: RwSignal<String>,
    pub notes_width: RwSignal<u32>,
    pub notes_timer: StoredValue<Timer, LocalStorage>,

    // autosave
    pub autosave_timer: StoredValue<Timer, LocalStorage>,
    pub saving_now: StoredValue<bool>,
    /// Disk version of a conflict the user put off: autosave doesn't ask about it again.
    pub conflict_seen: StoredValue<Option<String>>,
    pub reload_timers: StoredValue<HashMap<u32, TimeoutHandle>>,

    // search palette
    pub search_open: RwSignal<bool>,
    pub search_results: RwSignal<Vec<SearchRow>>,
    pub search_sel: RwSignal<usize>,
    pub search_query: RwSignal<String>,
    pub search_case: RwSignal<bool>,
    pub search_word: RwSignal<bool>,
    /// The find and replace panel, and whether it is writing files.
    pub bulk_open: RwSignal<bool>,
    pub bulk_busy: RwSignal<bool>,
    /// The panel renames a tag instead of replacing text.
    pub bulk_tags: RwSignal<bool>,
    pub search_timer: StoredValue<Timer, LocalStorage>,
    pub persist_timer: StoredValue<Timer, LocalStorage>,

    // --- shell: tabs, missing files, shortcuts help, focus mode, saved state
    /// `key()` of the preview tabs (italic): at most one file and one folder, replaced by the
    /// next one opened. Editing, double-click or an explicit "open" makes a tab permanent.
    pub preview_tabs: RwSignal<HashSet<String>>,
    /// Make this entry's tab permanent as soon as it opens (double-click, Ctrl+click).
    pub pin_wish: StoredValue<Option<String>>,
    /// Closed tabs with their position, newest last (Ctrl+Shift+T).
    pub closed_tabs: RwSignal<Vec<(usize, Target)>>,
    /// The entry behind `MainView::Missing`, and where it seems to have been renamed to.
    pub missing: RwSignal<Option<(Target, Option<String>)>>,
    pub shortcuts_open: RwSignal<bool>,
    /// The command a new key is being recorded for (Settings > Keyboard shortcuts).
    pub recording: RwSignal<Option<crate::shortcuts_page::Recording>>,
    /// Focus mode: only the toolbar and the document are shown.
    pub zen: RwSignal<bool>,
    pub tags_open: RwSignal<bool>,
    pub save_failed: RwSignal<bool>,
    /// Time of day of the last save of the open file ("" = not saved since it was opened).
    pub saved_at: RwSignal<String>,
    /// `Date.now()` of that save: tells our own writes from changes made by other programs.
    pub saved_ms: StoredValue<f64>,
    /// When the open entry was opened (`Date.now()`).
    pub opened_ms: StoredValue<f64>,
    /// The last file status line written to the status bar.
    pub file_status: StoredValue<String>,
    // --- sidebar area: file tree, folder view, search palette
    /// Show LaTeX build files (.aux, .log …) in the file lists.
    pub show_build: RwSignal<bool>,
    pub tree_filter_open: RwSignal<bool>,
    pub tree_filter: RwSignal<String>,
    pub folder_mode: RwSignal<crate::folder_views::FolderMode>,
    /// The search in the palette is still running.
    pub search_busy: RwSignal<bool>,
}

/// Not the older "paperDim": that one was easy to switch on by accident and stuck, so
/// everyone starts again with the original page colours.
const PAPER_DIM_KEY: &str = "nightPaper";

fn ls_flag(k: &str) -> bool {
    storage_get(k).as_deref() == Some("1")
}

impl Store {
    pub fn new() -> Self {
        let expanded: HashSet<String> = storage_get("expanded")
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let collapsed: HashSet<u32> = storage_get("collapsedRoots")
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let notes_w = storage_get("notesWidth").and_then(|s| s.parse::<u32>().ok()).filter(|w| *w > 0).unwrap_or(340);
        Store {
            config: RwSignal::new(Config::default()),
            trees: RwSignal::new(HashMap::new()),
            loose: RwSignal::new(HashMap::new()),
            expanded: RwSignal::new(expanded),
            collapsed_roots: RwSignal::new(collapsed),
            current: RwSignal::new(None),
            status: RwSignal::new(String::new()),
            dirty: RwSignal::new(false),
            edit: RwSignal::new(false),
            viewer: StoredValue::new_local(None),
            main: RwSignal::new(MainView::Home),
            viewer_class: RwSignal::new("viewer".into()),
            epoch: StoredValue::new(0),
            has_libreoffice: RwSignal::new(false),
            theme: RwSignal::new("light".into()),
            paper_dim: RwSignal::new(ls_flag(PAPER_DIM_KEY)),
            preview_vars: RwSignal::new(None),
            theme_props: StoredValue::new(Vec::new()),
            overview: RwSignal::new(Overview::default()),
            meta: RwSignal::new(Meta::default()),
            modified: StoredValue::new(0),
            sidebar_collapsed: RwSignal::new(ls_flag("sidebarCollapsed")),
            side_pane: RwSignal::new(crate::util::storage_get("ndSidePane").filter(|p| p == "git" || p == "ssh").unwrap_or_else(|| "files".into())),
            ssh_recent: RwSignal::new(crate::actions::ssh_recents()),
            rail_hidden: RwSignal::new(
                crate::util::storage_get("ndRailHidden").unwrap_or_default().split(',').filter(|s| !s.is_empty()).map(String::from).collect(),
            ),
            kb_focus: RwSignal::new(String::new()),
            just_dragged: StoredValue::new(false),
            drop_overlay: RwSignal::new(None),
            tabs: RwSignal::new(Vec::new()),
            history: RwSignal::new(Vec::new()),
            hist_idx: RwSignal::new(-1),
            navigating: StoredValue::new(false),
            folder_sort: RwSignal::new(crate::folder::sort_from_storage()),
            folder_filter: RwSignal::new(String::new()),
            index_rev: RwSignal::new(0),
            page_icons: RwSignal::new(HashMap::new()),
            words: RwSignal::new(None),
            find_open: RwSignal::new(false),
            find_query: RwSignal::new(String::new()),
            find_count: RwSignal::new(None),
            outline_open: RwSignal::new(false),
            outline_items: RwSignal::new(Vec::new()),
            notes_open: RwSignal::new(ls_flag("notesOpen")),
            comments: crate::comments::Comments::new(),
            notes_preview: RwSignal::new(false),
            notes_target: RwSignal::new(None),
            notes_body: RwSignal::new(String::new()),
            annot_rev: RwSignal::new(0),
            notes_dirty: StoredValue::new(false),
            notes_status: RwSignal::new("Ready".into()),
            notes_html: RwSignal::new(String::new()),
            notes_width: RwSignal::new(notes_w.clamp(280, 480)),
            notes_timer: StoredValue::new_local(Timer::new()),
            autosave_timer: StoredValue::new_local(Timer::new()),
            saving_now: StoredValue::new(false),
            conflict_seen: StoredValue::new(None),
            reload_timers: StoredValue::new(HashMap::new()),
            search_open: RwSignal::new(false),
            search_results: RwSignal::new(Vec::new()),
            search_sel: RwSignal::new(0),
            search_query: RwSignal::new(String::new()),
            search_case: RwSignal::new(false),
            search_word: RwSignal::new(false),
            bulk_open: RwSignal::new(false),
            bulk_busy: RwSignal::new(false),
            bulk_tags: RwSignal::new(false),
            search_timer: StoredValue::new_local(Timer::new()),
            persist_timer: StoredValue::new_local(Timer::new()),
            preview_tabs: RwSignal::new(HashSet::new()),
            pin_wish: StoredValue::new(None),
            closed_tabs: RwSignal::new(Vec::new()),
            missing: RwSignal::new(None),
            shortcuts_open: RwSignal::new(false),
            recording: RwSignal::new(None),
            zen: RwSignal::new(false),
            tags_open: RwSignal::new(false),
            save_failed: RwSignal::new(false),
            saved_at: RwSignal::new(String::new()),
            saved_ms: StoredValue::new(0.0),
            opened_ms: StoredValue::new(0.0),
            file_status: StoredValue::new(String::new()),
            show_build: RwSignal::new(ls_flag("ndShowBuild")),
            tree_filter_open: RwSignal::new(false),
            tree_filter: RwSignal::new(String::new()),
            folder_mode: RwSignal::new(crate::folder_views::FolderMode::from_storage()),
            search_busy: RwSignal::new(false),
        }
    }

    pub fn save_expanded(&self) {
        let ex: Vec<String> = self.expanded.get_untracked().into_iter().collect();
        let cr: Vec<u32> = self.collapsed_roots.get_untracked().into_iter().collect();
        storage_set("expanded", &serde_json::to_string(&ex).unwrap_or_default());
        storage_set("collapsedRoots", &serde_json::to_string(&cr).unwrap_or_default());
    }

    pub fn set_paper_dim(&self, on: bool) {
        self.paper_dim.set(on);
        storage_set(PAPER_DIM_KEY, if on { "1" } else { "0" });
    }

    pub fn toggle_paper_dim(&self) -> bool {
        let on = !self.paper_dim.get_untracked();
        self.set_paper_dim(on);
        on
    }

    pub fn root_name(&self, id: u32) -> String {
        self.root_by_id(id).map(|r| r.name).unwrap_or_else(|| "Folder".into())
    }

    /// Sanitized page emoji icon for `(root, path)`, if set (reactive).
    pub fn page_icon(&self, root: u32, path: &str) -> Option<String> {
        if path.is_empty() {
            return None;
        }
        self.page_icons
            .with(|m| m.get(&(root, path.to_string())).cloned())
            .and_then(|raw| notedeck_types::page::sanitize_icon(&raw))
    }

    /// Replace cached page emoji icons for `root` (skips notifying listeners when unchanged).
    pub fn set_page_icons(&self, root: u32, icons: HashMap<String, String>) {
        let clean: HashMap<String, String> = icons
            .into_iter()
            .filter_map(|(path, raw)| notedeck_types::page::sanitize_icon(&raw).map(|icon| (path, icon)))
            .collect();
        let unchanged = self.page_icons.with_untracked(|m| {
            let mut count = 0usize;
            for ((r, p), v) in m.iter() {
                if *r == root {
                    if clean.get(p) != Some(v) {
                        return false;
                    }
                    count += 1;
                }
            }
            count == clean.len()
        });
        if unchanged {
            return;
        }
        self.page_icons.update(|m| {
            m.retain(|(r, _), _| *r != root);
            for (path, icon) in clean {
                m.insert((root, path), icon);
            }
        });
    }

    /// Find a node in the loaded trees. `path == ""` is the library root as a synthetic folder
    /// (`findNode` in app.js), so opening a library root works.
    /// A folder comes with a copy of everything below it: where its own fields are enough, use
    /// `node_info`, and `with_children` to look at what is in it.
    pub fn find_node(&self, root: u32, path: &str) -> Option<Node> {
        let children = self.with_children(root, path, |c| c.map(<[Node]>::to_vec));
        self.node_info(root, path).map(|n| Node { children, ..n })
    }

    /// `find_node` without the children.
    pub fn node_info(&self, root: u32, path: &str) -> Option<Node> {
        if path.is_empty() {
            // The folder of a single file is not open.
            if self.is_loose(root) {
                return None;
            }
            return Some(Node {
                name: self.root_name(root),
                path: String::new(),
                is_dir: true,
                kind: "folder".into(),
                size: 0,
                modified: 0,
                children: None,
            });
        }
        self.trees.with_untracked(|t| {
            t.get(&root).and_then(|nodes| walk_to(nodes, path)).map(|n| Node {
                name: n.name.clone(),
                path: n.path.clone(),
                is_dir: n.is_dir,
                kind: n.kind.clone(),
                size: n.size,
                modified: n.modified,
                children: None,
            })
        })
    }

    /// What is directly in a folder, borrowed. `None` for a file or an entry that is not there.
    /// The library root (`""`) is always a folder, empty while its tree is not read.
    pub fn with_children<T>(&self, root: u32, path: &str, f: impl FnOnce(Option<&[Node]>) -> T) -> T {
        self.trees.with_untracked(|t| f(children_of(t.get(&root).map(Vec::as_slice), path)))
    }

    /// Whether an entry is in the loaded trees (reactive: tracks the trees).
    pub fn has_entry(&self, root: u32, path: &str) -> bool {
        fn walk(nodes: &[Node], path: &str) -> bool {
            nodes.iter().any(|n| {
                n.path == path
                    || path.strip_prefix(n.path.as_str()).is_some_and(|r| r.starts_with('/'))
                        && n.children.as_deref().is_some_and(|c| walk(c, path))
            })
        }
        path.is_empty() && self.config.with(|c| c.roots.iter().any(|r| r.id == root))
            || self.trees.with(|t| t.get(&root).is_some_and(|n| walk(n, path)))
    }

    /// The entry is gone from a library that did load. An SSH library that is not connected has
    /// an empty tree, which says nothing about its files.
    pub fn is_gone(&self, root: u32, path: &str) -> bool {
        self.trees.with(|t| t.get(&root).is_some_and(|n| !n.is_empty())) && !self.has_entry(root, path)
    }

    /// The open entry as a tab/history target.
    pub fn current_target(&self) -> Option<Target> {
        match self.current.get_untracked() {
            Some(Current::Entry { root, path, kind, is_dir }) => Some(Target { root, path, kind, is_dir }),
            _ => None,
        }
    }

    /// True when `(root, path)` is the open entry.
    pub fn is_current(&self, root: u32, path: &str) -> bool {
        self.current.with_untracked(|c| matches!(c, Some(Current::Entry { root: r, path: p, .. }) if *r == root && p == path))
    }

    pub fn next_epoch(&self) -> u64 {
        let e = self.epoch.get_value() + 1;
        self.epoch.set_value(e);
        e
    }

    /// Whether the viewer mounted for `epoch` is still the live one (callback guard).
    pub fn epoch_live(&self, epoch: u64) -> bool {
        self.main.get_untracked() == MainView::File(epoch)
    }
}

pub fn use_store() -> Store {
    expect_context::<Store>()
}

/// Fetch and update cached page emoji icons for `root` from the backend index.
#[allow(dead_code)] // Called by app.rs hook wired by backend-wire.
pub async fn refresh_page_icons(store: Store, root: u32) {
    if store.is_loose(root) {
        return;
    }
    if let Ok(icons) = crate::tauri::invoke::<_, HashMap<String, String>>(
        "page_icons",
        &serde_json::json!({ "root": root }),
    )
    .await
    {
        store.set_page_icons(root, icons);
    }
}

/// The node at `path` below `nodes` (`/`-separated, as in the tree).
pub fn walk_to<'a>(nodes: &'a [Node], path: &str) -> Option<&'a Node> {
    for n in nodes {
        if n.path == path {
            return Some(n);
        }
        if path.strip_prefix(n.path.as_str()).is_some_and(|r| r.starts_with('/')) {
            if let Some(c) = n.children.as_deref().and_then(|c| walk_to(c, path)) {
                return Some(c);
            }
        }
    }
    None
}

/// The entries of the folder `path` in a library's tree (`None`: the tree is not read).
pub fn children_of<'a>(tree: Option<&'a [Node]>, path: &str) -> Option<&'a [Node]> {
    if path.is_empty() {
        return Some(tree.unwrap_or_default());
    }
    walk_to(tree?, path)?.children.as_deref()
}
