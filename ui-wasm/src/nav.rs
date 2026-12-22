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
    base_name, esc, fmt_size, kind_label, spawn, storage_get, storage_set, time_hm, timeout, toast,
};
use crate::viewers::EDITABLE;

thread_local! {
    /// SSH libraries whose password was already asked for this session.
    static ASKED_PASSWORD: std::cell::RefCell<std::collections::HashSet<u32>> = Default::default();
}

#[derive(Serialize)]
struct RootArg {
    root: u32,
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

impl Store {
    // ============================================================== loading

    pub async fn load_tree(self, root: u32) {
        let nodes = match invoke::<_, Vec<Node>>("list_tree", &RootArg { root }).await {
            Ok(n) => n,
            Err(e) => {
                // An SSH library that refused the login: ask for the password, once per session.
                let remote = self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root && r.path.starts_with("ssh://")));
                if remote && e.contains("Permission denied") && ASKED_PASSWORD.with(|s| s.borrow_mut().insert(root)) {
                    leptos::task::spawn_local(self.ask_ssh_password(root, Some(e)));
                } else if remote {
                    self.status.set(e);
                }
                Vec::new()
            }
        };
        self.trees.update(|t| {
            t.insert(root, nodes);
        });
    }

    pub async fn load_overview(self) {
        if let Ok(o) = invoke::<_, Overview>("overview", &NoArgs {}).await {
            self.overview.set(o);
        }
    }

    /// Config, every library tree and the overview (`refreshAll`).
    pub async fn refresh_all(self) {
        match invoke::<_, Config>("get_config", &NoArgs {}).await {
            Ok(cfg) => {
                let ids: Vec<u32> = cfg.roots.iter().map(|r| r.id).collect();
                self.config.set(cfg);
                // Drop trees of libraries that no longer exist.
                self.trees.update(|t| t.retain(|id, _| ids.contains(id)));
                for id in ids {
                    self.load_tree(id).await;
                }
            }
            Err(e) => self.status.set(format!("Cannot load settings: {e}")),
        }
        self.load_overview().await;
    }

    /// Startup (`init` in app.js).
    pub async fn init(self) {
        if let Ok(b) = invoke::<_, bool>("has_libreoffice", &NoArgs {}).await {
            self.has_libreoffice.set(b);
        }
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
        self.refresh_all().await;
        self.bind_events().await;
        self.listen_daily().await;
        // A window made for one tab shows just that; the saved tabs belong to the main window.
        if let Some(t) = crate::tauri::window_target() {
            self.reveal_in_tree(t.root, &t.path);
            self.open_entry(t.root, &t.path, None).await;
            return;
        }
        self.restore_tabs();
        if let Ok(Some(msg)) = invoke::<_, Option<String>>("startup_notice", &NoArgs {}).await {
            let mut spec = ModalSpec::new("Settings problem");
            spec.message = esc(&msg).replace('\n', "<br>");
            spec.buttons = vec![Btn::primary("OK", "ok")];
            modal(spec).await;
        }
        self.recover_drafts().await;

        let last: Option<(u32, String)> = storage_get("last")
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| Some((v.get("root")?.as_u64()? as u32, v.get("path")?.as_str()?.to_string())));
        if let Some((root, path)) = last.filter(|(r, p)| self.find_node(*r, p).is_some()) {
            self.open_entry(root, &path, None).await;
        } else if let Some(t) = self.tabs.get_untracked().first().cloned() {
            self.open_entry(t.root, &t.path, None).await;
        } else {
            self.show_home();
        }
    }

    pub fn apply_chrome_vars(self) {
        let cfg = self.config.get_untracked();
        crate::util::set_root_var("--sidebar-w", &format!("{}px", cfg.sidebar_width));
        crate::util::set_root_var("--editor-font", &format!("{}px", cfg.font_size));
        crate::util::set_root_var("--notes-w", &format!("{}px", self.notes_width.get_untracked()));
    }

    async fn bind_events(self) {
        let _ = crate::tauri::listen("library-changed", move |p: JsValue| {
            if let Some(root) = p.as_f64() {
                self.index_rev.update(|r| *r += 1);
                self.on_library_changed(root as u32);
            }
        })
        .await;
        let _ = crate::tauri::listen("index-done", move |_| {
            self.index_rev.update(|r| *r += 1);
            if self.search_open.get_untracked() {
                self.run_search();
            }
        })
        .await;
        self.bind_os_drop().await;
    }

    pub fn on_library_changed(self, root: u32) {
        if let Some(h) = self.reload_timers.with_value(|m| m.get(&root).copied()) {
            h.clear();
        }
        let h = timeout(350, move || {
            spawn(async move {
                let before = self.current_target().filter(|t| t.root == root).and_then(|t| self.find_node(root, &t.path));
                self.load_tree(root).await;
                self.load_overview().await;
                // A missing file came back (undone, or saved by delete-and-replace): show it again.
                if let Some((t, _)) = self.missing.get_untracked() {
                    if t.root == root && self.main.with_untracked(|m| matches!(m, MainView::Missing(_))) {
                        if self.find_node(root, &t.path).is_some() {
                            self.open_entry(root, &t.path, None).await;
                        }
                        return;
                    }
                }
                let Some(cur) = self.current_target() else { return };
                if cur.root != root {
                    return;
                }
                let Some(node) = self.find_node(root, &cur.path) else {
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
                let live = editing && self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root && r.path.starts_with("ssh://")));
                if !self.dirty.get_untracked() {
                    self.modified.set_value(node.modified);
                    if !ours && !live {
                        self.rerender_view(); // changed outside the app
                        if editing {
                            toast(format!("\u{201c}{}\u{201d} changed on disk and was reloaded", base_name(&cur.path)), "info");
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

    pub fn restore_tabs(self) {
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
            match self.find_node(root, &path) {
                Some(node) => valid.push(Target { root, path, kind: node.kind, is_dir: node.is_dir }),
                // Its library is not connected (SSH): keep the tab, it opens once the library does.
                None if cfg.roots.iter().any(|r| r.id == root) && !self.is_gone(root, &path) => {
                    valid.push(Target { root, path, kind: String::new(), is_dir: false })
                }
                None => {}
            }
        }
        previews.retain(|k| valid.iter().any(|t| key(t.root, &t.path) == *k));
        self.preview_tabs.set(previews);
        self.tabs.set(valid);
    }

    pub fn persist_tabs(self) {
        if crate::tauri::window_target().is_some() {
            return;
        }
        self.persist_timer.with_value(|t| {
            t.set(250, move || {
                let tabs = self.tabs.get_untracked();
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
        if crate::tauri::window_target().is_none() {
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

    fn pin_current(self) {
        if let Some(t) = self.current_target() {
            self.pin_tab(t.root, &t.path);
        }
    }

    /// Give the entry a tab. A new one takes the place of the preview tab of its sort (file or
    /// folder); without one it goes right of the tab at `after`.
    fn ensure_tab(self, t: &Target, after: Option<usize>) {
        let k = key(t.root, &t.path);
        let pin = self.pin_wish.with_value(|w| w.as_ref() == Some(&k));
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
        self.tabs_closed(vec![(idx, t)]);
        if is_active {
            self.show_tab_or_home(idx).await;
        }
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
                self.is_current(t.root, &t.path)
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
            Some(Current::Entry { path, .. }) => base_name(path).to_string(),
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
        if !self.confirm_leave().await {
            return;
        }
        self.flush_notes_save().await;
        let Some(node) = self.find_node(root, path) else {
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
        let node = self.find_node(root, &path);
        let size = node.as_ref().map_or(0, |n| n.size);
        let mut text = format!("{} \u{b7} {}", kind_label(&kind), if size == 0 { "Empty".into() } else { fmt_size(size) });
        if let Some(when) = node.as_ref().map(|n| n.modified).filter(|m| *m > 0).map(crate::util::fmt_when) {
            text.push_str(&format!(" \u{b7} Modified {when}"));
        }
        self.file_status.set_value(text.clone());
        self.status.set(text);
    }

    pub fn set_folder_status(self, root: u32, path: &str) {
        if let Some(node) = self.find_node(root, path) {
            let kids = node.children.unwrap_or_default();
            fn count(n: &[Node]) -> usize {
                n.iter().map(|x| if x.is_dir { x.children.as_deref().map_or(0, count) } else { 1 }).sum()
            }
            let dirs = kids.iter().filter(|k| k.is_dir).count();
            self.status.set(folder_summary(dirs, kids.len() - dirs, count(&kids)));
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
            Some(Current::Entry { path, .. }) if !path.is_empty() => format!("{} \u{2014} ", base_name(path)),
            _ => String::new(),
        });
        crate::util::document().set_title(&format!("{}{}NoteDeck", if d { "\u{25cf} " } else { "" }, name));
    }

    pub fn set_dirty(self, d: bool) {
        if d {
            self.pin_current(); // an edited file keeps its tab
        }
        self.dirty.set(d);
        self.update_title();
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
                    if let Some(n) = self.find_node(root, &path) {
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
        let name = base_name(&t.path).to_string();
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
        if !self.confirm_leave().await {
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
        if !self.confirm_leave().await {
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

    /// Where drops, Ctrl+N and imports go: the open folder / the open file's folder / the first library.
    pub fn drop_target(self) -> Option<(u32, String)> {
        match self.current.get_untracked() {
            Some(Current::Entry { root, path, is_dir, .. }) => {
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
