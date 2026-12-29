//! Organize actions (port of the last third of `ui/app.js`): context menus for entries,
//! folders, new file/folder, copying in, rename, move, trash.

use leptos::prelude::*;
use notedeck_types::shortcuts::names;
use notedeck_types::{page, Node, Root, TextFile};
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::dialogs::{confirm_box, modal, modal_try, prompt_try, toast_action, Btn, CtxItem, Field, ModalSpec};
use crate::files::{dots, ONLY_THIS_FILE};
use crate::state::{key, Current, Hist, MainView, Store, Target};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{base_name, display_name, entry_display_name, parent_path, shown_path, split_md_ext, spawn, storage_get, storage_set, toast, toast_err};
use crate::viewers::EDITABLE;

/// Endings of files a LaTeX run leaves next to the `.tex` file it compiled.
const BUILD_EXTS: &[&str] = &[
    "aux", "log", "toc", "lof", "lot", "loa", "lol", "out", "fls", "fdb_latexmk", "synctex.gz", "synctex", "synctex(busy)",
    "bbl", "blg", "bcf", "run.xml", "nav", "snm", "vrb", "idx", "ilg", "ind", "glo", "gls", "glg", "acn", "acr", "alg", "ist",
    "xdv", "dvi", "thm", "maf", "mtc",
];

/// `chapter.aux` → `chapter`, for the endings above. Such a file is only build output when
/// `chapter.tex` is there too: any other `.log` or `.out` is the user's own.
fn build_stem(name: &str) -> Option<&str> {
    let lower = name.to_ascii_lowercase();
    BUILD_EXTS
        .iter()
        .find(|e| lower.strip_suffix(**e).is_some_and(|s| s.len() > 1 && s.ends_with('.')))
        .map(|e| &name[..name.len() - e.len() - 1])
}

thread_local! {
    /// The number of the last tag edit of the open file.
    static TAG_EDITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The entries of one folder without the files a LaTeX build leaves beside its source.
pub fn without_build_files(nodes: &[Node]) -> impl Iterator<Item = &Node> {
    let sources: std::collections::HashSet<String> =
        nodes.iter().filter(|n| n.kind == "latex").filter_map(|n| n.name.rsplit_once('.').map(|(s, _)| s.to_string())).collect();
    nodes.iter().filter(move |n| n.is_dir || !build_stem(&n.name).is_some_and(|s| sources.contains(s)))
}

/// What the sidebar and the folder page show of a tree. A folder whose name contains every word
/// of the filter keeps everything inside; else only the matches and the folders to them stay.
pub struct Shown<'a> {
    pub hide_build: bool,
    /// Lower-cased words of the file filter.
    pub words: &'a [String],
}

impl Shown<'_> {
    fn matches(&self, name: &str) -> bool {
        if self.words.is_empty() {
            return true;
        }
        let name = name.to_lowercase();
        self.words.iter().all(|w| name.contains(w.as_str()))
    }

    fn visible<'n>(&self, nodes: &'n [Node]) -> Box<dyn Iterator<Item = &'n Node> + 'n> {
        if self.hide_build {
            Box::new(without_build_files(nodes))
        } else {
            Box::new(nodes.iter())
        }
    }

    fn has_match(&self, nodes: &[Node]) -> bool {
        self.visible(nodes).any(|n| self.matches(&n.name) || n.children.as_deref().is_some_and(|c| self.has_match(c)))
    }

    /// The shown entries of the folder `path` in a library's tree.
    pub fn entries<'n>(&self, tree: &'n [Node], path: &str) -> Vec<&'n Node> {
        // Inside a folder that matches, nothing is filtered out.
        let inside = !path.is_empty() && !self.words.is_empty() && path.split('/').any(|part| self.matches(part));
        let nodes = crate::state::children_of(Some(tree), path).unwrap_or_default();
        self.visible(nodes)
            .filter(|n| inside || self.matches(&n.name) || n.children.as_deref().is_some_and(|c| self.has_match(c)))
            .collect()
    }

    /// Files shown below these entries of one folder.
    pub fn count(&self, nodes: &[Node], inside: bool) -> usize {
        self.visible(nodes)
            .map(|n| {
                let all = inside || self.matches(&n.name);
                match n.children.as_deref() {
                    Some(c) if n.is_dir => self.count(c, all),
                    _ => usize::from(!n.is_dir && all),
                }
            })
            .sum()
    }
}

/// `base`, or `base 2`, `base 3` … if one of `taken` (lower-cased names, without extension)
/// is already called that.
pub fn free_name(base: &str, taken: &[String]) -> String {
    let free = |n: &str| !taken.contains(&n.to_lowercase());
    if free(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| free(n)).unwrap_or_default()
}

fn same_target(cur: &Option<Current>, t: &Target) -> bool {
    matches!(cur, Some(Current::Entry { root, path, .. }) if *root == t.root && *path == t.path)
}

impl Store {
    pub fn set_show_build(self, on: bool) {
        self.show_build.set(on);
        storage_set("ndShowBuild", if on { "1" } else { "0" });
    }

    /// A LaTeX build file that the file lists leave out.
    pub fn is_hidden_build_file(self, root: u32, path: &str) -> bool {
        if self.show_build.get_untracked() {
            return false;
        }
        let dir = parent_path(path);
        let Some(stem) = build_stem(base_name(path)) else { return false };
        ["tex", "ltx", "latex"].iter().any(|e| {
            let src = format!("{stem}.{e}");
            self.node_info(root, &if dir.is_empty() { src } else { format!("{dir}/{src}") }).is_some()
        })
    }

    /// "Library / folder" for display.
    pub fn place_name(self, root: u32, dir: &str) -> String {
        let lib = self.root_name(root);
        if dir.is_empty() { lib } else { format!("{lib} / {}", dir.replace('/', " / ")) }
    }

    /// Absolute path of an entry of a library on this computer.
    fn abs_path(self, root: u32, path: &str) -> Option<String> {
        let base = self.root_by_id(root)?.path;
        if path.is_empty() {
            return Some(base);
        }
        let sep = if base.contains('\\') { "\\" } else { "/" };
        Some(format!("{}{sep}{}", base.trim_end_matches(['/', '\\']), path.replace('/', sep)))
    }

    // ============================================================== context menu

    pub fn entry_menu(self, x: f64, y: f64, t: Target, from_toolbar: bool) {
        let mut items: Vec<CtxItem> = Vec::new();
        let is_root = t.path.is_empty();
        // A single file: nothing that would change the folder around it.
        let loose = self.is_loose(t.root);
        if loose {
            let r = t.root;
            items.push(CtxItem::new(names::OPEN_ITS_FOLDER, "folderOpen", move || spawn(async move { self.open_its_folder(r).await })));
        }
        if !from_toolbar {
            let tt = t.clone();
            items.push(CtxItem::new("Open in new tab", if t.is_dir { "folderOpen" } else { "eye" }, move || {
                self.reveal_in_tree(tt.root, &tt.path);
                self.pin_tab(tt.root, &tt.path);
                let tt = tt.clone();
                spawn(async move { self.open_entry(tt.root, &tt.path, None).await });
            }));
        }
        if !t.is_dir && EDITABLE.contains(&t.kind.as_str()) {
            let tt = t.clone();
            items.push(
                CtxItem::new("Edit", "edit", move || {
                    self.pin_tab(tt.root, &tt.path);
                    let tt = tt.clone();
                    spawn(async move { self.open_entry(tt.root, &tt.path, Some(true)).await });
                })
                .hint(self.key_of_untracked("view-edit").unwrap_or_default()),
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
                .hint(self.key_of_untracked("companion-note").unwrap_or_default()),
            );
            let tt = t.clone();
            items.push(CtxItem::new("Version history\u{2026}", "clock", move || self.show_versions(tt.root, tt.path.clone(), false)));
            crate::export::menu_items(self, t.root, &t.path, &mut items);
        }
        // Where "Open as page" goes; it takes reading the file to know which way it goes.
        let page_at = (!t.is_dir && t.kind == "markdown").then_some(items.len());
        if t.is_dir {
            items.push(CtxItem::sep());
            let (r, p) = (t.root, t.path.clone());
            items.push(CtxItem::new(names::NEW_PAGE, "plus", move || {
                let p = p.clone();
                spawn(async move { self.new_page(r, &p).await });
            }));
            let p = t.path.clone();
            items.push(CtxItem::new(&dots(names::NEW_FILE), "filePlus", move || {
                let p = p.clone();
                spawn(async move { self.new_note(r, &p).await });
            }).hint(self.key_of_untracked("new-note").unwrap_or_default()));
            let p = t.path.clone();
            items.push(CtxItem::new(&dots(names::NEW_FOLDER), "folderPlus", move || {
                let p = p.clone();
                spawn(async move { self.new_folder(r, &p).await });
            }));
            let p = t.path.clone();
            items.push(CtxItem::new(&dots(names::COPY_HERE), "import", move || {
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
        {
            let p = p.clone();
            items.push(CtxItem::new("Copy path", "copy", move || {
                if let Some(abs) = self.abs_path(r, &p) {
                    crate::util::copy_text(shown_path(&abs), "Path copied");
                }
            }));
        }
        if t.is_dir && !self.is_remote_root(r) {
            let p = p.clone();
            items.push(CtxItem::new("Share folder\u{2026}", "external", move || {
                let p = p.clone();
                spawn(async move { self.share_folder(r, p).await });
            }));
        }
        if loose {
            // Nothing more: favorites, renaming and the trash are for files of an open folder.
        } else if !is_root {
            {
                let p = p.clone();
                let fav = self.overview.with_untracked(|o| o.favorites.iter().any(|e| e.root == r && e.path == p));
                items.push(CtxItem::new(if fav { "Remove from favorites" } else { "Add to favorites" }, "star", move || {
                    let p = p.clone();
                    spawn(async move {
                        if let Ok(on) = crate::tauri::toggle_favorite(r, &p).await {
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
            if !is_dir && !self.is_remote_root(r) {
                let p = p.clone();
                items.push(CtxItem::new("Duplicate", "copy", move || {
                    let p = p.clone();
                    spawn(async move { self.duplicate_entry(r, &p).await });
                }));
            }
            items.push(CtxItem::new("Move to trash\u{2026}", "trash", move || {
                let p = p.clone();
                spawn(async move { self.trash_entry(r, &p, is_dir).await });
            }).hint("Del").danger());
        } else {
            items.push(CtxItem::sep());
            if self.is_remote_root(r) {
                items.push(CtxItem::new("Enter SSH password\u{2026}", "server", move || {
                    spawn(async move { self.ask_ssh_password(r, None).await });
                }));
            }
            items.push(CtxItem::new("Rename\u{2026}", "edit", move || {
                spawn(async move { self.rename_root(r).await });
            }));
            items.push(CtxItem::new("Rebuild search index", "refresh", move || {
                spawn(async move {
                    match invoke_unit("reindex", &json!({"root": r})).await {
                        Ok(()) => toast("Rebuilding the search index in the background\u{2026}", "info"),
                        Err(e) => toast_err(e),
                    }
                });
            }));
            items.push(CtxItem::new(&dots(names::CLOSE_FOLDER), "x", move || {
                spawn(async move { self.remove_root(r).await });
            }).danger());
        }
        let Some(at) = page_at else { return crate::util::context_menu(x, y, items) };
        spawn(async move {
            if let Some(item) = self.page_item(t.root, &t.path).await {
                items.insert(at, item);
            }
            crate::util::context_menu(x, y, items);
        });
    }

    fn is_remote_root(self, id: u32) -> bool {
        self.config.with_untracked(|c| c.roots.iter().any(|x| x.id == id && x.is_ssh()))
    }

    // ============================================================== folders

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

    /// Connect to `loc` (a folder, or a file whose folder is opened), remember it
    /// among the recent destinations and open it.
    pub async fn connect_remote(self, loc: String, password: Option<String>) -> Result<(), String> {
        let mut file = None;
        let mut res = invoke::<_, Root>("add_remote_root", &json!({"spec": loc, "password": password})).await;
        if matches!(&res, Err(e) if e.contains("is not a folder")) {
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
        let done = modal_try(spec, move |r| async move {
            let password = r.text("password");
            if password.is_empty() {
                return Err("Enter the password".into());
            }
            invoke_unit("remote_set_password", &json!({"root": root, "password": password})).await
        })
        .await;
        if done.is_some() {
            toast(format!("Connected to \u{201c}{name}\u{201d}"), "info");
            self.load_tree(root).await;
        }
    }

    pub async fn remove_root(self, id: u32) {
        let name = self.root_name(id);
        let ssh = self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == id && r.is_ssh()));
        let mut spec = ModalSpec::new(&format!("{}?", names::CLOSE_FOLDER));
        spec.message = format!("\u{201c}{}\u{201d} will be closed in NoteDeck. ", crate::util::esc(&name));
        spec.buttons = vec![Btn::cancel(), Btn::primary(names::CLOSE_FOLDER, "keep")];
        if ssh {
            // These notes exist only on this computer, so deleting them is a separate choice.
            spec.message += "The files stay on the server. Your tags, companion notes and highlights for them are kept on \
                this computer, and are back when you open the same address again.";
            spec.fields = vec![Field::checkbox("forget", "Also move those tags, notes and highlights to the system trash", false)];
        } else {
            spec.message += "Files on disk are not deleted.";
        }
        let Some(choice) = modal(spec).await else { return };
        // The open file belongs to the folder: save it before the folder is gone.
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
        let affected = matches!(self.current.get_untracked(), Some(Current::Entry { root, .. }) if root == id);
        if affected {
            self.current.set(None);
        }
        self.refresh_all().await;
        let on_loose = matches!(self.current.get_untracked(), Some(Current::Entry { root, .. }) if self.is_loose(root));
        if affected || (!on_loose && self.config.with_untracked(|c| c.roots.is_empty())) {
            self.show_home();
        }
    }

    // ============================================================== create / import

    /// Lower-cased names (without extension) in folder `dir`.
    pub fn names_in(self, root: u32, dir: &str) -> Vec<String> {
        self.with_children(root, dir, |c| {
            c.unwrap_or_default()
                .iter()
                .map(|n| if n.is_dir { n.name.as_str() } else { n.name.rsplit_once('.').map_or(n.name.as_str(), |(s, _)| s) }.to_lowercase())
                .collect()
        })
    }

    pub async fn new_note(self, root: u32, parent: &str) {
        let name = free_name("Untitled", &self.names_in(root, parent));
        self.new_note_named(root, parent, &name).await;
    }

    pub async fn new_note_named(self, root: u32, parent: &str, name: &str) {
        let mut spec = ModalSpec::new(names::NEW_FILE);
        spec.message = format!("In {}", crate::util::esc(&self.place_name(root, parent)));
        let templates = crate::daily::template_kinds().await;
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
        let kinds: Vec<(String, String)> =
            kinds.iter().map(|(v, l)| (v.to_string(), l.to_string())).chain(templates).collect();
        // A template that was chosen last time may be gone.
        let last = storage_get("noteKind").filter(|k| kinds.iter().any(|(v, _)| v == k)).unwrap_or_else(|| "md".into());
        spec.fields = vec![
            Field::text("name", "Name", name),
            Field::select("kind", "Type", &last, kinds),
        ];
        spec.buttons = vec![Btn::cancel(), Btn::primary("Create", "ok")];
        let dir = parent.to_string();
        let path = modal_try(spec, move |r| {
            let dir = dir.clone();
            async move {
                let (name, kind) = (r.text("name").trim().to_string(), r.text("kind"));
                if name.is_empty() {
                    return Err("Enter a name".into());
                }
                let path = match kind.strip_prefix("tpl:") {
                    Some(t) => crate::daily::create_from_template(root, &dir, &name, t).await?,
                    None => invoke::<_, String>("create_note", &json!({"root": root, "parent": dir, "name": name, "kind": kind})).await?,
                };
                storage_set("noteKind", &kind);
                Ok(path)
            }
        })
        .await;
        if let Some(path) = path {
            self.load_tree(root).await;
            self.pin_tab(root, &path);
            self.open_entry(root, &path, Some(true)).await;
        }
    }

    pub async fn new_folder(self, root: u32, parent: &str) {
        let name = free_name("New folder", &self.names_in(root, parent));
        let field = Field::text("v", "Name", &name).hint(&format!("In {}", self.place_name(root, parent)));
        let dir = parent.to_string();
        let path = prompt_try(names::NEW_FOLDER, field, "Create", move |name| {
            let dir = dir.clone();
            async move {
                if name.is_empty() {
                    return Err("Enter a name".into());
                }
                invoke::<_, String>("create_folder", &json!({"root": root, "parent": dir, "name": name})).await
            }
        })
        .await;
        if let Some(path) = path {
            self.load_tree(root).await;
            self.reveal_in_tree(root, &path);
            self.scroll_tree_to(root, &path);
        }
    }

    async fn duplicate_entry(self, root: u32, path: &str) {
        let Some(abs) = self.abs_path(root, path) else { return };
        if self.is_current(root, path) && self.dirty.get_untracked() && !self.save(true).await {
            return;
        }
        let args = json!({"root": root, "destDir": parent_path(path), "files": [abs], "mode": "copy"});
        match invoke::<_, Vec<String>>("import_files", &args).await {
            Ok(added) => {
                self.load_tree(root).await;
                if let Some(p) = added.first() {
                    self.scroll_tree_to(root, p);
                    toast(format!("Created \u{201c}{}\u{201d}", display_name(p)), "info");
                }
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
                let into = self.place_name(root, dir);
                toast(format!("Copied {n} item{} into {into}", if n == 1 { "" } else { "s" }), "info");
            }
            Err(e) => toast_err(e),
        }
    }

    // ============================================================== tags & favorites

    pub async fn save_tags(self, root: u32, path: &str, tags: Vec<String>) {
        let tags: Vec<String> = tags.into_iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
        // Shown at once: the next edit starts from the list on screen, not from the one before.
        if self.is_current(root, path) {
            self.meta.update(|m| m.tags = tags.clone());
        }
        let seq = TAG_EDITS.get() + 1;
        TAG_EDITS.set(seq);
        let stored = crate::tauri::set_tags(root, path, &tags).await;
        // While a newer edit waits, the list on screen is ahead of the stored one.
        let newest = seq == TAG_EDITS.get() && self.is_current(root, path);
        match stored {
            Ok(tags) => {
                if newest {
                    self.meta.update(|m| m.tags = tags);
                }
                self.load_overview().await;
            }
            Err(e) => {
                toast_err(e);
                if newest {
                    self.load_meta(root, path);
                }
            }
        }
    }

    pub async fn toggle_favorite_current(self) {
        let Some(Current::Entry { root, path, .. }) = self.current.get_untracked() else { return };
        if self.is_loose(root) {
            return;
        }
        if let Ok(on) = crate::tauri::toggle_favorite(root, &path).await {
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
        self.draft_moved(old_root, old_path, new_root, new_path);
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
        if self.is_loose(root) {
            toast(ONLY_THIS_FILE, "info");
            return;
        }
        let is_dir = self.node_info(root, path).is_some_and(|n| n.is_dir);
        let old_name = base_name(path).to_string();
        let is_md = !is_dir && split_md_ext(&old_name).is_some();
        let prefill = if is_md { display_name(&old_name) } else { &old_name };
        let mut field = Field::text("v", "Name", prefill);
        // For Markdown files the extension is already stripped from the prefilled stem, so let
        // the dialog select the whole stem (even if it contains dots like `v1.2 notes`).
        if !is_dir && !is_md {
            field = field.file_name();
        }
        let old_kind = match self.current.get_untracked() {
            Some(Current::Entry { root: r, path: p, kind, .. }) if r == root && p == path => Some(kind),
            _ => None,
        };
        // Links inside the open file may be rewritten too: save it first.
        if self.dirty.get_untracked() && !self.save(true).await {
            return;
        }
        let from = path.to_string();
        let title = if is_dir { "Rename folder" } else { "Rename file" };
        let res = prompt_try(title, field, "Rename", move |name| {
            let from = from.clone();
            let old_name = old_name.clone();
            async move {
                if name.is_empty() || (is_md && name.trim_end_matches(['.', ' ']).is_empty()) {
                    return Err("Enter a name".into());
                }
                if !self.hold_note().await {
                    return Err("Not renamed: the companion note could not be saved".into());
                }
                let name = if is_dir { name } else { notedeck_types::keep_extension(&old_name, &name) };
                let res = invoke::<_, notedeck_types::RenameResult>("rename_entry", &json!({"root": root, "path": from, "newName": name})).await;
                if res.is_err() {
                    self.release_note().await;
                }
                res
            }
        })
        .await;
        if res.as_ref().is_some_and(|r| r.path == path) {
            self.release_note().await;
        }
        if let Some(res) = res.filter(|r| r.path != path) {
            self.after_rename(root, path, res, old_kind).await;
        }
    }

    /// Everything that follows a rename the backend made. The companion note is held
    /// (`hold_note`) and released here. `old_kind`: the kind of the open file, if it was it.
    async fn after_rename(self, root: u32, path: &str, res: notedeck_types::RenameResult, old_kind: Option<String>) {
        let np = res.path;
        self.warn_links_kept(root, &np);
        self.remap_expanded(root, path, &np);
        let moved = self.remap_paths(root, path, root, &np);
        self.load_tree(root).await;
        if moved {
            if let Some(Current::Entry { path: cp, is_dir, .. }) = self.current.get_untracked() {
                if let Some(n) = self.node_info(root, &cp) {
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
        self.release_note().await;
        self.load_overview().await;
        if res.updated_links > 0 {
            let s = if res.updated_links == 1 { "" } else { "s" };
            toast(format!("Renamed. Links updated in {} file{s}", res.updated_links), "info");
        }
    }

    // ============================================================== pages

    /// "New Page": an `Untitled.md` page in `parent`, ready for typing its title.
    pub async fn new_page(self, root: u32, parent: &str) {
        crate::typeahead::start();
        self.need_tree(root).await;
        let name = free_name("Untitled", &self.names_in(root, parent));
        let args = json!({"root": root, "parent": parent, "name": name, "kind": "page"});
        match invoke::<_, String>("create_note", &args).await {
            Ok(path) => {
                // An earlier "Untitled" may have had this name: its cursor is not this one's.
                crate::viewstate::forget(root, &path);
                crate::viewers::text_util::forget_line(root, &path);
                crate::typeahead::page(root, &path);
                self.load_tree(root).await;
                self.reveal_in_tree(root, &path);
                self.pin_tab(root, &path);
                self.open_entry(root, &path, Some(true)).await;
            }
            Err(e) => {
                crate::typeahead::cancel();
                toast_err(e);
            }
        }
    }

    pub fn new_page_here(self) {
        match self.drop_target() {
            Some((root, dir)) => spawn(async move { self.new_page(root, &dir).await }),
            None => spawn(async move { self.need_folder().await }),
        }
    }

    /// Give a page that is still "Untitled" the name of its title, as a normal rename would.
    /// The caller has saved it. Failing is told quietly: the user is typing.
    pub async fn name_after_title(self, root: u32, path: &str, title: &str) {
        if self.is_loose(root) || self.node_info(root, path).is_none() {
            return;
        }
        let name = base_name(path);
        let Some((stem, ext)) = name.rsplit_once('.') else { return };
        let Some(want) = page::file_stem(title).filter(|want| want != stem && page::is_untitled(stem)) else { return };
        let mut taken = self.names_in(root, parent_path(path));
        if let Some(own) = taken.iter().position(|t| *t == stem.to_lowercase()) {
            taken.remove(own);
        }
        let new_name = format!("{}.{ext}", free_name(&want, &taken));
        if !self.hold_note().await {
            return;
        }
        let old_kind = match self.current.get_untracked() {
            Some(Current::Entry { root: r, path: p, kind, .. }) if r == root && p == path => Some(kind),
            _ => None,
        };
        let args = json!({"root": root, "path": path, "newName": new_name});
        match invoke::<_, notedeck_types::RenameResult>("rename_entry", &args).await {
            Ok(res) => self.after_rename(root, path, res, old_kind).await,
            Err(e) => {
                self.release_note().await;
                toast(format!("The file keeps its name: {e}"), "info");
            }
        }
    }

    /// "Open as page" / "Open as normal note" for a Markdown file, None for a single file.
    pub async fn page_item(self, root: u32, path: &str) -> Option<CtxItem> {
        if self.is_loose(root) {
            return None;
        }
        let file = invoke::<_, TextFile>("read_text", &json!({"root": root, "path": path})).await.ok().filter(|f| f.editable)?;
        let on = !page::is_page(&file.text);
        let path = path.to_string();
        let label = if on { "Open as page" } else { "Open as normal note" };
        Some(CtxItem::new(label, if on { "note" } else { "file" }, move || {
            let path = path.clone();
            spawn(async move { self.set_page(root, &path, on).await });
        }))
    }

    /// Put the `editor: page` property in a note, or take it out, and open the note with the
    /// editor that goes with it. The text below the front matter stays as it is.
    pub async fn set_page(self, root: u32, path: &str, on: bool) {
        let open = |s: Store| s.is_current(root, path) && s.main.with_untracked(|m| matches!(m, MainView::File(_)));
        // Unsaved text is saved, or asked about, before the file is changed.
        if open(self) && !self.confirm_leave().await {
            return;
        }
        // Counted as the editor counts: a line break is one.
        let length = |f: TextFile| f.text.replace("\r\n", "\n").encode_utf16().count() as i64;
        let read = || async { invoke::<_, TextFile>("read_text", &json!({"root": root, "path": path})).await };
        let before = match read().await {
            Ok(f) => length(f),
            Err(e) => return toast_err(e),
        };
        if let Err(e) = crate::tauri::update_note_property(root, path, page::PROPERTY, if on { page::VALUE } else { "" }).await {
            return toast_err(e);
        }
        match read().await {
            Ok(f) if page::is_page(&f.text) == on => {
                let delta = length(f) - before;
                self.load_tree(root).await;
                if !open(self) {
                    self.pin_tab(root, path);
                    self.open_entry(root, path, on.then_some(true)).await;
                    return;
                }
                self.pin_current();
                if let Some(n) = self.node_info(root, path) {
                    self.modified.set_value(n.modified);
                }
                self.remember_view();
                crate::viewstate::shift_cursor(root, path, delta);
                // Already remembered: the viewer must not be asked a second time.
                self.viewer.set_value(None);
                if on {
                    self.edit.set(true);
                }
                self.set_dirty(false);
                self.set_file_status();
                self.rerender_view();
                self.load_meta(root, path);
            }
            Ok(_) => toast("The note has front matter that can't be changed. Look at its first lines in Source.", "error"),
            Err(e) => toast_err(e),
        }
    }

    /// SSH libraries don't have links updated after a rename or move: say so where it matters.
    fn warn_links_kept(self, root: u32, path: &str) {
        let name = base_name(path);
        let linkable = !name.contains('.')
            || [".md", ".markdown", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".bmp", ".avif"]
                .iter()
                .any(|e| name.to_ascii_lowercase().ends_with(e));
        if linkable && self.is_remote_root(root) {
            toast("In SSH folders, links in notes are not updated", "info");
        }
    }

    pub async fn move_entry(self, root: u32, path: &str, dest_dir: &str) {
        self.move_entry_undoable(root, path, dest_dir, true).await;
    }

    async fn move_entry_undoable(self, root: u32, path: &str, dest_dir: &str, undoable: bool) {
        // Links inside the open file may be rewritten too: save it first.
        if self.dirty.get_untracked() && !self.save(true).await {
            return;
        }
        if !self.hold_note().await {
            toast_err("Not moved: the companion note could not be saved");
            return;
        }
        match invoke::<_, notedeck_types::RenameResult>("move_entry", &json!({"root": root, "path": path, "destDir": dest_dir})).await {
            Ok(res) => {
                let np = res.path;
                self.warn_links_kept(root, &np);
                self.remap_expanded(root, path, &np);
                self.remap_paths(root, path, root, &np);
                self.expanded.update(|e| {
                    e.insert(key(root, dest_dir));
                });
                self.load_tree(root).await;
                self.release_note().await;
                self.load_overview().await;
                self.scroll_tree_to(root, &np);
                let mut msg = format!("Moved to {}", self.place_name(root, dest_dir));
                if res.updated_links > 0 {
                    let s = if res.updated_links == 1 { "" } else { "s" };
                    msg.push_str(&format!(". Links updated in {} file{s}", res.updated_links));
                }
                // Moving it back restores everything, unless it had to be renamed on the way.
                if undoable && np != path && base_name(&np) == base_name(path) {
                    let back = parent_path(path).to_string();
                    toast_action(msg, "Undo", move || {
                        let (np, back) = (np.clone(), back.clone());
                        spawn(async move { Box::pin(self.move_entry_undoable(root, &np, &back, false)).await });
                    });
                } else {
                    toast(msg, "info");
                }
            }
            Err(e) => {
                self.release_note().await;
                toast_err(e);
            }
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
        let ssh = self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root && r.is_ssh()));
        let msg = format!(
            "\u{201c}{}\u{201d}{} will be moved to {}. You can restore it from there, and its tags, companion notes and highlights come back with it.",
            entry_display_name(path, is_dir),
            if is_dir { " and everything inside it" } else { "" },
            if ssh { "the folder .notedeck/trash on the server" } else { "the system trash" }
        );
        if !confirm_box(if is_dir { "Move folder to trash?" } else { "Move file to trash?" }, &msg, "Move to trash", true).await {
            return;
        }
        self.flush_notes_save().await;
        // Text that is not saved yet stays recoverable.
        if matches!(self.current.get_untracked(), Some(Current::Entry { root: r, path: p, .. }) if r == root && (p == path || p.starts_with(&format!("{path}/")))) {
            self.draft_seal().await;
        }
        if let Err(e) = invoke_unit("trash_entry", &json!({"root": root, "path": path})).await {
            toast_err(e);
            return;
        }
        self.draft_detach(root, path, None).await; // a new file of this name must not remove them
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
            // Go on with another open tab, else with the folder the file was in.
            let next = self.tabs.with_untracked(|t| t.last().cloned());
            match next {
                Some(t) => self.open_entry(t.root, &t.path, None).await,
                None => self.open_entry(root, parent_path(path), None).await,
            }
        }
        toast(format!("\u{201c}{}\u{201d} moved to the trash", entry_display_name(path, is_dir)), "info");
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

#[cfg(test)]
mod tests {
    use super::*;

    fn node(path: &str, children: Option<Vec<Node>>) -> Node {
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let kind = match (&children, name.rsplit_once('.')) {
            (Some(_), _) => "folder",
            (None, Some((_, "tex"))) => "latex",
            _ => "text",
        };
        Node { name, path: path.into(), is_dir: children.is_some(), kind: kind.into(), size: 1, modified: 1, children }
    }

    fn names<'a>(n: Vec<&'a Node>) -> Vec<&'a str> {
        n.iter().map(|n| n.name.as_str()).collect()
    }

    #[test]
    fn what_the_tree_shows_folder_by_folder() {
        let tree = vec![
            node("Paper", Some(vec![node("Paper/main.tex", None), node("Paper/main.aux", None), node("Paper/fig", Some(vec![node("Paper/fig/plot.txt", None)]))])),
            node("Other", Some(vec![node("Other/main.aux", None)])),
            node("plot notes.txt", None),
        ];
        let all = Shown { hide_build: false, words: &[] };
        assert_eq!(names(all.entries(&tree, "")), ["Paper", "Other", "plot notes.txt"]);
        assert_eq!(all.count(&tree, false), 5);
        // Build files go only where their source is beside them.
        let hidden = Shown { hide_build: true, words: &[] };
        assert_eq!(names(hidden.entries(&tree, "Paper")), ["main.tex", "fig"]);
        assert_eq!(names(hidden.entries(&tree, "Other")), ["main.aux"]);
        assert_eq!(hidden.count(&tree, false), 4);

        let words = vec!["plot".to_string()];
        let filtered = Shown { hide_build: true, words: &words };
        assert_eq!(names(filtered.entries(&tree, "")), ["Paper", "plot notes.txt"], "the folders on the way stay");
        assert_eq!(names(filtered.entries(&tree, "Paper")), ["fig"]);
        assert_eq!(names(filtered.entries(&tree, "Paper/fig")), ["plot.txt"]);
        assert_eq!(filtered.count(&tree, false), 2);

        // A folder that matches keeps everything inside, at every depth.
        let words = vec!["paper".to_string()];
        let filtered = Shown { hide_build: true, words: &words };
        assert_eq!(names(filtered.entries(&tree, "")), ["Paper"]);
        assert_eq!(names(filtered.entries(&tree, "Paper")), ["main.tex", "fig"]);
        assert_eq!(names(filtered.entries(&tree, "Paper/fig")), ["plot.txt"]);
        assert_eq!(filtered.count(&tree, false), 2);
    }
}
