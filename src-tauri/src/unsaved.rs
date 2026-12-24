//! Which files have text in a window that is not on disk yet. Bulk changes and task edits leave
//! those files alone.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tauri::{AppHandle, Manager, State, WebviewWindow};

use crate::state::AppState;

/// The file each window holds unsaved text for.
#[derive(Default)]
pub struct Unsaved(Mutex<HashMap<String, (u32, String)>>);

impl Unsaved {
    pub fn set(&self, window: &str, file: Option<(u32, String)>) {
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match file {
            Some(f) => all.insert(window.to_string(), f),
            None => all.remove(window),
        };
    }

    #[cfg(target_os = "macos")]
    pub fn holds(&self, window: &str) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).contains_key(window)
    }

    /// The names of those files, for a message.
    pub fn names(&self, app: &AppHandle) -> Vec<String> {
        let windows = app.webview_windows();
        let files = self.files(|label| windows.contains_key(label));
        files.into_iter().map(|(_, path)| path.rsplit('/').next().unwrap_or_default().to_string()).collect()
    }

    /// The files of the windows that `there` says still exist.
    fn files(&self, there: impl Fn(&str) -> bool) -> Vec<(u32, String)> {
        let all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        all.iter().filter(|(window, _)| there(window)).map(|(_, f)| f.clone()).collect()
    }
}

/// Where a library file is on disk: the same file can be in two libraries, one inside the other.
pub fn on_disk(state: &AppState, root: u32, rel: &str) -> Option<PathBuf> {
    Some(Path::new(&state.root_string(root).ok()?).canonicalize().ok()?.join(rel))
}

/// Files with unsaved text in a window that is still there, as paths on disk.
pub fn paths(app: &AppHandle) -> HashSet<PathBuf> {
    let windows = app.webview_windows();
    let state = app.state::<AppState>();
    let open = app.state::<Unsaved>().files(|label| windows.contains_key(label));
    open.into_iter().filter_map(|(root, rel)| on_disk(&state, root, &rel)).collect()
}

/// `paths`, and files of SSH libraries as `ssh/<library>/<path>`.
pub fn everywhere(app: &AppHandle) -> HashSet<PathBuf> {
    let windows = app.webview_windows();
    let state = app.state::<AppState>();
    let open = app.state::<Unsaved>().files(|label| windows.contains_key(label));
    open.into_iter()
        .filter_map(|(root, rel)| match state.is_remote(root) {
            true => Some(Path::new("ssh").join(root.to_string()).join(rel)),
            false => on_disk(&state, root, &rel),
        })
        .collect()
}

/// Each window says which file has text that isn't on disk yet (`None`: none).
#[tauri::command]
pub fn set_unsaved(window: WebviewWindow, state: State<Unsaved>, file: Option<(u32, String)>) {
    state.set(window.label(), file);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_with_unsaved_text_is_known_until_it_closes() {
        let u = Unsaved::default();
        u.set("main", Some((1, "a.md".into())));
        u.set("tab-1", Some((1, "b.md".into())));
        let mut files = u.files(|_| true);
        files.sort();
        assert_eq!(files, [(1, "a.md".to_string()), (1, "b.md".to_string())]);
        assert_eq!(u.files(|w| w == "main"), [(1, "a.md".to_string())], "a window that is gone does not count");
        u.set("main", None);
        u.set("tab-1", None);
        assert!(u.files(|_| true).is_empty());
    }
}
