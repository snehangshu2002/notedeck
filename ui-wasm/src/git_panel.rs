//! Source control panel in the sidebar: git status of one library, stage/unstage, diffs,
//! commit, pull/push and the automatic pull/push switch (`src-tauri/src/git.rs`).

use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{GitFile, GitStatus};
use serde_json::json;
use wasm_bindgen::JsValue;

use crate::dialogs::{confirm_box, modal, toast, Btn, ModalSpec};
use crate::state::Current;
use crate::tauri::{invoke, invoke_unit, listen};
use crate::util::{esc, icon_view, toast_err};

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
        cur.or_else(|| roots.first().copied())
    });

    let refresh = move || {
        let Some(r) = root.get_untracked() else {
            status.set(None);
            return;
        };
        seq.update_value(|s| *s += 1);
        let my = seq.get_value();
        spawn_local(async move {
            let res = invoke::<_, GitStatus>("git_status", &json!({"root": r})).await;
            if seq.get_value() != my {
                return;
            }
            match res {
                Ok(s) => {
                    error.set(None);
                    status.set(Some(s));
                }
                Err(e) => {
                    status.set(None);
                    error.set(Some(e));
                }
            }
        });
    };

    Effect::new(move |_| {
        root.track();
        status.set(None);
        error.set(None);
        show_all.set((false, false));
        refresh();
    });

    spawn_local(async move {
        let _ = listen("git-changed", move |p: JsValue| {
            if p.as_f64().map(|v| v as u32) == root.get_untracked() {
                refresh();
            }
        })
        .await;
        let _ = listen("library-changed", move |p: JsValue| {
            if p.as_f64().map(|v| v as u32) == root.get_untracked() {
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
        let Some(r) = root.get_untracked() else { return };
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
                "These files outside this library are staged and would be committed too: {}",
                outside.join(", ")
            );
            if include && !confirm_box("Commit files outside this library?", &question, "Commit them too", false).await {
                busy.set(false);
                return;
            }
            match invoke::<_, String>("git_commit", &json!({"root": r, "message": m.clone(), "includeOutside": include})).await {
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
        let Some(r) = root.get_untracked() else { return };
        spawn_local(async move {
            match invoke::<_, String>("git_diff", &json!({"root": r, "path": f.path, "staged": staged})).await {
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
                            store.open_entry(r, &f.path, None).await;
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
                            let Some(r) = root.get_untracked() else { return };
                            spawn_local(async move {
                                if confirm_box("Discard changes?", &format!("\u{201c}{}\u{201d} goes back to its last staged or committed version. The text it has now is kept in the version history.", f.path), "Discard changes", true).await {
                                    run("", "git_discard", json!({"root": r, "paths": [f.path]}));
                                }
                            });
                        }>{icon_view("undo", "")}</button>
                    })}
                    <button class="icon-btn small" title=if staged { "Unstage" } else { "Stage" } aria-label=if staged { "Unstage" } else { "Stage" } disabled=move || busy.get() on:click=move |_| {
                        let Some(r) = root.get_untracked() else { return };
                        let cmd = if staged { "git_unstage" } else { "git_stage" };
                        run("", cmd, json!({"root": r, "paths": [f3.path.clone()]}));
                    }>{icon_view(if staged { "minus" } else { "plus" }, "")}</button>
                </span>
                <span class=format!("git-letter {}", letter_class(letter)) title=meaning>{letter}</span>
            </li>
        }
    };

    let body = move || {
        let Some(r) = root.get() else {
            return view! { <p class="muted git-empty">"Open a library to use git."</p> }.into_any();
        };
        if let Some(e) = error.get() {
            return view! {
                <div class="git-empty">
                    <p>"The git status could not be read."</p>
                    <p class="git-err">{e}</p>
                    <button class="btn small" on:click=move |_| { error.set(None); refresh() }>"Try again"</button>
                </div>
            }
            .into_any();
        }
        let Some(st) = status.get() else {
            return view! { <p class="muted git-empty">"Loading\u{2026}"</p> }.into_any();
        };
        if !st.is_repo {
            return view! {
                <div class="git-empty">
                    <p class="muted">"This library is not a git repository yet. Create one to keep a history of your changes."</p>
                    <button class="btn small" on:click=move |_| run("", "git_init", json!({"root": r}))>"Create repository"</button>
                </div>
            }
            .into_any();
        }
        let staged: Vec<GitFile> = st.files.iter().filter(|f| f.index != " " && f.index != "?" && !is_conflict(f)).cloned().collect();
        let unstaged: Vec<GitFile> = st.files.iter().filter(|f| f.worktree != " ").cloned().collect();
        let branch = st.branch.clone().unwrap_or_else(|| "No branch".into());
        let sync = match (&st.upstream, st.has_remote) {
            (Some(_), _) if st.ahead == 0 && st.behind == 0 => "Up to date".to_string(),
            (Some(_), _) => [(st.ahead, "to push"), (st.behind, "to pull")]
                .iter()
                .filter(|(n, _)| *n > 0)
                .map(|(n, what)| format!("{n} {what}"))
                .collect::<Vec<_>>()
                .join(", "),
            (None, true) => "Not pushed yet".into(),
            (None, false) => "No remote".into(),
        };
        let about = match &st.upstream {
            Some(u) => format!("Compared with {u} at the last pull or push"),
            None => String::new(),
        };
        let has_remote = st.has_remote;
        let can_pull = st.upstream.is_some();
        let no_remote = "This repository has no remote. Add one with \u{201c}git remote add origin \u{2026}\u{201d} in a terminal.";
        let pull_title = if can_pull { "Get commits from the remote" } else if has_remote { "Push this branch first" } else { no_remote };
        let push_title = if has_remote { "Send commits to the remote" } else { no_remote };
        let auto = st.auto_sync;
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
                <button class="icon-btn small" title="Refresh" aria-label="Refresh" on:click=move |_| refresh()>{icon_view("refresh", "")}</button>
            </div>
            <div class="git-buttons">
                <button class="btn small" title=pull_title disabled=move || busy.get() || !can_pull on:click=move |_| run("Pull", "git_pull", json!({"root": r}))>"Pull"</button>
                <button class="btn small" title=push_title disabled=move || busy.get() || !has_remote on:click=move |_| run("Push", "git_push", json!({"root": r}))>"Push"</button>
            </div>
            <label class="git-auto" hidden=!has_remote title="Fetch, pull and push on a timer. Changes are never committed for you.">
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
                    {format!("Also staged outside this library: {n_outside} file{}", if n_outside == 1 { "" } else { "s" })}
                </p>
            })}
            {(n_staged > 0).then(|| view! {
                <h4 class="git-sub">"Staged "<small>{n_staged}</small>
                    <button class="icon-btn small" title="Unstage all" aria-label="Unstage all" disabled=move || busy.get() on:click=move |_| run("", "git_unstage", json!({"root": r, "paths": []}))>{icon_view("minus", "")}</button>
                </h4>
                {list(staged, true)}
            })}
            {clean.then(|| view! { <p class="git-clean muted">{icon_view("tick", "")}"No changes since the last commit"</p> })}
            {(n_unstaged > 0).then(|| view! {
                <h4 class="git-sub">"Changes "<small>{n_unstaged}</small>
                    <button class="icon-btn small" title="Stage all" aria-label="Stage all" disabled=move || busy.get() on:click=move |_| run("", "git_stage", json!({"root": r, "paths": []}))>{icon_view("plus", "")}</button>
                </h4>
                {list(unstaged, false)}
            })}
        }
        .into_any()
    };

    let roots = Memo::new(move |_| store.config.with(|c| c.roots.clone()));
    view! {
        <section class="side-section git-panel" id="sec-git">
            <h3>"Source control"
                <select class="git-root" title="Library" aria-label="Library" hidden=move || roots.with(|r| r.len() < 2)
                    on:change=move |ev| picked.set(event_target_value(&ev).parse().ok())>
                    {move || roots.get().into_iter().map(|r| {
                        let id = r.id;
                        view! { <option value=id.to_string() prop:selected=move || root.get() == Some(id)>{r.name.clone()}</option> }
                    }).collect_view()}
                </select>
            </h3>
            <div class="git-body">{body}</div>
        </section>
    }
}
