//! The link between an editor and its file on disk: which version the editor started from.
//! Every save sends that version along, and the backend writes nothing if the file has changed
//! since. The shell then asks what to do (`Store::resolve_conflict` in `conflict.rs`).

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

use notedeck_types::{DraftContent, TextFile, CONFLICT_PREFIX};
use serde_json::json;

use super::LocalFuture;
use crate::tauri::{invoke, invoke_unit};
use crate::util::sleep;

pub struct Disk {
    root: u32,
    version: RefCell<String>,
    busy: Cell<bool>,
    editable: Cell<bool>,
    /// Live co-editing: everyone saves the same shared text, so a version another participant
    /// announced having saved is not an outside change.
    pub shared: bool,
}

/// Held while reading or saving, so two saves of one editor never overlap (the second would
/// take the first one's result for an outside change).
pub struct Turn(Rc<Disk>);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.busy.set(false);
    }
}

thread_local! {
    /// (library, path, version) of recent saves by others in SSH libraries.
    static PEER_SAVES: RefCell<Vec<(u32, String, String)>> = const { RefCell::new(Vec::new()) };
}

/// Another participant saved the shared text (called by `presence.rs`).
pub fn note_peer_save(root: u32, path: String, version: String) {
    PEER_SAVES.with(|p| {
        let mut p = p.borrow_mut();
        p.push((root, path, version));
        let extra = p.len().saturating_sub(200);
        p.drain(..extra);
    });
}

fn peer_saved(root: u32, path: &str, version: &str) -> bool {
    PEER_SAVES.with(|p| p.borrow().iter().any(|(r, f, v)| *r == root && f == path && v == version))
}

impl Disk {
    pub fn new(root: u32, version: String, shared: bool) -> Rc<Disk> {
        Rc::new(Disk { root, version: RefCell::new(version), busy: Cell::new(false), editable: Cell::new(true), shared })
    }

    pub async fn turn(self: &Rc<Self>) -> Turn {
        while self.busy.replace(true) {
            sleep(15).await;
        }
        Turn(self.clone())
    }

    /// False when the file isn't UTF-8 text: it is shown, but never written.
    pub fn editable(&self) -> bool {
        self.editable.get()
    }

    /// The version of the file the editor builds on.
    pub fn version(&self) -> String {
        self.version.borrow().clone()
    }

    /// From now on the file as it is in `version` is what the editor builds on.
    pub fn accept(&self, version: String) {
        *self.version.borrow_mut() = version;
    }

    pub async fn read_text(&self, path: &str) -> Result<String, String> {
        let f: TextFile = invoke("read_text", &json!({ "root": self.root, "path": path })).await?;
        self.accept(f.version);
        self.editable.set(f.editable);
        Ok(f.text)
    }

    /// True when the stored file is no longer the version the editor started from.
    pub async fn changed_outside(self: &Rc<Self>, path: &str) -> bool {
        let _turn = self.turn().await;
        match invoke::<_, Option<String>>("file_version", &json!({ "root": self.root, "path": path })).await {
            Ok(Some(v)) => v != *self.version.borrow(),
            _ => false, // gone or unreachable: nothing to load
        }
    }

    /// Save through `write`, which gets the expected version and returns the new one.
    pub async fn save<F: Future<Output = Result<String, String>>>(&self, path: &str, write: impl Fn(String) -> F) -> Result<(), String> {
        let mut waits = 0;
        loop {
            let expected = self.version.borrow().clone();
            let err = match write(expected).await {
                Ok(v) => {
                    if self.shared {
                        self.announce(path, &v);
                    }
                    self.accept(v);
                    return Ok(());
                }
                Err(e) => e,
            };
            let Some(now) = err.strip_prefix(CONFLICT_PREFIX).filter(|_| self.shared) else { return Err(err) };
            // Someone in the session may have saved a moment ago: their message is on its way.
            while !peer_saved(self.root, path, now) {
                waits += 1;
                if waits > 12 {
                    return Err(err);
                }
                sleep(250).await;
            }
            self.accept(now.to_string());
        }
    }

    pub async fn write_text(&self, path: &str, content: &str) -> Result<(), String> {
        let root = self.root;
        self.save(path, |expected| async move {
            invoke("write_text", &json!({ "root": root, "path": path, "content": content, "expected": expected })).await
        })
        .await
    }

    /// Tell the others in a co-editing session that the file is now as this editor builds on.
    pub fn announce_saved(&self, path: &str) {
        if self.shared {
            self.announce(path, &self.version());
        }
    }

    fn announce(&self, path: &str, version: &str) {
        let data = json!({ "saved": { "path": path, "version": version } }).to_string();
        let root = self.root;
        wasm_bindgen_futures::spawn_local(async move {
            let _ = invoke_unit("collab_send", &json!({ "root": root, "path": crate::presence::PRESENCE_ROOM, "data": data })).await;
        });
    }
}

/// What the shell needs from an editor to settle a conflict or load an outside change.
#[derive(Clone)]
pub struct DiskApi {
    pub disk: Rc<Disk>,
    /// The editor's text, when a line-by-line comparison makes sense.
    pub mine: Option<Rc<dyn Fn() -> String>>,
    /// The unsaved content for crash recovery, where `mine` is not it. `None` inside: nothing.
    pub draft: Option<Rc<dyn Fn() -> Option<DraftContent>>>,
    /// Load the stored text into the open editor. `None`: the viewer has to be mounted again.
    pub reload: Option<Rc<dyn Fn() -> LocalFuture<Result<(), String>>>>,
    /// Mounting the viewer again without asking loses nothing (a running kernel would be lost).
    pub can_remount: Rc<dyn Fn() -> bool>,
    /// Add lines captured from outside to the editor's text, keeping what was typed. False when
    /// the file changed in another way.
    pub absorb: Option<Rc<dyn Fn() -> LocalFuture<bool>>>,
    /// Save the user's version under another path.
    pub save_copy: Rc<dyn Fn(String) -> LocalFuture<Result<(), String>>>,
}

impl DiskApi {
    /// For text editors: `set` puts a text into the editor as its new saved state.
    pub fn text(root: u32, disk: Rc<Disk>, path: Rc<dyn Fn() -> String>, get: Rc<dyn Fn() -> String>, set: Rc<dyn Fn(String)>) -> DiskApi {
        let d = disk.clone();
        let mine = get.clone();
        let now = get.clone();
        DiskApi {
            disk,
            mine: Some(mine),
            draft: None,
            reload: Some(Rc::new(move || {
                let (d, path, set, now) = (d.clone(), path.clone(), set.clone(), now.clone());
                Box::pin(async move {
                    let _turn = d.turn().await;
                    let (before, version) = (now(), d.version.borrow().clone());
                    let text = d.read_text(&path()).await?;
                    if now() != before {
                        // Typed while the file was being read: keep it. The next save finds the
                        // other version and asks.
                        d.accept(version);
                        return Err("you typed while the new version was loading".into());
                    }
                    set(text);
                    Ok(())
                })
            })),
            can_remount: Rc::new(|| true),
            absorb: None,
            save_copy: Rc::new(move |to| {
                let content = get();
                Box::pin(async move {
                    // "" is no file's version: the copy never replaces anything.
                    let args = json!({ "root": root, "path": to, "content": content, "expected": "" });
                    invoke::<_, String>("write_text", &args).await.map(|_| ())
                })
            }),
        }
    }
}
