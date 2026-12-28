//! Source control panel in the sidebar: git status of one repository of a library, stage/unstage,
//! diffs, commit, pull/push, the commit history and the automatic pull/push switch
//! (`src-tauri/src/git.rs`). The repository is the one around the open file or folder. Nothing is
//! read while the panel is not on screen, and the remote is only asked on Pull and Refresh.

use std::collections::HashMap;

use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{GitChange, GitCommit, GitCommitInfo, GitFile, GitLog, GitRepos, GitStatus};
use serde_json::json;
use wasm_bindgen::JsValue;

use crate::dialogs::{confirm_box, modal, toast, Btn, Choice, ModalSpec};
use crate::state::Current;
use crate::tauri::{invoke, invoke_unit, listen};
use crate::util::{esc, icon_view, js_call, toast_err};

/// Files listed per group before "Show all".
const FILES_SHOWN: usize = 100;
/// Longest diff put into the dialog; the rest would only make it slow.
const DIFF_LINES: usize = 3000;

/// Both sides changed the file and git could not merge it.
fn is_conflict(f: &GitFile) -> bool {
    f.index == "U" || f.worktree == "U" || matches!((f.index.as_str(), f.worktree.as_str()), ("A", "A") | ("D", "D"))
}

/// Letter and its meaning; a new file is "N", so that it is not taken for a conflict.
fn describe(f: &GitFile, staged: bool) -> (&'static str, &'static str) {
    if is_conflict(f) {
        return ("!", "Conflict: edit the file, then stage it");
    }
    match if staged { f.index.as_str() } else { f.worktree.as_str() } {
        "M" => ("M", "Modified"),
        "A" => ("A", "Added"),
        "?" => ("N", "New file"),
        "D" => ("D", "Deleted"),
        "R" => ("R", "Renamed"),
        "C" => ("C", "Copied"),
        "T" => ("T", "Type changed"),
        _ => ("", ""),
    }
}

fn letter_class(l: &str) -> &'static str {
    match l {
        "M" => "git-m",
        "A" | "N" => "git-a",
        "D" => "git-d",
        "R" | "C" => "git-r",
        "!" => "git-u",
        _ => "",
    }
}

fn diff_html(diff: &str) -> String {
    let mut out = String::from("<pre class=\"git-diff\">");
    for line in diff.lines().take(DIFF_LINES) {
        let cls = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") || line.starts_with("index ") {
            "meta"
        } else if line.starts_with('+') {
            "add"
        } else if line.starts_with('-') {
            "del"
        } else if line.starts_with("@@") {
            "hunk"
        } else {
            ""
        };
        out.push_str(&format!("<span class=\"{cls}\">{}</span>\n", esc(line)));
    }
    if diff.trim().is_empty() {
        out.push_str("No text changes to show.");
    } else if diff.lines().nth(DIFF_LINES).is_some() {
        out.push_str("<span class=\"meta\">The rest of this long diff is not shown.</span>");
    }
    out.push_str("</pre>");
    out
}

/// A library path from a path inside the repository folder `repo`.
fn in_library(repo: &str, path: &str) -> String {
    if repo.is_empty() {
        path.to_string()
    } else {
        format!("{repo}/{path}")
    }
}

fn full_date(secs: i64) -> String {
    let d = js_sys::Date::new(&JsValue::from_f64(secs as f64 * 1000.0));
    js_call(&d, "toLocaleString", &[]).and_then(|v| v.as_string()).unwrap_or_default()
}

/// "5 min ago", "2 days ago"…
fn ago(secs: i64) -> String {
    let past = (js_sys::Date::now() / 1000.0) as i64 - secs;
    let (n, unit) = match past {
        ..60 => return "just now".into(),
        60..3_600 => (past / 60, "minute"),
        3_600..86_400 => (past / 3_600, "hour"),
        86_400..2_592_000 => (past / 86_400, "day"),
        2_592_000..31_536_000 => (past / 2_592_000, "month"),
        _ => (past / 31_536_000, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

fn change_word(status: &str) -> &'static str {
    match status {
        "A" => "Added",
        "D" => "Deleted",
        "R" => "Renamed",
        "C" => "Copied",
        "T" => "Type changed",
        _ => "Modified",
    }
}

/// The message, author, date and files of one commit; picking a file shows its diff.
async fn show_commit(store: crate::state::Store, root: u32, repo: String, id: String) {
    let info = match invoke::<_, GitCommitInfo>("git_commit_info", &json!({"root": root, "repo": repo, "id": id})).await {
        Ok(info) => info,
        Err(e) => return toast_err(e),
    };
    let subject = info.message.lines().next().filter(|l| !l.is_empty()).unwrap_or("(no message)");
    let who = if info.email.is_empty() { info.author.clone() } else { format!("{} <{}>", info.author, info.email) };
    let note = match (info.parents, info.truncated) {
        (2.., false) => "<br>Merge commit: the files are compared with its first parent.",
        (2.., true) => "<br>Merge commit, compared with its first parent. Not all files are listed.",
        (_, true) => "<br>Not all files are listed.",
        _ => "",
    };
    let about = format!(
        "<span class=\"git-full\">{}</span><b>{}</b><br>{} \u{b7} {}{note}",
        esc(&info.message),
        esc(&who),
        esc(&full_date(info.date)),
        esc(&info.short),
    );
    loop {
        let mut spec = ModalSpec::new(subject);
        spec.wide = true;
        spec.message = about.clone();
        spec.choices = info
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| Choice {
                label: f.orig.as_ref().map_or(f.path.clone(), |o| format!("{o} \u{2192} {}", f.path)),
                hint: change_word(&f.status).into(),
                value: i.to_string(),
            })
            .collect();
        spec.choices_label = if info.files.is_empty() { String::new() } else { format!("Changed files ({})", info.files.len()) };
        spec.choice_icon = "file";
        spec.filter = (info.files.len() > 20).then_some("Filter files");
        spec.buttons = vec![Btn::primary("Close", "close")];
        let picked: Option<&GitChange> = match modal(spec).await {
            Some(res) => res.button.parse::<usize>().ok().and_then(|i| info.files.get(i)),
            None => None,
        };
        let Some(f) = picked else { return };
        let args = json!({"root": root, "repo": repo, "id": info.id, "path": f.path, "orig": f.orig});
        let diff = match invoke::<_, String>("git_commit_diff", &args).await {
            Ok(d) => d,
            Err(e) => return toast_err(e),
        };
        // A file outside the library (which is a folder of a bigger repository) can't be opened.
        let here = f.path.strip_prefix(&info.prefix).filter(|_| f.status != "D").map(|p| in_library(&repo, p));
        let mut spec = ModalSpec::new(&format!("{} ({})", f.path, info.short));
        spec.wide = true;
        spec.message = diff_html(&diff);
        spec.buttons = vec![Btn::plain("Back", "back"), Btn::primary("Close", "close")];
        if here.is_some() {
            spec.buttons.insert(0, Btn::plain("Open file", "open"));
        }
        match modal(spec).await.map(|r| r.button).as_deref() {
            Some("back") => continue,
            Some("open") => {
                if let Some(path) = here {
                    store.open_entry(root, &path, None).await;
                }
                return;
            }
            _ => return,
        }
    }
}

#[component]
pub fn GitPanel() -> impl IntoView {
    let store = crate::state::use_store();
    // Why the status could not be read.
    let error = RwSignal::new(None::<String>);
    // Groups listed in full: (staged, changes).
    let show_all = RwSignal::new((false, false));
    let picked = RwSignal::new(None::<u32>);
    let status = RwSignal::new(None::<GitStatus>);
    let busy = RwSignal::new(false);
    let message = RwSignal::new(String::new());
    let seq = StoredValue::new(0u64);
    // The library's repositories, and the one picked: (library, folder in it, "" for its own).
    let found = RwSignal::new((0u32, Vec::<String>::new()));
    let selected = RwSignal::new(None::<(u32, String)>);
    let locate_seq = StoredValue::new(0u64);
    let last_open = StoredValue::new(None::<(u32, Option<String>)>);
    // Commit messages typed for the other repositories.
    let drafts = StoredValue::new(HashMap::<(u32, String), String>::new());
    let drafting = StoredValue::new(None::<(u32, String)>);
    let log = RwSignal::new(None::<GitLog>);
    let log_error = RwSignal::new(None::<String>);
    let log_loading = RwSignal::new(false);
    let log_seq = StoredValue::new(0u64);
    // What the history was read at: HEAD, upstream, whether there is a remote.
    let log_key = StoredValue::new(None::<(Option<String>, Option<String>, bool)>);
    let fetching = RwSignal::new(false);
    let fetch_error = RwSignal::new(None::<String>);

    // The library shown: the one picked here, else the open file's, else the first.
    let root = Memo::new(move |_| {
        let roots = store.config.with(|c| c.roots.iter().map(|r| r.id).collect::<Vec<_>>());
        if let Some(p) = picked.get().filter(|p| roots.contains(p)) {
            return Some(p);
        }
        let cur = store.current.with(|c| match c {
            Some(Current::Entry { root, .. }) => Some(*root),
            _ => None,
        });
        // A single file has no repository.
        cur.filter(|r| roots.contains(r)).or_else(|| roots.first().copied())
    });

    let visible = Memo::new(move |_| !store.sidebar_collapsed.get() && store.side_pane.with(|p| p == "git"));
    let shown = Memo::new(move |_| selected.get().filter(|(r, _)| Some(*r) == root.get()));
    // The open file or folder, if it is in the library shown.
    let open_path = Memo::new(move |_| {
        let r = root.get();
        store.current.with(|c| match c {
            Some(Current::Entry { root, path, .. }) if Some(*root) == r => Some(path.clone()),
            _ => None,
        })
    });

    let forget_log = move || {
        log_seq.update_value(|s| *s += 1);
        log_key.set_value(None);
        log.set(None);
        log_error.set(None);
        log_loading.set(false);
    };

    // A page of the history: the first one, or with `more` the one after those listed.
    let load_log = move |more: bool| {
        let Some((r, repo)) = shown.get_untracked() else { return };
        let (from, skip) = match log.with_untracked(|l| l.as_ref().map(|l| (l.head.clone(), l.commits.len()))) {
            Some((head, n)) if more => (Some(head), n),
            _ => (None, 0),
        };
        log_seq.update_value(|s| *s += 1);
        let my = log_seq.get_value();
        log_loading.set(true);
        spawn_local(async move {
            let res = invoke::<_, GitLog>("git_log", &json!({"root": r, "repo": repo, "from": from, "skip": skip})).await;
            if log_seq.get_value() != my {
                return;
            }
            log_loading.set(false);
            match res {
                Ok(page) => {
                    log_error.set(None);
                    log.update(|l| match l {
                        Some(l) if more => {
                            l.commits.extend(page.commits);
                            l.more = page.more;
                        }
                        _ => *l = Some(page),
                    });
                }
                Err(e) => {
                    // So that the next refresh tries again.
                    log_key.set_value(None);
                    log_error.set(Some(e));
                }
            }
        });
    };

    let refresh = move || {
        // Counted first: an answer about what was shown before must not come back.
        seq.update_value(|s| *s += 1);
        let my = seq.get_value();
        let Some((r, repo)) = shown.get_untracked() else { return };
        spawn_local(async move {
            let res = invoke::<_, GitStatus>("git_status", &json!({"root": r, "repo": repo})).await;
            if seq.get_value() != my {
                return;
            }
            match res {
                Ok(s) => {
                    error.set(None);
                    if s.is_repo {
                        let key = Some((s.head.clone(), s.upstream_head.clone(), s.has_remote));
                        if log_key.get_value() != key {
                            log_key.set_value(key);
                            load_log(false);
                        }
                    } else {
                        forget_log();
                    }
                    status.set(Some(s));
                }
                Err(e) => {
                    status.set(None);
                    forget_log();
                    error.set(Some(e));
                }
            }
        });
    };

    // Which repository to show. `rescan` looks through the library again.
    let locate = move |rescan: bool| {
        let Some(r) = root.get_untracked() else {
            selected.set(None);
            return;
        };
        let path = open_path.get_untracked();
        // Something else was opened: its repository wins over the one picked.
        let opened = Some((r, path.clone()));
        let follow = last_open.get_value() != opened;
        last_open.set_value(opened);
        locate_seq.update_value(|s| *s += 1);
        let my = locate_seq.get_value();
        spawn_local(async move {
            let res = invoke::<_, GitRepos>("git_repos", &json!({"root": r, "path": path, "rescan": rescan})).await;
            if locate_seq.get_value() != my {
                return;
            }
            // On an error the status of the library folder says what is wrong.
            let GitRepos { repos, current } = res.unwrap_or_default();
            let previous = selected.get_untracked().filter(|(pr, p)| *pr == r && repos.contains(p)).map(|s| s.1);
            let folder = current
                .clone()
                .filter(|_| follow || previous.is_none())
                .or(previous.clone().filter(|_| !follow))
                .or_else(|| repos.iter().any(|p| p.is_empty()).then(String::new))
                .or(previous)
                .or_else(|| repos.first().cloned())
                .unwrap_or_default();
            found.set((r, repos));
            if selected.get_untracked() != Some((r, folder.clone())) {
                selected.set(Some((r, folder)));
            }
        });
    };

    // The Refresh button: the only thing besides Pull that asks the remote.
    let check = move || {
        locate(true);
        refresh();
        let Some((r, repo)) = shown.get_untracked() else { return };
        if fetching.get_untracked() || !status.with_untracked(|s| s.as_ref().is_some_and(|s| s.has_remote)) {
            return;
        }
        fetching.set(true);
        fetch_error.set(None);
        spawn_local(async move {
            let res = invoke_unit("git_fetch", &json!({"root": r, "repo": repo.clone()})).await;
            fetching.set(false);
            if shown.get_untracked() == Some((r, repo)) {
                fetch_error.set(res.err());
                refresh();
            }
        });
    };

    Effect::new(move |_| {
        root.track();
        open_path.track();
        if visible.get() {
            locate(false);
        }
    });

    // Another repository.
    Effect::new(move |_| {
        let now = shown.get();
        if let Some(before) = drafting.get_value() {
            drafts.update_value(|d| {
                d.insert(before, message.get_untracked());
            });
        }
        if let Some(now) = &now {
            message.set(drafts.with_value(|d| d.get(now).cloned()).unwrap_or_default());
            drafting.set_value(Some(now.clone()));
        }
        status.set(None);
        error.set(None);
        fetch_error.set(None);
        show_all.set((false, false));
        forget_log();
        refresh();
    });

    // Back on screen: what was there may be old.
    Effect::new(move |_| {
        if visible.get() {
            refresh();
        }
    });

    spawn_local(async move {
        let _ = listen("git-changed", move |p: JsValue| {
            if p.as_f64().map(|v| v as u32) == root.get_untracked() && visible.get_untracked() {
                refresh();
            }
        })
        .await;
        let _ = listen("library-changed", move |p: JsValue| {
            if p.as_f64().map(|v| v as u32) == root.get_untracked() && visible.get_untracked() {
                refresh();
            }
        })
        .await;
    });

    let run = move |label: &'static str, cmd: &'static str, args: serde_json::Value| {
        busy.set(true);
        spawn_local(async move {
            match invoke::<_, serde_json::Value>(cmd, &args).await {
                Ok(v) => {
                    if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                        toast(if label.is_empty() { s.to_string() } else { format!("{label}: {s}") }, "info");
                    }
                }
                Err(e) => toast_err(e),
            }
            busy.set(false);
            refresh();
        });
    };

    // The commit button and Ctrl+Enter. The typed message is kept unless the commit happens.
    let commit = move || {
        let Some((r, repo)) = shown.get_untracked() else { return };
        let m = message.get_untracked();
        let (nothing, outside) = status.with_untracked(|s| s.as_ref().map_or((true, Vec::new()), |s| (s.files.is_empty(), s.outside_staged.clone())));
        if busy.get_untracked() || m.trim().is_empty() || (nothing && outside.is_empty()) {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            // The commit takes what is on disk, so the open file is saved first.
            if store.dirty.get_untracked() && !store.save(true).await {
                busy.set(false);
                return;
            }
            let include = !outside.is_empty();
            // `confirm_box` escapes the message itself.
            let question = format!(
                "These files outside this folder are staged and would be committed too: {}",
                outside.join(", ")
            );
            if include && !confirm_box("Commit files outside this folder?", &question, "Commit them too", false).await {
                busy.set(false);
                return;
            }
            match invoke::<_, String>("git_commit", &json!({"root": r, "repo": repo, "message": m.clone(), "includeOutside": include})).await {
                Ok(head) => {
                    if message.get_untracked() == m {
                        message.set(String::new());
                    }
                    toast(format!("Committed: {head}"), "info");
                }
                Err(e) => toast_err(e),
            }
            busy.set(false);
            refresh();
        });
    };

    let show_diff = move |f: GitFile, staged: bool| {
        let Some((r, repo)) = shown.get_untracked() else { return };
        spawn_local(async move {
            match invoke::<_, String>("git_diff", &json!({"root": r, "repo": repo, "path": f.path, "staged": staged})).await {
                Ok(d) => {
                    let mut spec = ModalSpec::new(&format!("{}{}", f.path, if staged { " (staged)" } else { "" }));
                    spec.wide = true;
                    spec.message = diff_html(&d);
                    let deleted = if staged { f.index == "D" } else { f.worktree == "D" };
                    spec.buttons = vec![Btn::primary("Close", "close")];
                    if !deleted {
                        spec.buttons.insert(0, Btn::plain("Open file", "open"));
                    }
                    if let Some(res) = modal(spec).await {
                        if res.button == "open" {
                            store.open_entry(r, &in_library(&repo, &f.path), None).await;
                        }
                    }
                }
                Err(e) => toast_err(e),
            }
        });
    };

    let file_row = move |f: GitFile, staged: bool| {
        let (letter, meaning) = describe(&f, staged);
        let can_discard = !staged && f.worktree != "?" && !is_conflict(&f);
        let name = f.path.rsplit('/').next().unwrap_or(&f.path).to_string();
        let dir = f.path.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
        let (f1, f2, f3) = (f.clone(), f.clone(), f.clone());
        view! {
            <li class="git-file">
                <button class="git-name" title=format!("{} \u{2014} {meaning}", f.path) on:click=move |_| show_diff(f1.clone(), staged)>
                    {name}" "<small class="muted">{dir}</small>
                </button>
                <span class="git-actions">
                    {can_discard.then(|| view! {
                        <button class="icon-btn small" title="Discard changes" aria-label="Discard changes" disabled=move || busy.get() on:click=move |_| {
                            let f = f2.clone();
                            let Some((r, repo)) = shown.get_untracked() else { return };
                            spawn_local(async move {
                                if confirm_box("Discard changes?", &format!("\u{201c}{}\u{201d} goes back to its last staged or committed version. The text it has now is kept in the version history.", f.path), "Discard changes", true).await {
                                    run("", "git_discard", json!({"root": r, "repo": repo, "paths": [f.path]}));
                                }
                            });
                        }>{icon_view("undo", "")}</button>
                    })}
                    <button class="icon-btn small" title=if staged { "Unstage" } else { "Stage" } aria-label=if staged { "Unstage" } else { "Stage" } disabled=move || busy.get() on:click=move |_| {
                        let Some((r, repo)) = shown.get_untracked() else { return };
                        let cmd = if staged { "git_unstage" } else { "git_stage" };
                        run("", cmd, json!({"root": r, "repo": repo, "paths": [f3.path.clone()]}));
                    }>{icon_view(if staged { "minus" } else { "plus" }, "")}</button>
                </span>
                <span class=format!("git-letter {}", letter_class(letter)) title=meaning>{letter}</span>
            </li>
        }
    };

    let body = move || {
        let Some(r) = root.get() else {
            return view! { <p class="muted git-empty">"Open a folder to use git."</p> }.into_any();
        };
        if let Some(e) = error.get() {
            return view! {
                <div class="git-empty">
                    <p>"The git status could not be read."</p>
                    <p class="git-err">{e}</p>
                    <button class="btn small" on:click=move |_| { error.set(None); locate(true); refresh() }>"Try again"</button>
                </div>
            }
            .into_any();
        }
        let Some(st) = status.get() else {
            return view! { <p class="muted git-empty">"Loading\u{2026}"</p> }.into_any();
        };
        let repo = shown.get_untracked().map(|s| s.1).unwrap_or_default();
        if !st.is_repo {
            let (name, folder) = store.config.with_untracked(|c| {
                c.roots.iter().find(|x| x.id == r).map(|x| (x.name.clone(), x.path.clone())).unwrap_or_default()
            });
            return view! {
                <div class="git-empty">
                    <p class="muted">"There is no git repository here yet. Create one to keep a history of your changes. It is made in this folder:"</p>
                    <p class="git-folder">{crate::util::shown_path(&folder)}</p>
                    <button class="btn small" on:click=move |_| run("", "git_init", json!({"root": r}))>{format!("Create repository in \u{201c}{name}\u{201d}")}</button>
                </div>
            }
            .into_any();
        }
        let staged: Vec<GitFile> = st.files.iter().filter(|f| f.index != " " && f.index != "?" && !is_conflict(f)).cloned().collect();
        let unstaged: Vec<GitFile> = st.files.iter().filter(|f| f.worktree != " ").cloned().collect();
        let detached = st.branch.as_deref() == Some("HEAD (no branch)");
        let branch = match &st.branch {
            _ if detached => "Detached HEAD".to_string(),
            Some(b) => b.clone(),
            None => "No branch".into(),
        };
        let sync = match (&st.upstream, st.has_remote) {
            (Some(_), _) if st.ahead == 0 && st.behind == 0 => "Up to date".to_string(),
            (Some(_), _) => [(st.ahead, "to push"), (st.behind, "to pull")]
                .iter()
                .filter(|(n, _)| *n > 0)
                .map(|(n, what)| format!("{n} {what}"))
                .collect::<Vec<_>>()
                .join(", "),
            (None, true) if detached => "No branch checked out".into(),
            (None, true) => "Not pushed yet".into(),
            (None, false) => "No remote".into(),
        };
        let about = match &st.upstream {
            Some(u) => format!("Compared with {u}. Refresh asks the remote again."),
            None => String::new(),
        };
        let has_remote = st.has_remote;
        let can_pull = st.upstream.is_some();
        let no_remote = "This repository has no remote. Add one with \u{201c}git remote add origin \u{2026}\u{201d} in a terminal.";
        let pull_title = if can_pull { "Get commits from the remote" } else if has_remote { "Push this branch first" } else { no_remote };
        let can_push = has_remote && !detached;
        let push_title = if detached { "Check out a branch first" } else if has_remote { "Send commits to the remote" } else { no_remote };
        let pull_label = if st.behind > 0 { format!("Pull {}", st.behind) } else { "Pull".into() };
        let push_label = if st.ahead > 0 { format!("Push {}", st.ahead) } else { "Push".into() };
        let (pull_repo, push_repo, unstage_repo, stage_repo) = (repo.clone(), repo.clone(), repo.clone(), repo.clone());
        let auto = st.auto_sync;
        let auto_commit = st.auto_commit;
        let offer_commit = has_remote && repo.is_empty() && auto && st.can_auto_commit;
        let question = st.question;
        let last = st.last_sync.clone().map(|m| (m, st.last_sync_ok));
        let n_outside = st.outside_staged.len();
        let n_staged = staged.len();
        let n_unstaged = unstaged.len();
        let clean = n_staged + n_unstaged == 0;
        let nothing = clean && n_outside == 0;
        let commit_title = if nothing {
            "There is nothing to commit"
        } else if n_staged > 0 {
            "Commit the staged files (Ctrl+Enter)"
        } else {
            "Commit every change (Ctrl+Enter)"
        };
        let list = move |files: Vec<GitFile>, staged: bool| {
            let n = files.len();
            let all = move || show_all.with(|s| if staged { s.0 } else { s.1 });
            view! {
                <ul class="git-files">
                    {move || files.iter().take(if all() { n } else { FILES_SHOWN }).map(|f| file_row(f.clone(), staged)).collect_view()}
                </ul>
                {move || (n > FILES_SHOWN && !all()).then(|| view! {
                    <button class="git-more" on:click=move |_| show_all.update(|s| if staged { s.0 = true } else { s.1 = true })>{format!("Show all {n} files")}</button>
                })}
            }
        };
        view! {
            <div class="git-head">
                <span class="git-branch" title="Current branch">{icon_view("gitBranch", "")}" "{branch}</span>
                <small class="muted" title=about>{sync}</small>
                <button class="icon-btn small" title="Refresh and check the remote" aria-label="Refresh and check the remote"
                    disabled=move || fetching.get() on:click=move |_| check()>{icon_view("refresh", "")}</button>
            </div>
            <div class="git-buttons">
                <button class="btn small" title=pull_title disabled=move || busy.get() || fetching.get() || !can_pull
                    on:click=move |_| run("Pull", "git_pull", json!({"root": r, "repo": pull_repo}))>{pull_label}</button>
                <button class="btn small" title=push_title disabled=move || busy.get() || fetching.get() || !can_push
                    on:click=move |_| run("Push", "git_push", json!({"root": r, "repo": push_repo}))>{push_label}</button>
            </div>
            {move || fetching.get().then(|| view! { <p class="git-last muted" role="status">"Checking the remote\u{2026}"</p> })}
            {move || fetch_error.get().map(|e| view! {
                <p class="git-last git-err" role="alert">"The remote could not be checked, so the counts may be old. "{e}</p>
            })}
            <label class="git-auto" hidden=!has_remote || !repo.is_empty() title="Fetch, pull and push on a timer">
                <input type="checkbox" prop:checked=auto on:change=move |ev| {
                    let on = event_target_checked(&ev);
                    spawn_local(async move {
                        if let Err(e) = invoke_unit("git_set_auto", &json!({"root": r, "enabled": on})).await {
                            toast_err(e);
                        }
                        refresh();
                    });
                }/>
                " Pull and push automatically"
            </label>
            <div class="git-auto-row" hidden=!offer_commit>
            <label class="git-auto" title="Commit saved changes by itself, then pull and push. Everyone with access sees old versions too.">
                <input type="checkbox" prop:checked=auto_commit on:change=move |ev| {
                    let on = event_target_checked(&ev);
                    spawn_local(async move {
                        if let Err(e) = invoke_unit("git_set_auto", &json!({"root": r, "enabled": true, "commit": on})).await {
                            toast_err(e);
                        }
                        refresh();
                    });
                }/>
                " Commit my changes automatically"
            </label>
            {crate::dialogs::help_button(crate::share::GUIDE)}
            </div>
            {question.then(|| view! {
                <p class="git-last git-err" role="alert">"You and someone else changed the same thing. "
                    <button class="btn small" on:click=move |_| spawn_local(store.choose_versions(r))>"Choose"</button>
                </p>
            })}
            {last.map(|(m, ok)| view! { <p class=if ok { "git-last muted" } else { "git-last git-err" }>{m}</p> })}
            <textarea class="git-msg" rows="2" placeholder="Commit message (Ctrl+Enter)"
                prop:value=move || message.get()
                on:input=move |ev| message.set(event_target_value(&ev))
                aria-label="Commit message"
                on:keydown=move |ev| {
                    if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) {
                        ev.prevent_default();
                        commit();
                    }
                }></textarea>
            <button class="btn small primary git-commit" disabled=move || busy.get() || nothing || message.with(|m| m.trim().is_empty())
                title=commit_title
                on:click=move |_| commit()>{if n_staged > 0 { format!("Commit {n_staged} staged file{}", if n_staged == 1 { "" } else { "s" }) } else { "Commit all changes".to_string() }}</button>
            {(n_outside > 0).then(|| view! {
                <p class="git-last muted">
                    {format!("Also staged outside this folder: {n_outside} file{}", if n_outside == 1 { "" } else { "s" })}
                </p>
            })}
            {(n_staged > 0).then(|| view! {
                <h4 class="git-sub">"Staged "<small>{n_staged}</small>
                    <button class="icon-btn small" title="Unstage all" aria-label="Unstage all" disabled=move || busy.get() on:click=move |_| run("", "git_unstage", json!({"root": r, "repo": unstage_repo, "paths": []}))>{icon_view("minus", "")}</button>
                </h4>
                {list(staged, true)}
            })}
            {clean.then(|| view! { <p class="git-clean muted">{icon_view("tick", "")}"No changes since the last commit"</p> })}
            {(n_unstaged > 0).then(|| view! {
                <h4 class="git-sub">"Changes "<small>{n_unstaged}</small>
                    <button class="icon-btn small" title="Stage all" aria-label="Stage all" disabled=move || busy.get() on:click=move |_| run("", "git_stage", json!({"root": r, "repo": stage_repo, "paths": []}))>{icon_view("plus", "")}</button>
                </h4>
                {list(unstaged, false)}
            })}
        }
        .into_any()
    };

    let commit_row = move |c: GitCommit| {
        let id = c.id.clone();
        let subject = if c.subject.is_empty() { "(no message)".to_string() } else { c.subject.clone() };
        let when = ago(c.date);
        let label = format!(
            "{}{subject}, by {}, {when}, {}{}",
            if c.merge { "Merge: " } else { "" },
            c.author,
            c.short,
            if c.unpushed { ", not pushed yet" } else { "" }
        );
        view! {
            <li>
                <button class="git-row" title=format!("{subject}\n{}", full_date(c.date)) aria-label=label on:click=move |_| {
                    let Some((r, repo)) = shown.get_untracked() else { return };
                    let id = id.clone();
                    spawn_local(show_commit(store, r, repo, id));
                }>
                    <span class="git-subject">{c.merge.then(|| view! { <span class="git-tag">"Merge"</span> })}{subject.clone()}</span>
                    <span class="git-meta">
                        <span class="git-who">{format!("{} \u{b7} {when} \u{b7} {}", c.author, c.short)}</span>
                        {c.unpushed.then(|| view! { <span class="git-tag new">"Not pushed"</span> })}
                    </span>
                </button>
            </li>
        }
    };
    let history = view! {
        <div class="git-history" hidden=move || log.with(Option::is_none) && log_error.with(Option::is_none)>
            <div hidden=move || log.with(|l| l.as_ref().is_none_or(|l| l.incoming.is_empty()))>
                <h4 class="git-sub">"To pull "<small>{move || log.with(|l| l.as_ref().map(|l| {
                    format!("{}{}", l.incoming.len(), if l.incoming_more { "+" } else { "" })
                }))}</small></h4>
                <ul class="git-log incoming">
                    <For each=move || log.with(|l| l.as_ref().map(|l| l.incoming.clone()).unwrap_or_default())
                        key=|c| c.id.clone() children=commit_row/>
                </ul>
            </div>
            <h4 class="git-sub">"Commits"</h4>
            <ul class="git-log">
                <For each=move || log.with(|l| l.as_ref().map(|l| l.commits.clone()).unwrap_or_default())
                    key=|c| (c.id.clone(), c.unpushed) children=commit_row/>
            </ul>
            {move || log.with(|l| l.as_ref().is_some_and(|l| l.commits.is_empty()))
                .then(|| view! { <p class="muted git-empty">"No commits yet"</p> })}
            <button class="git-more" hidden=move || log.with(|l| l.as_ref().is_none_or(|l| !l.more))
                disabled=move || log_loading.get() on:click=move |_| load_log(true)>"Load more"</button>
            {move || log.with(|l| l.as_ref().is_some_and(|l| l.shallow && !l.more))
                .then(|| view! { <p class="muted git-last">"This is a shallow clone: older commits are not on this computer."</p> })}
            {move || log_error.get().map(|e| view! { <p class="git-last git-err">"The commits could not be read. "{e}</p> })}
        </div>
    };

    let roots = Memo::new(move |_| store.config.with(|c| c.roots.clone()));
    // What to call a repository folder; the library's own goes by the library's name.
    let folder_name = move |folder: &str| {
        if !folder.is_empty() {
            return folder.to_string();
        }
        let r = root.get();
        roots.with(|all| all.iter().find(|x| Some(x.id) == r).map(|x| x.name.clone()).unwrap_or_default())
    };
    let chooser = move || {
        let (r, repos) = found.get();
        let (_, folder) = shown.get()?;
        if root.get() != Some(r) || (repos.len() < 2 && folder.is_empty()) {
            return None;
        }
        Some(if repos.len() < 2 {
            view! { <p class="git-folder" title="Repository folder">{icon_view("folder", "")}" "{folder}</p> }.into_any()
        } else {
            view! {
                <select class="git-repo" title="Repository" aria-label="Repository"
                    on:change=move |ev| selected.set(Some((r, event_target_value(&ev))))>
                    {repos.into_iter().map(|p| {
                        let name = folder_name(&p);
                        let here = p == folder;
                        view! { <option value=p selected=here>{name}</option> }
                    }).collect_view()}
                </select>
            }
            .into_any()
        })
    };
    view! {
        <section class="side-section git-panel" id="sec-git">
            <h3 hidden=move || roots.with(|r| r.len() < 2)>"Folder"
                <select class="git-root" title="Folder" aria-label="Folder"
                    on:change=move |ev| picked.set(event_target_value(&ev).parse().ok())>
                    {move || roots.get().into_iter().map(|r| {
                        let id = r.id;
                        view! { <option value=id.to_string() prop:selected=move || root.get() == Some(id)>{r.name.clone()}</option> }
                    }).collect_view()}
                </select>
            </h3>
            <div class="git-body">{chooser}{body}{history}</div>
        </section>
    }
}
