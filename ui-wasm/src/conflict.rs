//! The open file changed on disk while it was open here: load the change quietly when there is
//! nothing to lose, else let the user choose. A save never replaces a change nobody has seen.

use leptos::prelude::*;
use notedeck_types::{DiffLine, CONFLICT_PREFIX, HISTORY_PREVIEW_LINES};
use serde_json::json;

use crate::dialogs::{modal, toast, Btn, ModalSpec};
use crate::state::{Current, Store};
use crate::tauri::{invoke, invoke_unit};
use crate::util::{base_name, esc};

impl Store {
    fn open_file_path(self) -> Option<(u32, String)> {
        match self.current.get_untracked() {
            Some(Current::Entry { root, path, is_dir: false, .. }) => Some((root, path)),
            _ => None,
        }
    }

    /// The library changed: take over an outside change of the open file if nothing is unsaved.
    /// With unsaved changes, the next save notices the conflict.
    pub async fn load_outside_change(self) {
        let Some((root, path)) = self.open_file_path() else { return };
        let Some(api) = self.viewer.get_value().and_then(|v| v.disk) else { return };
        // In a co-editing session the text belongs to everyone; whoever saves next is asked.
        if api.disk.shared || !api.disk.changed_outside(&path).await || !self.is_current(root, &path) {
            return;
        }
        if self.dirty.get_untracked() {
            // Captured lines join the typed text; anything else is asked about on saving.
            if let Some(absorb) = &api.absorb {
                absorb().await;
            }
            return;
        }
        if let Some(reload) = &api.reload {
            if let Err(e) = reload().await {
                if self.dirty.get_untracked() {
                    return; // typed meanwhile: the next save asks
                }
                toast(format!("Cannot load the new version: {e}"), "error");
            }
        } else if (api.can_remount)() {
            self.rerender_view();
        } else {
            toast("This file changed on disk. Reopen it to see the new version.", "info");
        }
    }

    /// Ask what to do about a save that found `version` on disk instead of the one it started
    /// from. True when the user's text or the stored one has been dealt with.
    pub async fn resolve_conflict(self, mut version: String) -> bool {
        let Some((root, path)) = self.open_file_path() else { return false };
        let Some(viewer) = self.viewer.get_value() else { return false };
        let (Some(api), Some(save)) = (viewer.disk, viewer.save) else { return false };
        // Only captured lines were added meanwhile: keep both, without asking.
        if let Some(absorb) = &api.absorb {
            if absorb().await {
                match save().await {
                    Ok(true) => {
                        self.conflict_seen.set_value(None);
                        self.save_failed.set(false);
                        return true;
                    }
                    Ok(false) => return false,
                    Err(e) => match e.strip_prefix(CONFLICT_PREFIX) {
                        Some(now) => version = now.to_string(),
                        None => {
                            self.save_failed.set(true);
                            toast(format!("Save failed: {e}"), "error");
                            return false;
                        }
                    },
                }
            }
        }
        let mut diff: Option<String> = None;
        // Why "Keep mine" could not go ahead, shown when the dialog comes back.
        let mut refused: Option<String> = None;
        loop {
            let mut spec = ModalSpec::new("This file changed on disk");
            let what = if api.mine.is_some() { "your text" } else { "the changes you made here" };
            spec.message = format!(
                "Another program or computer changed <b>{}</b> while you were editing it. Nothing has been overwritten.<br><br>\
                 <b>Keep mine</b> saves {what} over the new version. <b>Load theirs</b> drops {what}. \
                 {}{}{}",
                esc(base_name(&path)),
                // A single file has no folder open to put a copy in.
                if self.is_loose(root) { "" } else { "<b>Save mine as a copy</b> keeps both." },
                refused.as_deref().map(|e| format!("<br><br><b>Nothing was changed.</b> {}", esc(e))).unwrap_or_default(),
                diff.as_deref().unwrap_or("")
            );
            spec.buttons = vec![Btn::cancel()];
            if api.mine.is_some() && diff.is_none() {
                spec.buttons.push(Btn::plain("Compare", "compare"));
            }
            spec.buttons.push(Btn { danger: true, ..Btn::plain("Load theirs", "theirs") });
            spec.buttons.push(Btn { danger: true, ..Btn::plain("Keep mine", "mine") });
            if !self.is_loose(root) {
                spec.buttons.push(Btn::primary("Save mine as a copy", "copy"));
            }
            let Some(choice) = modal(spec).await else {
                self.conflict_seen.set_value(Some(version));
                self.save_failed.set(true);
                return false;
            };
            let result = match choice.button.as_str() {
                "compare" => {
                    let mine = api.mine.as_ref().map(|f| f()).unwrap_or_default();
                    let args = json!({ "root": root, "path": path, "mine": mine });
                    match invoke::<_, Vec<DiffLine>>("diff_with_disk", &args).await {
                        Ok(lines) => {
                            let legend = "Red lines are only on disk, green lines only in your version.";
                            diff = Some(format!("<br><br>{}", diff_html(&lines, legend)));
                            continue;
                        }
                        Err(e) => Err(e),
                    }
                }
                "mine" => {
                    // What is on disk goes into the history first; without that, don't save.
                    let args = json!({ "root": root, "path": path, "version": version });
                    let saved = match invoke_unit("history_keep_disk", &args).await {
                        Ok(()) => {
                            let before = api.disk.version();
                            api.disk.accept(version.clone());
                            let saved = match save().await {
                                Ok(true) => Ok(()),
                                Ok(false) => Err("the editor did not save".to_string()),
                                Err(e) => Err(e),
                            };
                            // Nothing was written over `version`, so the editor still builds on
                            // the old one, and the next save asks again. (A version that changed
                            // meanwhile is one that was saved, or that co-editing accepted.)
                            if saved.is_err() && api.disk.version() == version {
                                api.disk.accept(before);
                            }
                            saved
                        }
                        Err(e) if !e.starts_with(CONFLICT_PREFIX) => {
                            refused = Some(e);
                            continue;
                        }
                        Err(e) => Err(e),
                    };
                    match saved {
                        Ok(()) => Ok("Saved your version".to_string()),
                        // It changed yet again: ask again, about what is there now.
                        Err(e) => match e.strip_prefix(CONFLICT_PREFIX) {
                            Some(now) => {
                                version = now.to_string();
                                diff = None;
                                refused = None;
                                continue;
                            }
                            None => Err(e),
                        },
                    }
                }
                "copy" => match self.save_copy(root, &path, &api).await {
                    Ok(name) => self.load_theirs(&api).await.map(|_| format!("Your version was saved as {name}")),
                    Err(e) => Err(e),
                },
                _ => self.load_theirs(&api).await.map(|_| "Loaded the version from disk".to_string()),
            };
            match result {
                Ok(msg) => {
                    self.conflict_seen.set_value(None);
                    self.save_failed.set(false);
                    toast(msg, "info");
                    return true;
                }
                Err(e) => {
                    toast(format!("That didn't work, nothing was changed: {e}"), "error");
                    return false;
                }
            }
        }
    }

    async fn save_copy(self, root: u32, path: &str, api: &crate::viewers::disk::DiskApi) -> Result<String, String> {
        let to: String = invoke("copy_name", &json!({ "root": root, "path": path })).await?;
        (api.save_copy)(to.clone()).await?;
        Ok(base_name(&to).to_string())
    }

    async fn load_theirs(self, api: &crate::viewers::disk::DiskApi) -> Result<(), String> {
        match &api.reload {
            Some(reload) => reload().await?,
            None => self.rerender_view(),
        }
        self.draft_discard().await;
        self.set_dirty(false);
        Ok(())
    }
}

/// A comparison as coloured lines under `legend` (HTML), for the conflict and history dialogs.
pub(crate) fn diff_html(lines: &[DiffLine], legend: &str) -> String {
    if lines.is_empty() {
        return "Only line endings differ.".into();
    }
    let mut out = format!("{legend}<span class=\"conflict-diff\">");
    for l in lines.iter().take(HISTORY_PREVIEW_LINES) {
        let (class, text) = match l.tag {
            '-' => ("del", format!("- {}", esc(&l.text))),
            '+' => ("add", format!("+ {}", esc(&l.text))),
            '~' => ("gap", "\u{22ef}".to_string()),
            _ => ("", format!("  {}", esc(&l.text))),
        };
        out.push_str(&format!("<span class=\"{class}\">{text}</span>"));
    }
    if lines.len() > HISTORY_PREVIEW_LINES {
        out.push_str("<span class=\"gap\">\u{22ef} more differences follow</span>");
    }
    out.push_str("</span>");
    out
}
