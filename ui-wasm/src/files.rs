//! Opening and making files and folders: the File menu, Open Recent, and files that are open on
//! their own ("loose": no folder around them, never saved, gone when NoteDeck quits).

use leptos::prelude::*;
use notedeck_types::shortcuts::names;
use notedeck_types::{kind_of, Node, Opened, RecentPlace, RecentPlaces, Root, LOOSE_ROOT};
use serde_json::json;
use wasm_bindgen::{JsCast, JsValue};

use crate::dialogs::{confirm_box, context_menu, modal, modal_open, Btn, CtxItem, ModalRow, ModalSpec};
use crate::state::{key, Current, Hist, Store};
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::util::{shown_path, spawn, toast, toast_err};

/// What the backend answers when something else than the one open file is asked for.
pub const ONLY_THIS_FILE: &str = "Only this file is open. Open its folder to do that.";

/// A file that is open on its own.
#[derive(Clone, Debug, PartialEq)]
pub struct LooseFile {
    pub root: Root,
    pub name: String,
    /// The backend has forgotten it: opening it again asks for it anew.
    pub closed: bool,
}

/// A label that asks for more before it does anything.
pub fn dots(label: &str) -> String {
    format!("{label}\u{2026}")
}

/// The whole path of a single file, as the backend takes it.
fn full_path(f: &LooseFile) -> String {
    let sep = if f.root.path.contains('\\') { "\\" } else { "/" };
    format!("{}{sep}{}", f.root.path.trim_end_matches(['/', '\\']), f.name)
}

/// Whether this is the only window: another one may be showing the same single file.
async fn only_window() -> bool {
    let all = js_sys::Reflect::get(&js_sys::global(), &"__TAURI__".into())
        .and_then(|t| js_sys::Reflect::get(&t, &"window".into()))
        .ok()
        .and_then(|api| crate::util::js_call(&api, "getAllWindows", &[]));
    let Some(promise) = all.and_then(|p| p.dyn_into::<js_sys::Promise>().ok()) else { return false };
    let Ok(list) = wasm_bindgen_futures::JsFuture::from(promise).await else { return false };
    js_sys::Array::is_array(&list) && js_sys::Array::from(&list).length() <= 1
}

/// The File menu.
pub fn file_menu(store: Store, x: f64, y: f64) {
    let hint = |id: &str| store.key_of_untracked(id).unwrap_or_default();
    let mut items = vec![
        CtxItem::new(names::NEW_PAGE, "plus", move || store.new_page_here()).hint(hint("new-page")),
        CtxItem::new(&dots(names::NEW_FILE), "filePlus", move || store.new_file_here()).hint(hint("new-note")),
        CtxItem::new(&dots(names::NEW_FOLDER), "folderPlus", move || store.new_folder_here()).hint(hint("new-folder")),
        CtxItem::sep(),
        CtxItem::new(&dots(names::OPEN_FILE), "file", move || spawn(async move { store.open_file().await })).hint(hint("open-file")),
        CtxItem::new(&dots(names::OPEN_FOLDER), "folderOpen", move || spawn(async move { store.add_root().await })).hint(hint("open-folder")),
        CtxItem::new(&dots(names::OPEN_RECENT), "clock", move || spawn(async move { store.open_recent().await })),
        CtxItem::sep(),
    ];
    items.extend(more_items(store));
    items.push(CtxItem::sep());
    items.push(CtxItem::new(&dots(names::MANAGE_FOLDERS), "settings", move || store.open_settings_at("libraries")));
    context_menu(x, y, items);
}

/// The other ways to open a folder.
pub fn more_items(store: Store) -> Vec<CtxItem> {
    vec![
        CtxItem::new(&dots(names::CONNECT_SSH), "server", move || store.show_ssh_panel()).hint(store.key_of_untracked("open-ssh").unwrap_or_default()),
        CtxItem::new(&dots(names::JOIN_SHARED), "users", move || spawn(async move { store.join_shared().await })),
    ]
}

/// Ask before a very large folder is opened.
async fn confirm_large(path: &str) -> bool {
    let text = format!(
        "Everything in \u{201c}{}\u{201d} would be searched and indexed. That can take long. A folder with only your notes is usually better.",
        shown_path(path)
    );
    confirm_box("Open this large folder?", &text, names::OPEN_FOLDER, false).await
}

/// `add_root` or `open_path`, asking first when the backend wants that. None: the user said no.
async fn ask_and_open(command: &str, path: &str) -> Result<Option<Opened>, String> {
    let got = invoke::<_, Opened>(command, &json!({"path": path, "sure": false})).await?;
    if got.ask.is_empty() {
        return Ok(Some(got));
    }
    if !confirm_large(&got.ask).await {
        return Ok(None);
    }
    invoke::<_, Opened>(command, &json!({"path": path, "sure": true})).await.map(Some)
}

impl Store {
    pub fn is_loose(self, id: u32) -> bool {
        id >= LOOSE_ROOT
    }

    /// An open folder, or the folder of a single file.
    pub fn root_by_id(self, id: u32) -> Option<Root> {
        if self.is_loose(id) {
            return self.loose.with_untracked(|l| l.get(&id).map(|f| f.root.clone()));
        }
        self.config.with_untracked(|c| c.roots.iter().find(|r| r.id == id).cloned())
    }

    /// The whole path of a single file, for showing.
    pub fn loose_path(self, id: u32) -> Option<String> {
        self.loose.with_untracked(|l| l.get(&id).map(|f| shown_path(&full_path(f))))
    }

    /// Take note of a single file. It has no tree: it gets one with just itself in it, so that
    /// everything that looks entries up finds it.
    fn add_loose(self, root: Root, name: &str) {
        let node = Node {
            name: name.to_string(),
            path: name.to_string(),
            is_dir: false,
            kind: kind_of(name).to_string(),
            size: 0,
            modified: 0,
            children: None,
        };
        let id = root.id;
        self.loose.update(|l| {
            l.insert(id, LooseFile { root, name: name.to_string(), closed: false });
        });
        self.trees.update(|t| {
            t.insert(id, vec![node]);
        });
    }

    /// Learn a single file this window only has the id of (a new window, a restored draft).
    pub async fn ensure_loose(self, id: u32) -> bool {
        if self.loose.with_untracked(|l| l.get(&id).is_some_and(|f| !f.closed)) {
            return true;
        }
        let all = invoke::<_, Vec<(Root, String)>>("loose_roots", &NoArgs {}).await.unwrap_or_default();
        let Some((root, name)) = all.into_iter().find(|(r, _)| r.id == id) else { return false };
        self.add_loose(root, &name);
        true
    }

    /// Show what `open_path`, `open_file_path` or `add_root` answered.
    pub async fn show_opened(self, got: Opened) {
        let (root, path) = (got.root.id, got.path.clone());
        if got.loose {
            self.add_loose(got.root, &path);
            self.pin_tab(root, &path);
            self.open_entry(root, &path, None).await;
            return;
        }
        let known = self.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root));
        if got.added || !known {
            self.refresh_all().await;
            if got.added {
                toast(format!("Opened \u{201c}{}\u{201d} \u{2014} indexing in the background", got.root.name), "info");
            }
        } else {
            self.need_tree(root).await;
            if self.node_info(root, &path).is_none() {
                self.load_tree(root).await; // made a moment ago
            }
        }
        self.reveal_in_tree(root, &path);
        if !got.is_dir {
            self.pin_tab(root, &path);
        }
        self.open_entry(root, &path, None).await;
    }

    /// A folder or file from outside ("Open with", a drop). True when something was opened.
    pub async fn open_outside(self, path: &str) -> Result<bool, String> {
        let Some(got) = ask_and_open("open_path", path).await? else { return Ok(false) };
        self.show_opened(got).await;
        Ok(true)
    }

    /// "Open File…": only that file, without its folder.
    pub async fn open_file(self) {
        let Ok(Some(path)) = invoke::<_, Option<String>>("pick_file", &NoArgs {}).await else { return };
        self.open_file_at(&path).await;
    }

    async fn open_file_at(self, path: &str) {
        match invoke::<_, Opened>("open_file_path", &json!({"path": path})).await {
            Ok(got) => self.show_opened(got).await,
            Err(e) => toast_err(e),
        }
    }

    /// "Open Folder…".
    pub async fn add_root(self) {
        let Ok(Some(path)) = invoke::<_, Option<String>>("pick_folder", &NoArgs {}).await else { return };
        self.open_folder_at(&path).await;
    }

    async fn open_folder_at(self, path: &str) {
        match ask_and_open("add_root", path).await {
            Ok(Some(got)) => self.show_opened(got).await,
            Ok(None) => {}
            Err(e) => toast_err(e),
        }
    }

    /// New files are kept in a folder: say so when none is open.
    pub async fn need_folder(self) {
        if modal_open() {
            return;
        }
        let mut spec = ModalSpec::new("Open a folder first");
        spec.message = "NoteDeck keeps new files in a folder. Open the folder you want them in, then create the file.".into();
        spec.buttons = vec![Btn::cancel(), Btn::primary(&dots(names::OPEN_FOLDER), "open")];
        if modal(spec).await.is_some() {
            self.add_root().await;
        }
    }

    pub fn new_file_here(self) {
        match self.drop_target() {
            Some((root, dir)) => spawn(async move { self.new_note(root, &dir).await }),
            None => spawn(async move { self.need_folder().await }),
        }
    }

    pub fn new_folder_here(self) {
        match self.drop_target() {
            Some((root, dir)) => spawn(async move { self.new_folder(root, &dir).await }),
            None => spawn(async move { self.need_folder().await }),
        }
    }

    /// Folders and files opened lately.
    pub async fn open_recent(self) {
        loop {
            let places = match invoke::<_, RecentPlaces>("recent_places", &NoArgs {}).await {
                Ok(p) => p,
                Err(e) => return toast_err(e),
            };
            if places.folders.is_empty() && places.files.is_empty() {
                toast("Nothing has been opened yet", "info");
                return;
            }
            let row = |(i, p): (usize, &RecentPlace), kind: char, what: &str| {
                let gone = if p.missing { " \u{b7} Not found" } else { "" };
                let action = if p.missing {
                    Btn::plain("Remove from list", &format!("x{kind}{i}"))
                } else {
                    Btn::plain("Open", &format!("o{kind}{i}"))
                };
                ModalRow {
                    label: p.name.clone(),
                    hint: format!("{what}{gone} \u{b7} {}", shown_path(&p.path)),
                    actions: vec![action],
                    dim: p.missing,
                }
            };
            let mut spec = ModalSpec::new(names::OPEN_RECENT);
            spec.rows = places.folders.iter().enumerate().map(|p| row(p, 'd', "Folder")).collect();
            spec.rows.extend(places.files.iter().enumerate().map(|p| row(p, 'f', "File")));
            spec.buttons = vec![Btn { label: "Close".into(), ..Default::default() }];
            spec.wide = true;
            let Some(picked) = modal(spec).await else { return };
            let mut chars = picked.button.chars();
            let (Some(what), Some(kind)) = (chars.next(), chars.next()) else { return };
            let list = if kind == 'd' { &places.folders } else { &places.files };
            let Some(place) = chars.as_str().parse::<usize>().ok().and_then(|i| list.get(i)) else { return };
            // The path goes back exactly as it came.
            if what == 'x' {
                if let Err(e) = invoke_unit("forget_recent", &json!({"path": place.path})).await {
                    return toast_err(e);
                }
                continue;
            }
            if kind == 'f' {
                self.open_file_at(&place.path).await;
            } else if place.path.starts_with("ssh://") {
                if let Err(e) = self.connect_remote(place.path.clone(), None).await {
                    self.show_ssh_panel();
                    toast_err(e);
                }
            } else {
                self.open_folder_at(&place.path).await;
            }
            return;
        }
    }

    /// A single file's tabs and history lead to `(root, path)` from now on.
    fn rekey_loose(self, old: u32, root: u32, path: &str) {
        let Some(name) = self.loose.with_untracked(|l| l.get(&old).map(|f| f.name.clone())) else { return };
        let kind = kind_of(&name).to_string();
        let moved = |t: &mut crate::state::Target| {
            if t.root == old {
                (t.root, t.path, t.kind) = (root, path.to_string(), kind.clone());
            }
        };
        let was_preview = self.preview_tabs.with_untracked(|p| p.contains(&key(old, &name)));
        self.tabs.update(|tabs| {
            if tabs.iter().any(|t| t.root == root && t.path == path) {
                tabs.retain(|t| t.root != old);
            }
            tabs.iter_mut().for_each(moved);
        });
        if was_preview {
            self.preview_tabs.update(|p| {
                p.remove(&key(old, &name));
            });
        }
        self.closed_tabs.update(|c| c.iter_mut().for_each(|(_, t)| moved(t)));
        self.history.update(|h| {
            for item in h.iter_mut() {
                if let Hist::Entry(t) = item {
                    moved(t);
                }
            }
        });
        self.persist_tabs();
    }

    /// The file of a tab that was closed is asked for again. Returns where it is now.
    pub async fn reopen_loose(self, id: u32) -> Option<(u32, String)> {
        let file = self.loose.with_untracked(|l| l.get(&id).cloned())?;
        let got = match invoke::<_, Opened>("open_file_path", &json!({"path": full_path(&file)})).await {
            Ok(got) => got,
            Err(e) => {
                toast_err(e);
                return None;
            }
        };
        let (root, path) = (got.root.id, got.path.clone());
        if got.loose {
            self.add_loose(got.root, &path);
        } else {
            // Its folder has been opened meanwhile.
            self.refresh_all().await;
        }
        if root != id {
            self.rekey_loose(id, root, &path);
        }
        Some((root, path))
    }

    /// The last tab of a single file has closed: the backend can forget it.
    pub async fn release_loose(self, ids: Vec<u32>) {
        for id in ids {
            if !self.is_loose(id) || self.tabs.with_untracked(|t| t.iter().any(|x| x.root == id)) {
                continue;
            }
            // Its companion note must be on disk first.
            self.flush_notes_save().await;
            if !only_window().await || self.tabs.with_untracked(|t| t.iter().any(|x| x.root == id)) {
                continue;
            }
            if invoke_unit("close_loose", &json!({"root": id})).await.is_ok() {
                self.loose.update(|l| {
                    if let Some(f) = l.get_mut(&id) {
                        f.closed = true;
                    }
                });
            }
        }
    }

    /// Open the folder of a single file and move its tab over to it.
    pub async fn open_its_folder(self, id: u32) {
        let Some(file) = self.loose.with_untracked(|l| l.get(&id).cloned()) else { return };
        let shown = matches!(self.current.get_untracked(), Some(Current::Entry { root, .. }) if root == id);
        if shown && !self.confirm_leave().await {
            return;
        }
        self.flush_notes_save().await;
        // It may be in a folder that has been opened since.
        let got = match invoke::<_, Opened>("open_file_path", &json!({"path": full_path(&file)})).await {
            Ok(got) => got,
            Err(e) => return toast_err(e),
        };
        let (root, path) = if got.loose {
            match ask_and_open("add_root", &file.root.path).await {
                Ok(Some(folder)) => (folder.root.id, file.name.clone()),
                answer => {
                    // Text that was discarded above must not stay on screen.
                    if shown {
                        self.rerender_view();
                    }
                    if let Err(e) = answer {
                        toast_err(e);
                    }
                    return;
                }
            }
        } else {
            (got.root.id, got.path)
        };
        if shown {
            self.destroy_view();
            self.current.set(None);
        }
        self.refresh_all().await;
        self.rekey_loose(id, root, &path);
        if shown {
            self.reveal_in_tree(root, &path);
            self.pin_tab(root, &path);
            self.open_entry(root, &path, None).await;
        }
        self.release_loose(vec![id]).await;
    }

    /// The File menu of the macOS menu bar.
    pub async fn bind_menu_commands(self) {
        let _ = crate::tauri::listen_here("menu-command", move |p: JsValue| {
            if modal_open() {
                return;
            }
            match p.as_string().as_deref() {
                Some("new-note") => self.new_file_here(),
                Some("open-file") => spawn(async move { self.open_file().await }),
                Some("open-folder") => spawn(async move { self.add_root().await }),
                _ => {}
            }
        })
        .await;
    }
}
