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
    base_name, esc, fmt_date, fmt_size, kind_label, spawn, storage_get, storage_set, time_hm, timeout, toast,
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
                self.on_library_changed(root as u32);
            }
        })
        .await;
        let _ = crate::tauri::listen("index-done", move |_| {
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
                self.load_tree(root).await;
                self.load_overview().await;
                let Some(Current::Entry { root: cr, path, is_dir, .. }) = self.current.get_untracked() else { return };
                if cr != root {
                    return;
                }
                let node = self.find_node(root, &path);
                if node.is_none() && !path.is_empty() {
                    if !self.dirty.get_untracked() {
                        self.show_missing();
                    }
                    return;
                }
                if self.viewer.get_value().is_some_and(|v| v.disk.is_some()) {
                    if let Some(n) = node {
                        self.modified.set_value(n.modified);
                    }
                    self.load_outside_change().await;
                } else if !is_dir && !self.edit.get_untracked() && !self.dirty.get_untracked() {
                    if let Some(n) = node {
                        if n.modified != self.modified.get_value() {
                            self.modified.set_value(n.modified);
                            self.rerender_view(); // changed outside the app
                        }
                    }
                }
            });
        });
        if let Some(h) = h {
            self.reload_timers.update_value(|m| {
                m.insert(root, h);
            });
        }
    }

    // ============================================================== tabs & history

    pub fn restore_tabs(self) {
        let cfg = self.config.get_untracked();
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
            let Some(node) = self.find_node(root, &path) else { continue };
            valid.push(Target { root, path, kind: node.kind, is_dir: node.is_dir });
        }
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
                let refs: Vec<TabRef> = tabs.iter().map(|t| TabRef { root: t.root, path: t.path.clone() }).collect();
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

    pub fn ensure_tab(self, root: u32, path: &str, kind: &str, is_dir: bool) {
        self.tabs.update(|tabs| {
            if let Some(t) = tabs.iter_mut().find(|t| t.root == root && t.path == path) {
                t.kind = kind.to_string();
                t.is_dir = is_dir;
            } else {
                tabs.push(Target { root, path: path.to_string(), kind: kind.to_string(), is_dir });
            }
        });
        self.persist_tabs();
    }

    pub async fn close_tab(self, idx: usize) {
        let Some(t) = self.tabs.get_untracked().get(idx).cloned() else { return };
        let is_active = self.is_current(t.root, &t.path);
        if is_active && !self.confirm_leave().await {
            return;
        }
        self.tabs.update(|v| {
            if idx < v.len() {
                v.remove(idx);
            }
        });
        self.persist_tabs();
        if !is_active {
            return;
        }
        let tabs = self.tabs.get_untracked();
        if tabs.is_empty() {
            self.show_home();
            return;
        }
        let next = tabs[idx.min(tabs.len() - 1)].clone();
        self.reveal_in_tree(next.root, &next.path);
        self.open_entry(next.root, &next.path, None).await;
    }

    pub fn cycle_tab(self, dir: i32) {
        let tabs = self.tabs.get_untracked();
        if tabs.len() < 2 {
            return;
        }
        let cur = tabs.iter().position(|t| self.is_current(t.root, &t.path)).map(|i| i as i32).unwrap_or(0);
        let n = tabs.len() as i32;
        let next = ((cur.max(0) + dir + n) % n) as usize;
        let t = tabs[next].clone();
        self.reveal_in_tree(t.root, &t.path);
        spawn(async move { self.open_entry(t.root, &t.path, None).await });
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

    pub async fn nav_history(self, delta: i32) {
        let next = self.hist_idx.get_untracked() + delta;
        let hist = self.history.get_untracked();
        if next < 0 || next as usize >= hist.len() {
            return;
        }
        let target = hist[next as usize].clone();
        self.navigating.set_value(true);
        self.hist_idx.set(next);
        match target {
            Hist::Tag(t) => self.open_tag(&t).await,
            Hist::Entry(t) => {
                self.reveal_in_tree(t.root, &t.path);
                self.open_entry(t.root, &t.path, None).await;
            }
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
        let has_save = self.viewer.get_value().is_some_and(|a| a.save.is_some());
        if self.config.with_untracked(|c| c.autosave) && has_save {
            self.autosave_timer.with_value(|t| t.clear());
            if self.save(true).await {
                return true;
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
        self.dirty.set(false);
        true
    }

    /// Reset per-viewer shell state (`destroyView`). The viewer component itself is unmounted
    /// by `Main` when `main` changes.
    pub fn destroy_view(self) {
        self.autosave_timer.with_value(|t| t.clear());
        self.conflict_seen.set_value(None);
        self.viewer.set_value(None);
        self.outline_items.set(Vec::new());
        self.close_find(true);
        self.close_outline();
        self.words.set(None);
    }

    pub async fn open_entry(self, root: u32, path: &str, edit: Option<bool>) {
        if !self.confirm_leave().await {
            return;
        }
        self.flush_notes_save().await;
        let Some(node) = self.find_node(root, path) else {
            self.show_home();
            return;
        };
        self.destroy_view();
        let cfg_edit = self.config.with_untracked(|c| c.default_editor_mode == "edit");
        // LaTeX opens as source + PDF side by side: the preview is what you work against.
        let wants_edit = edit.unwrap_or(!node.is_dir && is_editable(&node.kind) && (cfg_edit || node.kind == "latex"));
        self.current.set(Some(Current::Entry { root, path: path.to_string(), kind: node.kind.clone(), is_dir: node.is_dir }));
        self.edit.set(wants_edit && is_editable(&node.kind));
        self.modified.set_value(node.modified);
        self.set_dirty(false);
        self.meta.set(Meta::default());
        self.remember_last(root, path);
        self.ensure_tab(root, path, &node.kind, node.is_dir);
        let tgt = Target { root, path: path.to_string(), kind: node.kind.clone(), is_dir: node.is_dir };
        self.push_history(Hist::Entry(tgt));
        if node.is_dir {
            // Selecting a folder expands it in the tree (callers reveal its ancestors).
            self.folder_filter.set(String::new());
            self.viewer_class.set("viewer kind-folder".into());
            self.set_folder_status(root, path);
            self.main.set(MainView::Folder);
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
        self.status.set(format!(
            "{} \u{b7} {} \u{b7} modified {}",
            kind_label(&kind),
            fmt_size(node.as_ref().map_or(0, |n| n.size)),
            fmt_date(node.as_ref().map_or(0, |n| n.modified)),
        ));
    }

    pub fn set_folder_status(self, root: u32, path: &str) {
        if let Some(node) = self.find_node(root, path) {
            let kids = node.children.unwrap_or_default();
            fn count(n: &[Node]) -> usize {
                n.iter().map(|x| if x.is_dir { x.children.as_deref().map_or(0, count) } else { 1 }).sum()
            }
            self.status.set(format!("{} folders \u{b7} {} files in total", kids.iter().filter(|k| k.is_dir).count(), count(&kids)));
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
        self.dirty.set(d);
        self.update_title();
        let has_save = self.viewer.get_value().is_some_and(|a| a.save.is_some());
        if d && self.config.with_untracked(|c| c.autosave) && has_save {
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
        self.edit.set(on);
        self.set_dirty(false);
        self.set_file_status();
        self.rerender_view();
    }

    pub async fn save(self, silent: bool) -> bool {
        let Some(save_fn) = self.viewer.get_value().and_then(|a| a.save) else { return true };
        // Wait for a save in progress: it may still fail, and leaving now would lose the text.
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
                } else {
                    self.set_saved_hint();
                }
                if let Some(Current::Entry { root, path, .. }) = self.current.get_untracked() {
                    if let Some(n) = self.find_node(root, &path) {
                        self.modified.set_value(n.modified);
                    }
                }
                true
            }
            Err(e) => {
                toast(format!("Save failed: {e}"), "error");
                false
            }
        }
    }

    pub fn set_saved_hint(self) {
        let text = format!("Saved {}", time_hm());
        self.saved_hint.set(text.clone());
        timeout(2800, move || {
            if self.saved_hint.get_untracked() == text {
                self.saved_hint.set(String::new());
            }
        });
    }

    pub fn show_missing(self) {
        self.destroy_view();
        let name = self.current.with_untracked(|c| match c {
            Some(Current::Entry { path, .. }) => base_name(path).to_string(),
            _ => String::new(),
        });
        self.main.set(MainView::Missing(name));
        self.viewer_class.set("viewer".into());
        self.current.set(None);
        self.status.set(String::new());
        spawn(async move { self.sync_notes_drawer().await });
    }

    pub fn show_home(self) {
        self.destroy_view();
        self.current.set(None);
        self.set_dirty(false);
        self.main.set(MainView::Home);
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
