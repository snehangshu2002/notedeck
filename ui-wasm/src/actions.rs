//! Organize actions (port of the last third of `ui/app.js`): context menus for entries,
//! libraries, new note/folder, import, rename, move, trash.

use leptos::prelude::*;
use notedeck_types::Root;
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::dialogs::{confirm_box, modal, prompt_text, Btn, CtxItem, Field, ModalSpec};
use crate::state::{key, Current, Hist, Store, Target};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{base_name, parent_path, spawn, storage_get, storage_set, toast, toast_err};
use crate::viewers::EDITABLE;

fn same_target(cur: &Option<Current>, t: &Target) -> bool {
    matches!(cur, Some(Current::Entry { root, path, .. }) if *root == t.root && *path == t.path)
}

impl Store {
    // ============================================================== context menu

    pub fn entry_menu(self, x: f64, y: f64, t: Target, from_toolbar: bool) {
        let mut items: Vec<CtxItem> = Vec::new();
        let is_root = t.path.is_empty();
        if !from_toolbar {
            let tt = t.clone();
            items.push(CtxItem::new("Open", if t.is_dir { "folderOpen" } else { "eye" }, move || {
                self.reveal_in_tree(tt.root, &tt.path);
                let tt = tt.clone();
                spawn(async move { self.open_entry(tt.root, &tt.path, None).await });
            }));
        }
        if !t.is_dir && EDITABLE.contains(&t.kind.as_str()) {
            let tt = t.clone();
            items.push(
                CtxItem::new("Edit", "edit", move || {
                    let tt = tt.clone();
                    spawn(async move { self.open_entry(tt.root, &tt.path, Some(true)).await });
                })
                .hint("Ctrl+E"),
            );
        }
        if !t.is_dir {
            let tt = t.clone();
            items.push(
                CtxItem::new("Companion note", "note", move || {
                    let tt = tt.clone();
                    spawn(async move {
                        if !same_target(&self.current.get_untracked(), &tt) {
                            self.open_entry(tt.root, &tt.path, None).await;
                        }
                        self.toggle_notes(Some(true));
                    });
                })
                .hint("Alt+N"),
            );
        }
        if t.is_dir {
            items.push(CtxItem::sep());
            let (r, p) = (t.root, t.path.clone());
            items.push(CtxItem::new("New note\u{2026}", "plus", move || {
                let p = p.clone();
                spawn(async move { self.new_note(r, &p).await });
            }).hint("Ctrl+N"));
            let p = t.path.clone();
            items.push(CtxItem::new("New folder\u{2026}", "folder", move || {
                let p = p.clone();
                spawn(async move { self.new_folder(r, &p).await });
            }));
            let p = t.path.clone();
            items.push(CtxItem::new("Import files\u{2026}", "import", move || {
                let p = p.clone();
                spawn(async move { self.import_dialog(r, &p).await });
            }));
        }
        items.push(CtxItem::sep());
        let (r, p) = (t.root, t.path.clone());
        if !t.is_dir {
            let p = p.clone();
            items.push(CtxItem::new("Open with default app", "external", move || {
                let p = p.clone();
                spawn(async move {
                    if let Err(e) = invoke_unit("open_external", &json!({"root": r, "path": p})).await {
                        toast_err(e);
                    }
                });
            }));
        }
        {
            let p = p.clone();
            items.push(CtxItem::new("Show in file manager", "folderOpen", move || {
                let p = p.clone();
                spawn(async move {
                    if let Err(e) = invoke_unit("reveal", &json!({"root": r, "path": p})).await {
                        toast_err(e);
                    }
                });
            }));
        }
        if !is_root {
            {
                let p = p.clone();
                items.push(CtxItem::new("Toggle favorite", "star", move || {
                    let p = p.clone();
                    spawn(async move {
                        if let Ok(on) = invoke::<_, bool>("toggle_favorite", &json!({"root": r, "path": p})).await {
                            toast(if on { "Added to favorites" } else { "Removed from favorites" }, "info");
                            self.load_overview().await;
                            if self.is_current(r, &p) {
                                self.meta.update(|m| m.favorite = on);
                            }
                        }
                    });
                }));
            }
            items.push(CtxItem::sep());
            {
                let p = p.clone();
                items.push(CtxItem::new("Rename\u{2026}", "edit", move || {
                    let p = p.clone();
                    spawn(async move { self.rename_entry(r, &p).await });
                }).hint("F2"));
            }
            let is_dir = t.is_dir;
            items.push(CtxItem::new("Move to trash", "trash", move || {
                let p = p.clone();
                spawn(async move { self.trash_entry(r, &p, is_dir).await });
            }).danger());
        } else {
            items.push(CtxItem::sep());
            let is_remote = self.config.with_untracked(|c| c.roots.iter().any(|x| x.id == r && x.path.starts_with("ssh://")));
            if is_remote {
                items.push(CtxItem::new("Enter SSH password\u{2026}", "server", move || {
                    spawn(async move { self.ask_ssh_password(r, None).await });
                }));
            }
            items.push(CtxItem::new("Rename library\u{2026}", "edit", move || {
                spawn(async move {
                    let Some(n) = prompt_text("Rename library", "Display name", &self.root_name(r)).await else { return };
                    if n.is_empty() {
                        return;
                    }
                    if let Err(e) = invoke_unit("rename_root", &json!({"id": r, "name": n})).await {
                        toast_err(e);
                        return;
                    }
                    self.refresh_all().await;
                });
            }));
            items.push(CtxItem::new("Rebuild search index", "refresh", move || {
                spawn(async move {
                    let _ = invoke_unit("reindex", &json!({"root": r})).await;
                    toast("Re-indexing in the background\u{2026}", "info");
                });
            }));
            items.push(CtxItem::new("Remove from NoteDeck", "x", move || {
                spawn(async move { self.remove_root(r).await });
            }).danger());
        }
        crate::util::context_menu(x, y, items);
    }

    // ============================================================== libraries

    pub async fn add_root(self) {
        let Ok(Some(path)) = invoke::<_, Option<String>>("pick_folder", &crate::tauri::NoArgs {}).await else { return };
        match invoke::<_, Root>("add_root", &json!({"path": path})).await {
            Ok(r) => {
                self.refresh_all().await;
                toast(format!("Added library \u{201c}{}\u{201d} \u{2014} indexing in the background", r.name), "info");
                self.open_entry(r.id, "", None).await;
            }
            Err(e) => toast_err(e),
        }
    }

    /// Show the "Remote (SSH)" panel, ready to type a destination.
    pub fn show_ssh_panel(self) {
        self.set_pane("ssh");
        // After the panel has been unhidden.
        crate::util::timeout(0, || {
            if let Some(i) = crate::util::by_id("ssh-location").and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = i.focus();
            }
        });
    }

    /// Connect to `loc` (a folder, or a file whose folder becomes the library), remember it
    /// among the recent destinations and open it.
    pub async fn connect_remote(self, loc: String, password: Option<String>) -> Result<(), String> {
        let mut file = None;
        let mut res = invoke::<_, Root>("add_remote_root", &json!({"spec": loc, "password": password})).await;
        if matches!(&res, Err(e) if e.contains("is not a folder")) {
            // A file: open its folder as the library, then the file.
            if let Some((dir, name)) = loc.trim_end_matches('/').rsplit_once('/') {
                let dir = if dir.ends_with(':') || dir.ends_with("//") || dir.is_empty() { format!("{dir}/") } else { dir.to_string() };
                file = Some(name.to_string());
                res = invoke::<_, Root>("add_remote_root", &json!({"spec": dir, "password": password})).await;
            }
        }
        let r = res.map_err(|e| e.to_string())?;
        self.remember_ssh(&loc, password.is_some());
        self.refresh_all().await;
        self.set_pane("files");
        match file {
            Some(f) => {
                self.reveal_in_tree(r.id, &f);
                self.open_entry(r.id, &f, None).await;
            }
            None => {
                toast(format!("Opened \u{201c}{}\u{201d}", r.name), "info");
                self.open_entry(r.id, "", None).await;
            }
        }
        Ok(())
    }

    fn remember_ssh(self, spec: &str, password: bool) {
        self.ssh_recent.update(|list| {
            list.retain(|r| r.spec != spec);
            list.insert(0, SshRecent { spec: spec.to_string(), password });
            list.truncate(SSH_RECENTS);
        });
        self.save_ssh_recents();
    }

    pub fn forget_ssh(self, spec: &str) {
        self.ssh_recent.update(|list| list.retain(|r| r.spec != spec));
        self.save_ssh_recents();
    }

    fn save_ssh_recents(self) {
        if let Ok(s) = self.ssh_recent.with_untracked(|l| serde_json::to_string(l)) {
            storage_set("ndSshRecent", &s);
        }
    }

    /// Ask for the SSH password of library `root` and connect with it.
    pub async fn ask_ssh_password(self, root: u32, why: Option<String>) {
        let name = self.root_name(root);
        let mut spec = ModalSpec::new(&format!("SSH password for \u{201c}{name}\u{201d}"));
        spec.message = match why {
            Some(w) => format!("{}<br><br>The password is kept only until NoteDeck quits.", crate::util::esc(&w)),
            None => "The password is kept only until NoteDeck quits.".into(),
        };
        spec.fields = vec![Field::password("password", "Password")];
        spec.buttons = vec![Btn::cancel(), Btn::primary("Connect", "ok")];
        let Some(res) = modal(spec).await else { return };
        let password = res.text("password");
        if password.is_empty() {
            return;
        }
        match invoke_unit("remote_set_password", &json!({"root": root, "password": password})).await {
            Ok(()) => {
                toast(format!("Connected to \u{201c}{name}\u{201d}"), "info");
                self.load_tree(root).await;
            }
            Err(e) => toast_err(e),
        }
    }

    pub async fn open_file(self) {
        let Ok(Some(path)) = invoke::<_, Option<String>>("pick_file", &crate::tauri::NoArgs {}).await else { return };
        match invoke::<_, (Root, String)>("open_file_path", &json!({"path": path})).await {
            Ok((r, rel_path)) => {
                self.refresh_all().await;
                self.reveal_in_tree(r.id, &rel_path);
                self.open_entry(r.id, &rel_path, None).await;
            }
            Err(e) => toast_err(e),
        }
    }

    pub async fn remove_root(self, id: u32) {
        let name = self.root_name(id);
        let ssh = self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == id && r.path.starts_with("ssh://")));
        let mut spec = ModalSpec::new("Remove library?");
        spec.message = format!("\u{201c}{}\u{201d} will be removed from NoteDeck. ", crate::util::esc(&name));
        spec.buttons = vec![Btn::cancel(), Btn::primary("Remove", "keep")];
        if ssh {
            // These notes exist only on this computer, so deleting them is a separate choice.
            spec.message += "The files stay on the server. Your tags, companion notes and highlights for them are kept on \
                this computer, and are back when you open the same address again.";
            spec.fields = vec![Field::checkbox("forget", "Also move those tags, notes and highlights to the system trash", false)];
        } else {
            spec.message += "Your files stay on disk untouched.";
        }
        let Some(choice) = modal(spec).await else { return };
        // The open file belongs to the library: save it before the library is gone.
        if matches!(self.current.get_untracked(), Some(Current::Entry { root, .. }) if root == id) && !self.confirm_leave().await {
            return;
        }
        self.flush_notes_save().await;
        if let Err(e) = invoke_unit("remove_root", &json!({"id": id, "forget": choice.flag("forget")})).await {
            toast_err(e);
            self.refresh_all().await;
            return;
        }
        self.trees.update(|t| {
            t.remove(&id);
        });
        self.tabs.update(|t| t.retain(|x| x.root != id));
        self.history.update(|h| h.retain(|x| match x {
            Hist::Tag(_) => true,
            Hist::Entry(t) => t.root != id,
        }));
        let len = self.history.with_untracked(|h| h.len() as i32);
        self.hist_idx.update(|i| *i = (*i).min(len - 1));
        self.persist_tabs();
        if matches!(self.current.get_untracked(), Some(Current::Entry { root, .. }) if root == id) {
            self.current.set(None);
        }
        self.refresh_all().await;
        self.show_home();
    }

    // ============================================================== create / import

    pub async fn new_note(self, root: u32, parent: &str) {
        let mut spec = ModalSpec::new("New note");
        let kinds = [
            ("md", "Markdown (.md)"),
            ("html", "HTML page (.html)"),
            ("txt", "Plain text (.txt)"),
            ("tex", "LaTeX \u{2014} article (.tex)"),
            ("tex-notes", "LaTeX \u{2014} lecture notes with theorems (.tex)"),
            ("tex-beamer", "LaTeX \u{2014} Beamer slides (.tex)"),
            ("tex-letter", "LaTeX \u{2014} letter (.tex)"),
            ("ipynb", "Jupyter notebook (.ipynb)"),
        ];
        spec.fields = vec![
            Field::text("name", "Name", "Untitled"),
            Field::select(
                "kind",
                "Type",
                &storage_get("noteKind").unwrap_or_else(|| "md".into()),
                kinds.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect(),
            ),
        ];
        spec.buttons = vec![Btn::cancel(), Btn::primary("Create", "ok")];
        let Some(r) = modal(spec).await else { return };
        let name = r.text("name");
        if name.trim().is_empty() {
            return;
        }
        storage_set("noteKind", &r.text("kind"));
        match invoke::<_, String>("create_note", &json!({"root": root, "parent": parent, "name": name, "kind": r.text("kind")})).await {
            Ok(path) => {
                self.load_tree(root).await;
                self.reveal_in_tree(root, &path);
                self.open_entry(root, &path, Some(true)).await;
            }
            Err(e) => toast_err(e),
        }
    }

    pub async fn new_folder(self, root: u32, parent: &str) {
        let Some(name) = prompt_text("New folder", "Folder name", "New folder").await else { return };
        if name.is_empty() {
            return;
        }
        match invoke::<_, String>("create_folder", &json!({"root": root, "parent": parent, "name": name})).await {
            Ok(path) => {
                self.load_tree(root).await;
                self.reveal_in_tree(root, &format!("{path}/x"));
            }
            Err(e) => toast_err(e),
        }
    }

    pub async fn import_dialog(self, root: u32, dir: &str) {
        let files = invoke::<_, Vec<String>>("pick_files", &crate::tauri::NoArgs {}).await.unwrap_or_default();
        if !files.is_empty() {
            self.import_paths(root, dir, files).await;
        }
    }

    pub async fn import_paths(self, root: u32, dir: &str, paths: Vec<String>) {
        match invoke::<_, Vec<String>>("import_files", &json!({"root": root, "destDir": dir, "files": paths, "mode": "copy"})).await {
            Ok(added) => {
                self.load_tree(root).await;
                self.reveal_in_tree(root, &if dir.is_empty() { String::new() } else { format!("{dir}/x") });
                let n = added.len();
                let into = if dir.is_empty() { self.root_name(root) } else { dir.to_string() };
                toast(format!("Imported {n} item{} into {into}", if n == 1 { "" } else { "s" }), "info");
            }
            Err(e) => toast_err(e),
        }
    }

    // ============================================================== tags & favorites

    pub async fn save_tags(self, root: u32, path: &str, tags: Vec<String>) {
        let tags: Vec<String> = tags.into_iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
        if let Err(e) = invoke::<_, Vec<String>>("set_tags", &json!({"root": root, "path": path, "tags": tags})).await {
            toast_err(e);
            return;
        }
        self.load_overview().await;
        if self.is_current(root, path) {
            self.load_meta(root, path);
        }
    }

    pub async fn toggle_favorite_current(self) {
        let Some(Current::Entry { root, path, .. }) = self.current.get_untracked() else { return };
        if let Ok(on) = invoke::<_, bool>("toggle_favorite", &json!({"root": root, "path": path})).await {
            self.meta.update(|m| m.favorite = on);
            self.load_overview().await;
        }
    }

    // ============================================================== rename / move / trash

    /// Keep the open item, viewer, tabs, history and companion note bound after a rename/move.
    /// Returns true when the open entry was affected.
    fn remap_paths(self, old_root: u32, old_path: &str, new_root: u32, new_path: &str) -> bool {
        let map_one = |r: u32, p: &str| -> Option<(u32, String)> {
            if r != old_root {
                return None;
            }
            if p == old_path {
                return Some((new_root, new_path.to_string()));
            }
            p.strip_prefix(&format!("{old_path}/")).map(|rest| (new_root, format!("{new_path}/{rest}")))
        };
        self.tabs.update(|tabs| {
            for t in tabs.iter_mut() {
                if let Some((r, p)) = map_one(t.root, &t.path) {
                    t.root = r;
                    t.path = p;
                }
            }
        });
        self.persist_tabs();
        self.history.update(|h| {
            for item in h.iter_mut() {
                if let Hist::Entry(t) = item {
                    if let Some((r, p)) = map_one(t.root, &t.path) {
                        t.root = r;
                        t.path = p;
                    }
                }
            }
        });
        if let Some((r, p)) = self.notes_target.get_untracked() {
            if let Some(m) = map_one(r, &p) {
                self.notes_target.set(Some(m));
            }
        }
        let Some(Current::Entry { root, path, kind, is_dir }) = self.current.get_untracked() else { return false };
        let Some((nr, np)) = map_one(root, &path) else { return false };
        self.remember_last(nr, &np);
        self.current.set(Some(Current::Entry { root: nr, path: np.clone(), kind, is_dir }));
        // Keep the live viewer's path updated so Ctrl+S writes to the new path.
        if old_root == new_root {
            if let Some(f) = self.viewer.get_value().and_then(|a| a.set_path) {
                f(np);
            }
        }
        true
    }

    fn remap_expanded(self, root: u32, old: &str, new: &str) {
        let next: std::collections::HashSet<String> = self
            .expanded
            .get_untracked()
            .into_iter()
            .map(|k| {
                if let Some((r, p)) = k.split_once(':') {
                    if r == root.to_string() && (p == old || p.starts_with(&format!("{old}/"))) {
                        return key(root, &format!("{new}{}", &p[old.len()..]));
                    }
                }
                k
            })
            .collect();
        self.expanded.set(next);
        self.save_expanded();
    }

    pub async fn rename_entry(self, root: u32, path: &str) {
        let Some(name) = prompt_text("Rename", "New name", base_name(path)).await else { return };
        if name.is_empty() || name == base_name(path) {
            return;
        }
        // Links inside the open file may be rewritten too: save it first.
        if self.dirty.get_untracked() && !self.save(true).await {
            return;
        }
        self.flush_notes_save().await;
        let old_kind = match self.current.get_untracked() {
            Some(Current::Entry { root: r, path: p, kind, .. }) if r == root && p == path => Some(kind),
            _ => None,
        };
        match invoke::<_, notedeck_types::RenameResult>("rename_entry", &json!({"root": root, "path": path, "newName": name})).await {
            Ok(res) => {
                let np = res.path;
                self.remap_expanded(root, path, &np);
                let moved = self.remap_paths(root, path, root, &np);
                self.load_tree(root).await;
                if moved {
                    if let Some(Current::Entry { path: cp, is_dir, .. }) = self.current.get_untracked() {
                        if let Some(n) = self.find_node(root, &cp) {
                            self.current.update(|c| {
                                if let Some(Current::Entry { kind, .. }) = c {
                                    *kind = n.kind.clone();
                                }
                            });
                            self.tabs.update(|tabs| {
                                if let Some(t) = tabs.iter_mut().find(|t| t.root == root && t.path == cp) {
                                    t.kind = n.kind.clone();
                                }
                            });
                            if !is_dir && old_kind.as_deref().is_some_and(|k| k != n.kind) {
                                if self.dirty.get_untracked() {
                                    self.save(true).await;
                                }
                                if !crate::viewers::EDITABLE.contains(&n.kind.as_str()) {
                                    self.edit.set(false);
                                }
                                self.viewer_class.set(format!("viewer kind-{}", n.kind));
                                self.set_file_status();
                                self.rerender_view();
                            }
                        }
                    }
                }
                self.update_title();
                self.load_overview().await;
                if res.updated_links > 0 {
                    let s = if res.updated_links == 1 { "" } else { "s" };
                    toast(format!("Updated links in {} file{s}", res.updated_links), "info");
                }
            }
            Err(e) => toast_err(e),
        }
    }

    pub async fn move_entry(self, root: u32, path: &str, dest_dir: &str) {
        // Links inside the open file may be rewritten too: save it first.
        if self.dirty.get_untracked() && !self.save(true).await {
            return;
        }
        self.flush_notes_save().await;
        match invoke::<_, notedeck_types::RenameResult>("move_entry", &json!({"root": root, "path": path, "destDir": dest_dir})).await {
            Ok(res) => {
                let np = res.path;
                self.remap_expanded(root, path, &np);
                self.remap_paths(root, path, root, &np);
                self.expanded.update(|e| {
                    e.insert(key(root, dest_dir));
                });
                self.reveal_in_tree(root, &np);
                self.load_tree(root).await;
                self.load_overview().await;
                let into = if dest_dir.is_empty() { self.root_name(root) } else { dest_dir.to_string() };
                if res.updated_links > 0 {
                    let s = if res.updated_links == 1 { "" } else { "s" };
                    toast(format!("Moved to {into} · Updated links in {} file{s}", res.updated_links), "info");
                } else {
                    toast(format!("Moved to {into}"), "info");
                }
            }
            Err(e) => toast_err(e),
        }
    }

    pub async fn move_entry_cross_root(self, src_root: u32, src_path: &str, dest_root: u32, dest_dir: &str) {
        self.flush_notes_save().await;
        let moving_current = matches!(self.current.get_untracked(),
            Some(Current::Entry { root, path, .. }) if root == src_root && (path == src_path || path.starts_with(&format!("{src_path}/"))));
        if moving_current && self.dirty.get_untracked() && !self.save(true).await {
            return;
        }
        let Some(root_obj) = self.config.with_untracked(|c| c.roots.iter().find(|r| r.id == src_root).cloned()) else { return };
        let sep = if root_obj.path.contains('\\') { "\\" } else { "/" };
        let abs_src = format!("{}{sep}{}", root_obj.path.trim_end_matches(['/', '\\']), src_path.replace('/', sep));
        match invoke::<_, Vec<String>>(
            "import_files",
            &json!({"root": dest_root, "destDir": dest_dir, "files": [abs_src], "mode": "move"}),
        )
        .await
        {
            Ok(added) => {
                let Some(np) = added.first().cloned() else { return };
                let moved = self.remap_paths(src_root, src_path, dest_root, &np);
                self.reveal_in_tree(dest_root, &np);
                self.load_tree(src_root).await;
                self.load_tree(dest_root).await;
                self.load_overview().await;
                if moved && self.is_file_open() {
                    self.rerender_view(); // remount so the viewer binds to the new root id
                    self.sync_notes_drawer().await;
                }
                let into = if dest_dir.is_empty() { String::new() } else { format!(" / {dest_dir}") };
                toast(format!("Moved to {}{into}", self.root_name(dest_root)), "info");
            }
            Err(e) => toast_err(e),
        }
    }

    pub async fn trash_entry(self, root: u32, path: &str, is_dir: bool) {
        let ssh = self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root && r.path.starts_with("ssh://")));
        let msg = format!(
            "\u{201c}{}\u{201d}{} will be moved to {}. You can restore it from there, and its tags, companion notes and highlights come back with it.",
            base_name(path),
            if is_dir { " and everything inside it" } else { "" },
            if ssh { "the folder .notedeck/trash on the server" } else { "the system trash" }
        );
        if !confirm_box("Move to trash?", &msg, "Move to trash", true).await {
            return;
        }
        self.flush_notes_save().await;
        if let Err(e) = invoke_unit("trash_entry", &json!({"root": root, "path": path})).await {
            toast_err(e);
            return;
        }
        let inside = |r: u32, p: &str| r == root && (p == path || p.starts_with(&format!("{path}/")));
        self.tabs.update(|t| t.retain(|x| !inside(x.root, &x.path)));
        self.persist_tabs();
        let affected = matches!(self.current.get_untracked(), Some(Current::Entry { root: r, path: p, .. }) if inside(r, &p));
        if affected {
            self.set_dirty(false);
            self.current.set(None);
        }
        self.load_tree(root).await;
        self.load_overview().await;
        if affected {
            self.open_entry(root, parent_path(path), None).await;
        }
        toast("Moved to trash", "info");
    }
}

/// A recent SSH destination (never its password).
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct SshRecent {
    pub spec: String,
    /// It was opened with a password (so ask for one when going back).
    pub password: bool,
}

const SSH_RECENTS: usize = 6;

pub fn ssh_recents() -> Vec<SshRecent> {
    storage_get("ndSshRecent").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}
