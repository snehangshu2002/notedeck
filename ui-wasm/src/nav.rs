//! The async controller of the shell (port of the navigation half of `ui/app.js`): opening
//! entries, tabs, history, saving, dirty/autosave handling, library reloads. Everything is a
//! method on the `Copy` `Store`, so handlers and tasks capture the store by value.

use leptos::prelude::*;
use notedeck_types::{Config, Meta, Node, Overview, TabRef};
use serde::Serialize;
use serde_json::json;
use wasm_bindgen::JsValue;

use crate::dialogs::{modal, Btn, ModalSpec};
use crate::state::{key, Current, Hist, MainView, Store, Target};
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::util::{
    entry_display_name, esc, fmt_size, kind_label, spawn, storage_get, storage_set, time_hm, timeout, toast, toast_err,
};
use crate::viewers::EDITABLE;

thread_local! {
    /// SSH libraries whose password was already asked for this session.
    static ASKED_PASSWORD: std::cell::RefCell<std::collections::HashSet<u32>> = Default::default();
    /// Per library: the number of the last tree asked for, and of the one shown.
    static TREE_LOADS: std::cell::RefCell<std::collections::HashMap<u32, (u64, u64)>> = Default::default();
    /// Whether LibreOffice has been looked for.
    static LIBREOFFICE_KNOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The number of the last thing that was asked to be shown.
    static SHOWN_ASKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The number of the last overview asked for.
    static OVERVIEW_LOADS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Serialize)]
struct RootArg {
    root: u32,
}

/// Something is asked to be shown. Returns its number.
fn new_ask() -> u64 {
    SHOWN_ASKS.set(SHOWN_ASKS.get() + 1);
    SHOWN_ASKS.get()
}

/// Whether nothing else has been asked for since `ask`.
fn still_wanted(ask: u64) -> bool {
    SHOWN_ASKS.get() == ask
}

fn is_editable(kind: &str) -> bool {
    EDITABLE.contains(&kind)
}

/// Status bar text of a folder: what is directly in it, and the total when it has more below.
fn folder_summary(dirs: usize, files: usize, total: usize) -> String {
    let n = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    match (dirs, files) {
        (0, 0) => "Empty folder".into(),
        (0, _) => n(files, "file"),
        _ if total == files => format!("{} \u{b7} {}", n(dirs, "folder"), n(files, "file")),
        (_, 0) => format!("{} \u{b7} {} inside", n(dirs, "folder"), n(total, "file")),
        _ => format!("{} \u{b7} {} \u{b7} {total} files with subfolders", n(dirs, "folder"), n(files, "file")),
    }
}

thread_local! {
    /// Libraries that changed while this window was not shown.
    static UNSEEN: std::cell::RefCell<std::collections::HashSet<u32>> = Default::default();
}

impl Store {
    // ============================================================== loading

    pub async fn load_tree(self, root: u32) {
        // A single file has none (`files.rs`).
        if self.is_loose(root) {
            return;
        }
        let seq = TREE_LOADS.with_borrow_mut(|l| {
            let n = l.entry(root).or_default();
            n.0 += 1;
            n.0
        });
        let nodes = match invoke::<_, Vec<Node>>("list_tree", &RootArg { root }).await {
            Ok(n) => n,
            Err(e) => {
                // An SSH library that refused the login: ask for the password, once per session.
                let remote = self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root && r.is_ssh()));
                if remote && e.contains("Permission denied") && ASKED_PASSWORD.with(|s| s.borrow_mut().insert(root)) {
                    leptos::task::spawn_local(self.ask_ssh_password(root, Some(e)));
                } else if remote {
                    self.status.set(e);
                }
                Vec::new()
            }
        };
        // Loads overlap: an older listing that arrives late must not replace a newer one.
        let late = TREE_LOADS.with_borrow_mut(|l| {
            let n = l.entry(root).or_default();
            let late = seq < n.1;
            n.1 = n.1.max(seq);
            late
        });
        // Nothing to redraw when nothing changed.
        if late || self.trees.with_untracked(|t| t.get(&root) == Some(&nodes)) {
            return;
        }
        self.trees.update(|t| {
            t.insert(root, nodes);
        });
    }

    /// Load the tree of a library of the settings that has not been read yet.
    pub(crate) async fn need_tree(self, root: u32) {
        let unread = !self.trees.with_untracked(|t| t.contains_key(&root))
            && self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root));
        if unread {
            self.load_tree(root).await;
        }
    }

    pub async fn load_overview(self) {
        let seq = OVERVIEW_LOADS.get() + 1;
        OVERVIEW_LOADS.set(seq);
        if let Ok(o) = invoke::<_, Overview>("overview", &NoArgs {}).await {
            // A newer request is on its way: its answer counts.
            if seq == OVERVIEW_LOADS.get() && self.overview.with_untracked(|now| *now != o) {
                self.overview.set(o);
            }
        }
    }

    /// Whether LibreOffice is installed, asked once.
    pub async fn ensure_libreoffice(self) {
        if LIBREOFFICE_KNOWN.get() {
            return;
        }
        if let Ok(b) = invoke::<_, bool>("has_libreoffice", &NoArgs {}).await {
            self.has_libreoffice.set(b);
            LIBREOFFICE_KNOWN.set(true);
        }
    }

    /// Config, every library tree and the overview (`refreshAll`).
    /// Open what `notedeck <path>` or "Open with" asked for. True when something was opened.
    pub async fn open_asked(self) -> bool {
        let mut any = false;
        for path in invoke::<_, Vec<String>>("take_open_paths", &NoArgs {}).await.unwrap_or_default() {
            match self.open_outside(&path).await {
                Ok(opened) => any |= opened,
                Err(e) => toast_err(e),
            }
        }
        any
    }

    pub async fn refresh_all(self) {
        match invoke::<_, Config>("get_config", &NoArgs {}).await {
            Ok(cfg) => {
                let ids: Vec<u32> = cfg.roots.iter().map(|r| r.id).collect();
                self.config.set(cfg);
                // Drop trees of libraries that no longer exist.
                self.trees.update(|t| t.retain(|id, _| ids.contains(id) || self.is_loose(*id)));
                for id in ids {
                    self.load_tree(id).await;
                }
            }
            Err(e) => self.status.set(format!("Cannot load settings: {e}")),
        }
        self.load_overview().await;
    }

    /// Startup (`init` in app.js). Only what the first screen needs is waited for.
    pub async fn init(self) {
        match invoke::<_, Config>("get_config", &NoArgs {}).await {
            Ok(cfg) => self.config.set(cfg),
            Err(e) => {
                self.status.set(format!("Cannot load settings: {e}"));
                return;
            }
        }
        self.apply_theme();
        self.apply_chrome_vars();
        let cfg_theme_follows_system = |s: Store| s.config.with_untracked(|c| c.theme == "system");
        crate::util::on_media_change(move || {
            if cfg_theme_follows_system(self) {
                self.apply_theme();
            }
        });
        // Before anything is read, so that no change on disk is missed.
        self.bind_events().await;
        self.listen_daily().await;
        spawn(self.ensure_libreoffice());

        let window = crate::tauri::window_target();
        let last: Option<(u32, String)> = storage_get("last")
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| Some((v.get("root")?.as_u64()? as u32, v.get("path")?.as_str()?.to_string())));
        // The library of the file that opens first is read first.
        let first = match &window {
            Some(t) => Some(t.root),
            None => last.as_ref().map(|(r, _)| *r).or_else(|| self.config.with_untracked(|c| c.open_tabs.first().map(|t| t.root))),
        };
        // An SSH library can take long: it must not hold the others back.
        let remote = self.config.with_untracked(|c| c.roots.iter().any(|r| Some(r.id) == first && r.is_ssh()));
        let early = remote.then(|| self.load_other_trees(first));
        // Reading can take long, and the user can open something meanwhile: that stays.
        let ask = SHOWN_ASKS.get();
        if let Some(root) = first {
            self.need_tree(root).await;
        }
        // A window made for one tab shows just that; the saved tabs belong to the main window.
        if let Some(t) = window {
            // A single file is known to the backend only; after a reload it may be gone.
            let there = !self.is_loose(t.root) || self.ensure_loose(t.root).await;
            if still_wanted(ask) {
                if there {
                    self.reveal_in_tree(t.root, &t.path);
                    self.open_entry(t.root, &t.path, None).await;
                } else {
                    self.show_home();
                }
            }
            self.finish_loading(early.unwrap_or_else(|| self.load_other_trees(first))).await;
            return;
        }
        let restored = self.restore_tabs();
        let notice = invoke::<_, Option<String>>("startup_notice", &NoArgs {}).await;
        let drafts = invoke::<_, Vec<serde_json::Value>>("draft_list", &NoArgs {}).await;
        let mut rest = early;
        // A dialog comes before the last file, and restoring a draft may need any library.
        if matches!(notice, Ok(Some(_))) || !matches!(&drafts, Ok(d) if d.is_empty()) {
            let trees = rest.take().unwrap_or_else(|| self.load_other_trees(first));
            self.finish_loading(trees).await;
            self.settle_tabs(&restored);
            if let Ok(Some(msg)) = notice {
                let mut spec = ModalSpec::new("Settings problem");
                spec.message = esc(&msg).replace('\n', "<br>");
                spec.buttons = vec![Btn::primary("OK", "ok")];
                modal(spec).await;
            }
            self.recover_drafts().await;
        }

        // `recover_drafts` may have opened another file, which is then the last one.
        let last: Option<(u32, String)> = storage_get("last")
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| Some((v.get("root")?.as_u64()? as u32, v.get("path")?.as_str()?.to_string())));
        if let Some((root, _)) = &last {
            self.need_tree(*root).await;
        }
        if !still_wanted(ask) {
            // Something else was asked for, or a restored draft has opened its file.
        } else if self.open_asked().await {
            // NoteDeck was started with files or folders.
        } else if let Some((root, path)) = last.filter(|(r, p)| self.node_info(*r, p).is_some()) {
            self.open_entry(root, &path, None).await;
        } else if let Some(t) = self.tabs.get_untracked().first().cloned() {
            self.open_entry(t.root, &t.path, None).await;
        } else {
            self.show_home();
        }
        let trees = rest.unwrap_or_else(|| self.load_other_trees(first));
        self.finish_loading(trees).await;
        self.settle_tabs(&restored);
    }

    /// Start reading every library but `first`, all at once.
    fn load_other_trees(self, first: Option<u32>) -> Vec<crate::util::Receiver<()>> {
        let ids: Vec<u32> = self.config.with_untracked(|c| c.roots.iter().map(|r| r.id).filter(|id| Some(*id) != first).collect());
        ids.into_iter()
            .map(|id| {
                let (tx, rx) = crate::util::oneshot::<()>();
                spawn(async move {
                    self.need_tree(id).await;
                    tx.send(());
                });
                rx
            })
            .collect()
    }

    /// What can wait until the first file is on screen.
    async fn finish_loading(self, trees: Vec<crate::util::Receiver<()>>) {
        // The first full index waits for this.
        spawn(async move {
            let _ = invoke_unit("ui_ready", &NoArgs {}).await;
        });
        spawn(self.load_overview());
        for tree in trees {
            tree.await;
        }
        // Libraries listed above the open file push its row down.
        if let Some(Current::Entry { root, path, .. }) = self.current.get_untracked() {
            if !self.sidebar_collapsed.get_untracked() {
                self.scroll_tree_to(root, &path);
            }
        }
    }

    /// The restored tabs of libraries that have been read since: give them their type from the
    /// tree, and drop those whose file is gone.
    fn settle_tabs(self, restored: &[String]) {
        let open = self.current_target().map(|t| key(t.root, &t.path));
        let mut changed = false;
        let mut tabs = self.tabs.get_untracked();
        tabs.retain_mut(|t| {
            let k = key(t.root, &t.path);
            if !restored.contains(&k) {
                return true;
            }
            match self.node_info(t.root, &t.path) {
                Some(n) => {
                    changed |= t.kind != n.kind || t.is_dir != n.is_dir;
                    (t.kind, t.is_dir) = (n.kind, n.is_dir);
                    true
                }
                None => {
                    let keep = open.as_ref() == Some(&k) || !untrack(|| self.is_gone(t.root, &t.path));
                    changed |= !keep;
                    keep
                }
            }
        });
        if changed {
            self.preview_tabs.update(|p| p.retain(|k| tabs.iter().any(|t| key(t.root, &t.path) == *k)));
            self.tabs.set(tabs);
        }
    }

    pub fn apply_chrome_vars(self) {
        let cfg = self.config.get_untracked();
        crate::util::set_root_var("--sidebar-w", &format!("{}px", cfg.sidebar_width));
        crate::util::set_root_var("--editor-font", &format!("{}px", cfg.font_size));
        crate::util::set_root_var("--notes-w", &format!("{}px", self.notes_width.get_untracked()));
    }

    async fn bind_events(self) {
        leptos::leptos_dom::helpers::window_event_listener_untyped("visibilitychange", move |_| {
            if !crate::util::document().hidden() {
                for root in UNSEEN.take() {
                    self.on_library_changed(root);
                }
            }
        });
        let _ = crate::tauri::listen("library-changed", move |p: JsValue| {
            if let Some(root) = p.as_f64() {
                self.index_rev.update(|r| *r += 1);
                self.on_library_changed(root as u32);
            }
        })
        .await;
        let _ = crate::tauri::listen("index-done", move |_| {
            self.index_rev.update(|r| *r += 1);
            // Tags come from the index.
            spawn(self.load_overview());
            if self.search_open.get_untracked() {
                self.run_search();
            }
        })
        .await;
        if crate::tauri::window_target().is_none() {
            let _ = crate::tauri::listen("git-question", move |p: JsValue| {
                if let Some(root) = p.as_f64() {
                    spawn(self.tell_question(root as u32));
                }
            })
            .await;
            // The first sync can be faster than this window.
            for root in self.config.with_untracked(|c| c.git_auto_commit.clone()) {
                spawn(self.tell_question(root));
            }
        }
        self.bind_os_drop().await;
        self.bind_menu_commands().await;
    }

    pub fn on_library_changed(self, root: u32) {
        // A window that is not shown loads the library once, when it is shown again.
        if crate::util::document().hidden() {
            UNSEEN.with_borrow_mut(|u| u.insert(root));
            return;
        }
        if let Some(h) = self.reload_timers.with_value(|m| m.get(&root).copied()) {
            h.clear();
        }
        let h = timeout(350, move || {
            spawn(async move {
                let before = self.current_target().filter(|t| t.root == root).and_then(|t| self.node_info(root, &t.path));
                self.load_tree(root).await;
                self.load_overview().await;
                self.reload_note(root).await;
                // A missing file came back (undone, or saved by delete-and-replace): show it again.
                if let Some((t, _)) = self.missing.get_untracked() {
                    if t.root == root && self.main.with_untracked(|m| matches!(m, MainView::Missing(_))) {
                        if self.node_info(root, &t.path).is_some() {
                            self.open_entry(root, &t.path, None).await;
                        }
                        return;
                    }
                }
                let Some(cur) = self.current_target() else { return };
                if cur.root != root {
                    return;
                }
                let Some(node) = self.node_info(root, &cur.path) else {
                    if self.trees.with_untracked(|t| t.get(&root).is_none_or(|n| n.is_empty())) {
                        return; // the library itself did not load
                    }
                    if self.dirty.get_untracked() {
                        self.status.set("This file was deleted on disk. Saving will create it again.".into());
                    } else {
                        let moved = before.and_then(|b| self.find_moved(root, &b));
                        self.show_missing(cur, moved);
                    }
                    return;
                };
                // Editors compare the file itself, not its date, and know their own saves.
                if !cur.is_dir && self.viewer.get_value().is_some_and(|v| v.disk.is_some()) {
                    self.modified.set_value(node.modified);
                    self.load_outside_change().await;
                    if self.is_current(root, &cur.path) && self.status.get_untracked() == self.file_status.get_value() {
                        self.set_file_status();
                    }
                    return;
                }
                if cur.is_dir || node.modified == self.modified.get_value() {
                    return;
                }
                // Our own save: by its date, or because it was just now (the file's clock may be off).
                let saved = self.saved_ms.get_value();
                let ours = (node.modified as f64 - saved / 1000.0).abs() <= 3.0 || js_sys::Date::now() - saved < 5000.0;
                let editing = self.edit.get_untracked();
                // Text in an SSH library is edited live together, so the editor is up to date.
                let live = editing && self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root && r.is_ssh()));
                if !self.dirty.get_untracked() {
                    self.modified.set_value(node.modified);
                    if !ours && !live {
                        self.rerender_view(); // changed outside the app
                        if editing {
                            toast(format!("\u{201c}{}\u{201d} changed on disk and was reloaded", entry_display_name(&cur.path, cur.is_dir)), "info");
                        }
                    }
                }
                if self.status.get_untracked() == self.file_status.get_value() {
                    self.set_file_status();
                }
            });
        });
        if let Some(h) = h {
            self.reload_timers.update_value(|m| {
                m.insert(root, h);
            });
        }
    }

    /// Where a file that vanished went: the one file with the same type, size and date.
    fn find_moved(self, root: u32, old: &Node) -> Option<String> {
        if old.is_dir || old.size == 0 {
            return None;
        }
        fn walk<'a>(nodes: &'a [Node], old: &Node, out: &mut Vec<&'a str>) {
            for n in nodes {
                if n.is_dir {
                    walk(n.children.as_deref().unwrap_or_default(), old, out);
                } else if n.kind == old.kind && n.size == old.size && n.modified == old.modified {
                    out.push(&n.path);
                }
            }
        }
        self.trees.with_untracked(|t| {
            let mut out = Vec::new();
            walk(t.get(&root)?, old, &mut out);
            (out.len() == 1).then(|| out[0].to_string())
        })
    }

    // ============================================================== tabs & history

    /// Returns the keys of the restored tabs.
    pub fn restore_tabs(self) -> Vec<String> {
        // What this window knew about each tab, for those whose library is not read yet.
        let known: std::collections::HashMap<String, (String, bool)> = storage_get("openTabs")
            .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok())
            .unwrap_or_default()
            .iter()
            .filter_map(|t| {
                let k = key(t.get("root")?.as_u64()? as u32, t.get("path")?.as_str()?);
                Some((k, (t.get("kind")?.as_str()?.to_string(), t.get("isDir")?.as_bool()?)))
            })
            .collect();
        let cfg = self.config.get_untracked();
        let mut previews: std::collections::HashSet<String> =
            cfg.open_tabs.iter().filter(|t| t.preview).map(|t| key(t.root, &t.path)).collect();
        let raw: Vec<(u32, String)> = if !cfg.open_tabs.is_empty() {
            cfg.open_tabs.iter().map(|t| (t.root, t.path.clone())).collect()
        } else {
            storage_get("openTabs")
                .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok())
                .map(|v| {
                    v.iter()
                        .filter_map(|t| Some((t.get("root")?.as_u64()? as u32, t.get("path")?.as_str()?.to_string())))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut seen = std::collections::HashSet::new();
        let mut valid = Vec::new();
        for (root, path) in raw {
            if !seen.insert(key(root, &path)) {
                continue;
            }
            match self.node_info(root, &path) {
                Some(node) => valid.push(Target { root, path, kind: node.kind, is_dir: node.is_dir }),
                // Its library is not connected (SSH): keep the tab, it opens once the library does.
                None if cfg.roots.iter().any(|r| r.id == root) && !untrack(|| self.is_gone(root, &path)) => {
                    let (kind, is_dir) = known.get(&key(root, &path)).cloned().unwrap_or_default();
                    valid.push(Target { root, path, kind, is_dir })
                }
                None => {}
            }
        }
        previews.retain(|k| valid.iter().any(|t| key(t.root, &t.path) == *k));
        self.preview_tabs.set(previews);
        let keys = valid.iter().map(|t| key(t.root, &t.path)).collect();
        self.tabs.set(valid);
        keys
    }

    pub fn persist_tabs(self) {
        if crate::tauri::window_target().is_some() {
            return;
        }
        self.persist_timer.with_value(|t| {
            t.set(250, move || {
                // Single files are not saved: their ids only last while NoteDeck runs.
                let mut tabs = self.tabs.get_untracked();
                tabs.retain(|t| !self.is_loose(t.root));
                let full: Vec<_> = tabs
                    .iter()
                    .map(|t| json!({"root": t.root, "path": t.path, "kind": t.kind, "isDir": t.is_dir}))
                    .collect();
                storage_set("openTabs", &serde_json::to_string(&full).unwrap_or_default());
                let previews = self.preview_tabs.get_untracked();
                let refs: Vec<TabRef> = tabs
                    .iter()
                    .map(|t| TabRef { root: t.root, path: t.path.clone(), preview: previews.contains(&key(t.root, &t.path)) })
                    .collect();
                spawn(async move {
                    let _ = invoke_unit("set_settings", &json!({ "openTabs": refs })).await;
                });
            })
        });
    }

    /// The file to reopen at the next start (main window only).
    pub fn remember_last(self, root: u32, path: &str) {
        if crate::tauri::window_target().is_none() && !self.is_loose(root) {
            storage_set("last", &json!({"root": root, "path": path}).to_string());
        }
    }

    /// The tab being shown, also when its file is missing. Reactive.
    pub fn active_tab(self) -> Option<usize> {
        let t = match self.current.get() {
            Some(Current::Entry { root, path, .. }) => (root, path),
            Some(Current::Tag(_)) => return None,
            None => match (self.main.get(), self.missing.get()) {
                (MainView::Missing(_), Some((t, _))) => (t.root, t.path),
                _ => return None,
            },
        };
        self.tabs.with(|v| v.iter().position(|x| x.root == t.0 && x.path == t.1))
    }

    pub fn is_preview_tab(self, root: u32, path: &str) -> bool {
        self.preview_tabs.with(|p| p.contains(&key(root, path)))
    }

    /// Make a tab permanent, now or as soon as the entry opens.
    pub fn pin_tab(self, root: u32, path: &str) {
        let k = key(root, path);
        if self.tabs.with_untracked(|v| v.iter().any(|t| t.root == root && t.path == path)) {
            if self.preview_tabs.with_untracked(|p| p.contains(&k)) {
                self.preview_tabs.update(|p| {
                    p.remove(&k);
                });
                self.persist_tabs();
            }
        } else {
            self.pin_wish.set_value(Some(k));
        }
    }

    pub(crate) fn pin_current(self) {
        if let Some(t) = self.current_target() {
            self.pin_tab(t.root, &t.path);
        }
    }

    /// Give the entry a tab. A new one takes the place of the preview tab of its sort (file or
    /// folder); without one it goes right of the tab at `after`.
    fn ensure_tab(self, t: &Target, after: Option<usize>) {
        let k = key(t.root, &t.path);
        // A single file never gives its tab up to another: it could not be got back.
        let pin = self.is_loose(t.root) || self.pin_wish.with_value(|w| w.as_ref() == Some(&k));
        self.pin_wish.set_value(None);
        let mut previews = self.preview_tabs.get_untracked();
        self.tabs.update(|tabs| {
            if let Some(x) = tabs.iter_mut().find(|x| x.root == t.root && x.path == t.path) {
                *x = t.clone();
                if pin {
                    previews.remove(&k);
                }
                return;
            }
            let slot = tabs.iter().position(|x| x.is_dir == t.is_dir && previews.contains(&key(x.root, &x.path)));
            match slot.filter(|_| !pin) {
                Some(i) => {
                    previews.remove(&key(tabs[i].root, &tabs[i].path));
                    tabs[i] = t.clone();
                }
                None => tabs.insert(after.map_or(tabs.len(), |i| (i + 1).min(tabs.len())), t.clone()),
            }
            if !pin {
                previews.insert(k.clone());
            }
        });
        if previews != self.preview_tabs.get_untracked() {
            self.preview_tabs.set(previews);
        }
        self.persist_tabs();
    }

    /// Add a permanent tab without showing it (middle click on a row).
    pub fn open_in_background(self, t: Target) {
        if !self.tabs.with_untracked(|v| v.iter().any(|x| x.root == t.root && x.path == t.path)) {
            self.tabs.update(|v| v.push(t));
            self.persist_tabs();
        } else {
            self.pin_tab(t.root, &t.path);
        }
    }

    /// Show a tab, revealing its file in the tree.
    pub fn go_to_tab(self, idx: usize) {
        let Some(t) = self.tabs.with_untracked(|v| v.get(idx).cloned()) else { return };
        self.reveal_in_tree(t.root, &t.path);
        spawn(async move { self.open_entry(t.root, &t.path, None).await });
    }

    /// Remember closed tabs for Ctrl+Shift+T and drop their preview mark.
    pub fn tabs_closed(self, closed: Vec<(usize, Target)>) {
        self.preview_tabs.update(|p| {
            for (_, t) in &closed {
                p.remove(&key(t.root, &t.path));
            }
        });
        self.closed_tabs.update(|c| {
            c.extend(closed);
            let extra = c.len().saturating_sub(30);
            c.drain(..extra);
        });
        self.persist_tabs();
    }

    pub async fn reopen_closed_tab(self) {
        while let Some((idx, t)) = self.closed_tabs.try_update(|c| c.pop()).flatten() {
            let open = self.tabs.with_untracked(|v| v.iter().any(|x| x.root == t.root && x.path == t.path));
            if open || !untrack(|| self.has_entry(t.root, &t.path)) {
                continue;
            }
            self.tabs.update(|v| v.insert(idx.min(v.len()), t.clone()));
            self.persist_tabs();
            self.reveal_in_tree(t.root, &t.path);
            self.open_entry(t.root, &t.path, None).await;
            return;
        }
        toast("There is no closed tab to reopen", "info");
    }

    pub async fn close_tab(self, idx: usize) {
        let Some(t) = self.tabs.with_untracked(|v| v.get(idx).cloned()) else { return };
        let is_active = untrack(|| self.active_tab()) == Some(idx);
        if is_active && !self.confirm_leave().await {
            return;
        }
        // Tabs may have moved while the dialog was open.
        let Some(idx) = self.tabs.with_untracked(|v| v.iter().position(|x| x.root == t.root && x.path == t.path)) else { return };
        self.tabs.update(|v| {
            v.remove(idx);
        });
        let root = t.root;
        self.tabs_closed(vec![(idx, t)]);
        if is_active {
            self.show_tab_or_home(idx).await;
        }
        self.release_loose(vec![root]).await;
    }

    /// Show the tab now at `idx` (or the last one); Home when there is none.
    pub async fn show_tab_or_home(self, idx: usize) {
        let tabs = self.tabs.get_untracked();
        let Some(next) = tabs.get(idx).or(tabs.last()).cloned() else {
            self.show_home();
            return;
        };
        self.reveal_in_tree(next.root, &next.path);
        self.open_entry(next.root, &next.path, None).await;
    }

    pub fn cycle_tab(self, dir: i32) {
        let n = self.tabs.with_untracked(|t| t.len()) as i32;
        let next = match untrack(|| self.active_tab()) {
            Some(_) if n < 2 => return,
            Some(cur) => (cur as i32 + dir).rem_euclid(n),
            None if n == 0 => return,
            None if dir > 0 => 0,
            None => n - 1,
        };
        self.go_to_tab(next as usize);
    }

    pub fn push_history(self, entry: Hist) {
        if self.navigating.get_value() {
            return;
        }
        let idx = self.hist_idx.get_untracked();
        let hist = self.history.get_untracked();
        if idx >= 0 {
            if let Some(cur) = hist.get(idx as usize) {
                let same = match (cur, &entry) {
                    (Hist::Tag(a), Hist::Tag(b)) => a == b,
                    (Hist::Entry(a), Hist::Entry(b)) => a.root == b.root && a.path == b.path,
                    _ => false,
                };
                if same {
                    return;
                }
            }
        }
        self.history.update(|h| {
            h.truncate((idx + 1).max(0) as usize);
            h.push(entry);
            if h.len() > 100 {
                h.remove(0);
            }
        });
        self.hist_idx.set(self.history.with_untracked(|h| h.len() as i32 - 1));
    }

    /// Where Back (-1) or Forward (1) leads; entries that no longer exist are skipped. From a
    /// place outside the history (Home, the graph) Back returns to the last entry. Reactive.
    pub fn history_step(self, delta: i32) -> Option<i32> {
        let idx = self.hist_idx.get();
        let away = self.current.with(|c| c.is_none());
        let mut next = if away && delta < 0 { idx } else { idx + delta };
        self.history.with(|h| loop {
            match h.get(usize::try_from(next).ok()?)? {
                Hist::Entry(t) if self.is_gone(t.root, &t.path) => next += delta.signum(),
                _ => return Some(next),
            }
        })
    }

    pub async fn nav_history(self, delta: i32) {
        let Some(next) = untrack(|| self.history_step(delta)) else { return };
        let Some(target) = self.history.with_untracked(|h| h.get(next as usize).cloned()) else { return };
        let before = self.hist_idx.get_untracked();
        self.navigating.set_value(true);
        self.hist_idx.set(next);
        let arrived = match &target {
            Hist::Tag(t) => {
                self.open_tag(t).await;
                self.current.get_untracked() == Some(Current::Tag(t.clone()))
            }
            Hist::Entry(t) => {
                self.reveal_in_tree(t.root, &t.path);
                self.open_entry(t.root, &t.path, None).await;
                // A single file that had been closed comes back under a new id.
                match self.history.with_untracked(|h| h.get(next as usize).cloned()) {
                    Some(Hist::Entry(t)) => self.is_current(t.root, &t.path),
                    _ => false,
                }
            }
        };
        if !arrived {
            self.hist_idx.set(before); // cancelled in the "Unsaved changes" dialog
        }
        self.navigating.set_value(false);
    }

    // ============================================================== tree helpers

    pub fn reveal_in_tree(self, root: u32, path: &str) {
        self.collapsed_roots.update(|c| {
            c.remove(&root);
        });
        if !path.is_empty() {
            let parts: Vec<&str> = path.split('/').collect();
            self.expanded.update(|e| {
                for i in 1..parts.len() {
                    e.insert(key(root, &parts[..i].join("/")));
                }
            });
        }
        self.save_expanded();
    }

    pub fn toggle_folder(self, root: u32, path: &str) {
        if path.is_empty() {
            self.collapsed_roots.update(|c| {
                if !c.remove(&root) {
                    c.insert(root);
                }
            });
        } else {
            let k = key(root, path);
            self.expanded.update(|e| {
                if !e.remove(&k) {
                    e.insert(k);
                }
            });
        }
        self.save_expanded();
    }

    pub fn is_folder_open(self, root: u32, path: &str) -> bool {
        if path.is_empty() {
            !self.collapsed_roots.with_untracked(|c| c.contains(&root))
        } else {
            self.expanded.with_untracked(|e| e.contains(&key(root, path)))
        }
    }

    /// Rail button of a sidebar pane: switch to it, or hide the sidebar if it is already shown.
    pub fn show_pane(self, pane: &str) {
        if self.side_pane.get_untracked() == pane && !self.sidebar_collapsed.get_untracked() {
            self.toggle_sidebar();
            return;
        }
        self.set_pane(pane);
    }

    /// Show a sidebar pane, whatever is shown now.
    pub fn set_pane(self, pane: &str) {
        self.side_pane.set(pane.to_string());
        storage_set("ndSidePane", pane);
        if self.sidebar_collapsed.get_untracked() {
            self.toggle_sidebar();
        }
    }

    pub fn toggle_sidebar(self) {
        let on = !self.sidebar_collapsed.get_untracked();
        self.sidebar_collapsed.set(on);
        storage_set("sidebarCollapsed", if on { "1" } else { "0" });
    }

    // ============================================================== opening & switching

    pub async fn confirm_leave(self) -> bool {
        if !self.dirty.get_untracked() {
            return true;
        }
        if self.config.with_untracked(|c| c.autosave) && self.save_fn().await.is_some() {
            self.autosave_timer.with_value(|t| t.clear());
            // Again while there is text typed during the last (slow) save.
            for _ in 0..5 {
                if !self.save(true).await {
                    break;
                }
                if !self.dirty.get_untracked() {
                    return true;
                }
            }
        }
        let name = self.current.with_untracked(|c| match c {
            Some(Current::Entry { path, is_dir, .. }) => entry_display_name(path, *is_dir).to_string(),
            _ => String::new(),
        });
        let mut spec = ModalSpec::new("Unsaved changes");
        spec.message = format!("Save changes to <b>{}</b>?", esc(&name));
        spec.buttons = vec![
            Btn::cancel(),
            Btn { label: "Discard".into(), value: Some("discard".into()), danger: true, ..Default::default() },
            Btn::primary("Save", "save"),
        ];
        let Some(r) = modal(spec).await else { return false };
        if r.button == "save" && !self.save(false).await {
            return false;
        }
        if r.button == "discard" {
            self.draft_discard().await;
        }
        self.dirty.set(false);
        true
    }

    /// Reset per-viewer shell state (`destroyView`). The viewer component itself is unmounted
    /// by `Main` when `main` changes.
    pub fn destroy_view(self) {
        self.remember_view();
        self.tags_open.set(false);
        self.autosave_timer.with_value(|t| t.clear());
        self.conflict_seen.set_value(None);
        self.viewer.set_value(None);
        self.outline_items.set(Vec::new());
        self.close_find(true);
        self.close_outline();
        self.words.set(None);
    }

    pub async fn open_entry(self, root: u32, path: &str, edit: Option<bool>) {
        if crate::versions::restoring() {
            return; // the open editor is about to be reloaded
        }
        // A single file whose last tab was closed is asked for again first.
        let closed = self.loose.with_untracked(|l| l.get(&root).is_some_and(|f| f.closed));
        let reopened = if closed { self.reopen_loose(root).await } else { None };
        if closed && reopened.is_none() {
            // It is gone: no tab for it.
            self.tabs.update(|t| t.retain(|x| x.root != root));
            return;
        }
        let (root, path) = reopened.as_ref().map_or((root, path), |(r, p)| (*r, p.as_str()));
        // A newer call wins over one that is still waiting.
        let ask = new_ask();
        // Already open: clicking its row or tab again must not reload it.
        if self.is_current(root, path) && self.main.with_untracked(|m| matches!(m, MainView::File(_))) {
            let opening = js_sys::Date::now() - self.opened_ms.get_value() < 1000.0;
            if (opening || self.viewer.get_value().is_some()) && edit.is_none_or(|e| e == self.edit.get_untracked()) {
                if self.pin_wish.with_value(|w| w.as_ref() == Some(&key(root, path))) {
                    self.pin_wish.set_value(None);
                    self.pin_current();
                }
                return;
            }
        }
        if !self.confirm_leave().await || !still_wanted(ask) {
            return;
        }
        self.flush_notes_save().await;
        // Just after the start not every library has been read.
        self.need_tree(root).await;
        if self.node_info(root, path).is_some_and(|n| n.kind == "pptx") {
            self.ensure_libreoffice().await;
        }
        // What was open stayed editable meanwhile.
        if !still_wanted(ask) || (self.dirty.get_untracked() && !self.confirm_leave().await) || !still_wanted(ask) {
            return;
        }
        let Some(node) = self.node_info(root, path) else {
            let t = self.tabs.with_untracked(|v| v.iter().find(|x| x.root == root && x.path == path).cloned());
            self.show_missing(t.unwrap_or(Target { root, path: path.to_string(), kind: String::new(), is_dir: false }), None);
            return;
        };
        let after = untrack(|| self.active_tab());
        self.destroy_view();
        let cfg_edit = self.config.with_untracked(|c| c.default_editor_mode == "edit");
        // LaTeX opens as source + PDF side by side: the preview is what you work against.
        // Otherwise a file comes back the way it was left.
        let edit = edit.or_else(|| crate::viewstate::last_mode(root, path));
        let wants_edit = edit.unwrap_or(!node.is_dir && is_editable(&node.kind) && (cfg_edit || node.kind == "latex"));
        self.current.set(Some(Current::Entry { root, path: path.to_string(), kind: node.kind.clone(), is_dir: node.is_dir }));
        self.missing.set(None);
        self.opened_ms.set_value(js_sys::Date::now());
        self.saved_at.set(String::new());
        self.save_failed.set(false);
        self.edit.set(wants_edit && is_editable(&node.kind));
        self.modified.set_value(node.modified);
        self.set_dirty(false);
        self.meta.set(Meta::default());
        self.remember_last(root, path);
        let tgt = Target { root, path: path.to_string(), kind: node.kind.clone(), is_dir: node.is_dir };
        self.ensure_tab(&tgt, after);
        self.push_history(Hist::Entry(tgt));
        if node.is_dir {
            // Selecting a folder expands it in the tree (callers reveal its ancestors).
            self.folder_filter.set(String::new());
            self.viewer_class.set("viewer kind-folder".into());
            self.set_folder_status(root, path);
            self.main.set(MainView::Folder);
            self.restore_view(None);
            self.sync_notes_drawer().await;
            return;
        }
        self.load_meta(root, path);
        self.set_file_status();
        self.viewer_class.set(format!("viewer kind-{}", node.kind));
        let e = self.next_epoch();
        self.main.set(MainView::File(e));
        self.sync_notes_drawer().await;
        let p = path.to_string();
        spawn(async move {
            let _ = invoke_unit("touch_recent", &json!({"root": root, "path": p})).await;
            self.load_overview().await;
        });
    }

    pub fn set_file_status(self) {
        let Some(Current::Entry { root, path, kind, .. }) = self.current.get_untracked() else { return };
        let node = self.node_info(root, &path);
        let size = node.as_ref().map_or(0, |n| n.size);
        // The size of a single file is not known.
        let mut text = if self.is_loose(root) {
            kind_label(&kind).to_string()
        } else {
            format!("{} \u{b7} {}", kind_label(&kind), if size == 0 { "Empty".into() } else { fmt_size(size) })
        };
        if let Some(when) = node.as_ref().map(|n| n.modified).filter(|m| *m > 0).map(crate::util::fmt_when) {
            text.push_str(&format!(" \u{b7} Modified {when}"));
        }
        self.file_status.set_value(text.clone());
        self.status.set(text);
    }

    pub fn set_folder_status(self, root: u32, path: &str) {
        fn count(n: &[Node]) -> usize {
            n.iter().map(|x| if x.is_dir { x.children.as_deref().map_or(0, count) } else { 1 }).sum()
        }
        let summary = self.with_children(root, path, |kids| {
            kids.map(|kids| {
                let dirs = kids.iter().filter(|k| k.is_dir).count();
                folder_summary(dirs, kids.len() - dirs, count(kids))
            })
        });
        if let Some(summary) = summary {
            self.status.set(summary);
        }
    }

    pub fn load_meta(self, root: u32, path: &str) {
        let p = path.to_string();
        spawn(async move {
            let m = invoke::<_, Meta>("get_meta", &json!({"root": root, "path": p})).await.unwrap_or_default();
            if self.is_current(root, &p) {
                self.meta.set(m);
            }
        });
    }

    /// Bump the viewer epoch: the open file's viewer is unmounted and mounted again.
    pub fn rerender_view(self) {
        if matches!(self.current.get_untracked(), Some(Current::Entry { is_dir: false, .. })) {
            self.destroy_view();
            let e = self.next_epoch();
            self.main.set(MainView::File(e));
        }
    }

    pub fn update_title(self) {
        let d = self.dirty.get_untracked();
        let name = self.current.with_untracked(|c| match c {
            Some(Current::Entry { path, is_dir, .. }) if !path.is_empty() => format!("{} \u{2014} ", entry_display_name(path, *is_dir)),
            _ => String::new(),
        });
        crate::util::document().set_title(&format!("{}{}NoteDeck", if d { "\u{25cf} " } else { "" }, name));
    }

    pub fn set_dirty(self, d: bool) {
        if d {
            self.pin_current(); // an edited file keeps its tab
        }
        // Set only when it changes: else every key press runs everything that follows it.
        let changed = self.dirty.get_untracked() != d;
        if changed {
            self.dirty.set(d);
        }
        if changed || !d {
            self.update_title();
        }
        if d && self.config.with_untracked(|c| c.autosave) {
            self.autosave_timer.with_value(|t| {
                t.set(1500, move || {
                    if self.dirty.get_untracked() && !self.saving_now.get_value() {
                        spawn(async move {
                            self.save(true).await;
                        });
                    }
                })
            });
        }
    }

    pub async fn set_edit(self, on: bool) {
        let ok = match self.current.get_untracked() {
            Some(Current::Entry { is_dir: false, kind, .. }) => is_editable(&kind),
            _ => false,
        };
        if !ok || on == self.edit.get_untracked() {
            return;
        }
        if !on && !self.confirm_leave().await {
            return;
        }
        if on {
            self.pin_current();
        }
        crate::viewstate::keep_place();
        self.edit.set(on);
        self.set_dirty(false);
        self.set_file_status();
        self.rerender_view();
    }

    /// The open editor's save function. An editor takes text a moment before it has told the
    /// shell how to save it, so wait for that a little.
    async fn save_fn(self) -> Option<crate::viewers::SaveFn> {
        let at = self.current.get_untracked();
        for _ in 0..100 {
            if let Some(f) = self.viewer.get_value().and_then(|a| a.save) {
                return Some(f);
            }
            if !self.edit.get_untracked() || self.current.get_untracked() != at {
                return None;
            }
            crate::util::sleep(50).await;
        }
        None
    }

    /// True when nothing is left to save.
    pub async fn save(self, silent: bool) -> bool {
        if !self.dirty.get_untracked() {
            return true;
        }
        let Some(save_fn) = self.save_fn().await else {
            self.save_failed.set(true);
            toast("Not saved: the editor is not ready. Try again in a moment.", "error");
            return false;
        };
        // A running save may have started before the last keystrokes: wait, then save those too.
        while self.saving_now.get_value() {
            crate::util::sleep(30).await;
        }
        if !self.dirty.get_untracked() {
            return true;
        }
        self.autosave_timer.with_value(|t| t.clear());
        self.saving_now.set_value(true);
        let r = save_fn().await;
        if let Err(Some(version)) = r.as_ref().map_err(|e| e.strip_prefix(notedeck_types::CONFLICT_PREFIX)) {
            let put_off = silent && self.conflict_seen.with_value(|s| s.as_deref() == Some(version));
            let ok = !put_off && self.resolve_conflict(version.to_string()).await;
            self.saving_now.set_value(false);
            return ok;
        }
        self.saving_now.set_value(false);
        match r {
            Ok(false) => false,
            Ok(true) => {
                if !silent {
                    toast("Saved", "info");
                }
                if let Some(Current::Entry { root, path, .. }) = self.current.get_untracked() {
                    if let Some(n) = self.node_info(root, &path) {
                        self.modified.set_value(n.modified);
                    }
                }
                true
            }
            Err(e) => {
                self.save_failed.set(true);
                toast(format!("Save failed: {e}"), "error");
                false
            }
        }
    }

    /// A viewer reports that its text is on disk again.
    pub fn mark_saved(self) {
        if self.dirty.get_untracked() {
            self.saved_ms.set_value(js_sys::Date::now());
            self.saved_at.set(time_hm());
        }
        self.save_failed.set(false);
        self.set_dirty(false);
    }

    /// A missing file was found under another path: its tab shows that one from now on.
    pub fn follow_moved(self, root: u32, old: &str, new: &str) {
        self.tabs.update(|v| {
            v.retain(|t| !(t.root == root && t.path == new));
            if let Some(t) = v.iter_mut().find(|t| t.root == root && t.path == old) {
                t.path = new.to_string();
            }
        });
        self.reveal_in_tree(root, new);
        let new = new.to_string();
        spawn(async move { self.open_entry(root, &new, None).await });
    }

    /// Say that an entry is gone. Its tab stays until the user closes it.
    pub fn show_missing(self, t: Target, moved: Option<String>) {
        self.destroy_view();
        let name = entry_display_name(&t.path, t.is_dir).to_string();
        self.current.set(None);
        self.set_dirty(false);
        self.missing.set(Some((t, moved)));
        self.main.set(MainView::Missing(name));
        self.viewer_class.set("viewer".into());
        self.status.set(String::new());
        spawn(async move { self.sync_notes_drawer().await });
    }

    /// The knowledge graph (rail button, command palette).
    pub async fn open_graph(self) {
        self.open_page(MainView::Graph, "viewer kind-graph").await;
    }

    pub async fn open_tasks(self) {
        self.open_page(MainView::Tasks, "viewer kind-folder").await;
    }

    pub async fn open_calendar(self) {
        self.open_page(MainView::Calendar, "viewer kind-folder").await;
    }

    /// A page of its own, not about one file or folder.
    async fn open_page(self, page: MainView, class: &str) {
        let ask = new_ask();
        if !self.confirm_leave().await || !still_wanted(ask) {
            return;
        }
        self.flush_notes_save().await;
        self.destroy_view();
        self.current.set(None);
        self.set_dirty(false);
        self.viewer_class.set(class.into());
        self.status.set(String::new());
        self.main.set(page);
        self.sync_notes_drawer().await;
    }

    pub fn show_home(self) {
        new_ask();
        self.destroy_view();
        self.current.set(None);
        self.set_dirty(false);
        self.main.set(MainView::Home);
        // Closing the last tab: the next start shows Home too.
        if self.tabs.with_untracked(|t| t.is_empty()) && crate::tauri::window_target().is_none() {
            storage_set("last", "");
        }
        self.viewer_class.set("viewer".into());
        self.status.set(String::new());
        spawn(async move { self.sync_notes_drawer().await });
    }

    pub async fn open_tag(self, tag: &str) {
        let ask = new_ask();
        if !self.confirm_leave().await || !still_wanted(ask) {
            return;
        }
        self.flush_notes_save().await;
        self.destroy_view();
        self.current.set(Some(Current::Tag(tag.to_string())));
        self.folder_filter.set(String::new());
        self.set_dirty(false);
        self.push_history(Hist::Tag(tag.to_string()));
        self.viewer_class.set("viewer kind-folder".into());
        self.status.set(String::new());
        self.main.set(MainView::Tag(tag.to_string()));
        self.sync_notes_drawer().await;
    }

    pub fn is_file_open(self) -> bool {
        matches!(self.current.get_untracked(), Some(Current::Entry { is_dir: false, .. }))
    }

    /// Where drops, new files and copies go: the open folder / the open file's folder / the first
    /// open folder. None when no folder is open.
    pub fn drop_target(self) -> Option<(u32, String)> {
        match self.current.get_untracked() {
            Some(Current::Entry { root, path, is_dir, .. }) if !self.is_loose(root) => {
                Some((root, if is_dir { path } else { crate::util::parent_path(&path).to_string() }))
            }
            _ => self.config.with_untracked(|c| c.roots.first().map(|r| (r.id, String::new()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::folder_summary;

    #[test]
    fn folder_summaries() {
        assert_eq!(folder_summary(0, 0, 0), "Empty folder");
        assert_eq!(folder_summary(0, 1, 1), "1 file");
        assert_eq!(folder_summary(1, 2, 2), "1 folder \u{b7} 2 files");
        assert_eq!(folder_summary(2, 0, 9), "2 folders \u{b7} 9 files inside");
        assert_eq!(folder_summary(2, 3, 14), "2 folders \u{b7} 3 files \u{b7} 14 files with subfolders");
    }
}
