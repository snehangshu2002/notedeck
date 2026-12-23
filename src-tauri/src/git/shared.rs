//! Automatic commits and safe joining for shared folders (`Config::git_auto_commit`).
//!
//! Saved edits are committed, and both sides are joined without touching the working tree: the
//! result is computed with `git merge-tree`, and files only ever change by a fast-forward, which
//! git refuses when it would overwrite something saved meanwhile. Text that both sides changed is
//! joined again word by word; what still clashes is asked about. No conflict marker is ever
//! written into a user file.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use super::*;
use notedeck_types::{MergeFile, MergeQuestion};

/// GitHub refuses larger files.
const MAX_FILE: u64 = 100 * 1024 * 1024;
const MAX_PASSAGES: usize = 10;
const MAX_SHOWN: usize = 500;
/// Words shown before and after a clashing passage.
const AROUND: usize = 6;
/// Stand for the line breaks inside one token; text that has these is not joined by words.
const NEWLINE: char = '\u{1}';
const RETURN: char = '\u{2}';

/// "mine", "theirs" or "both" for each path.
pub(crate) type Choices = HashMap<String, String>;

fn folder(loc: &Loc) -> R<&Path> {
    match loc {
        Loc::Local(dir) => Ok(dir),
        Loc::Remote(..) => Err("This isn't available for libraries opened over SSH".into()),
    }
}

/// Whether the library folder is the top of its own repository, which auto commit needs.
pub(super) fn is_top(loc: &Loc) -> bool {
    matches!(loc, Loc::Local(dir) if dir.join(".git").exists()) && show_prefix(loc).is_ok_and(|p| p.is_empty())
}

/// Commit what is saved, if anything changed.
fn commit_saved(loc: &Loc) -> R<()> {
    let dir = folder(loc)?;
    let st = repo_status(loc)?;
    if st.files.is_empty() {
        return Ok(());
    }
    let mut nested = Vec::new();
    let mut large = Vec::new();
    for f in &st.files {
        if f.path.ends_with('/') {
            nested.push(f.path.trim_end_matches('/').to_string());
        } else if dir.join(&f.path).symlink_metadata().is_ok_and(|m| m.is_file() && m.len() > MAX_FILE) {
            large.push(f.path.clone());
        }
    }
    if !large.is_empty() {
        return Err(format!("Nothing was committed: GitHub does not take files over 100 MB. Move these out of the folder: {}", name_list(&large)));
    }
    if !nested.is_empty() {
        return Err(format!("Nothing was committed: these folders are Git repositories of their own: {}", name_list(&nested)));
    }
    let mut args = vec!["add", "-A", "--", "."];
    args.extend(OWN_EXCLUDES);
    run_ok(loc, Mode::Auto, &args)?;
    let staged = run_ok(loc, Mode::ReadOnly, &["diff", "--cached", "--name-only", "-z", "--no-renames", "--ignore-submodules=dirty"])?;
    let mut names = staged.split_terminator('\0');
    let Some(first) = names.next() else { return Ok(()) };
    let first = first.rsplit('/').next().unwrap_or(first);
    let message = match names.count() {
        0 => format!("Edit {first}"),
        n => format!("Edit {first} and {n} more"),
    };
    run_ok(loc, Mode::Auto, &["commit", "-q", "-m", &message]).map_err(identity_help).map(drop)
}

fn identity_help(error: String) -> String {
    let low = error.to_lowercase();
    if ["tell me who you are", "identity unknown", "auto-detect email", "empty ident"].iter().any(|s| low.contains(s)) {
        "Git does not know your name and email yet. Set them with `git config --global user.name` and `user.email`.".into()
    } else {
        error
    }
}

/// One sync of a shared folder. `ask` gets the question when the two sides clash.
pub(super) fn round(loc: &Loc, keeper: &Keeper, pulled: &mut bool, ask: &mut Option<MergeQuestion>) -> R<Option<String>> {
    let st = repo_status(loc)?;
    if !st.is_repo || !st.has_remote {
        return Ok(None);
    }
    check_idle(loc)?;
    if st.upstream.is_none() {
        return Ok(None);
    }
    check_auto_config(loc)?;
    commit_saved(loc)?;
    let fetch = run(loc, Mode::Auto, &["fetch", "--quiet", "--upload-pack=git-upload-pack", "--no-recurse-submodules"])?;
    if !fetch.ok {
        return Err(format!("Fetch failed: {}", last_lines(&fetch.stderr)));
    }
    catch_up(loc, keeper, pulled, ask)
}

/// Bring what was fetched into the folder, then send what is ours.
fn catch_up(loc: &Loc, keeper: &Keeper, pulled: &mut bool, ask: &mut Option<MergeQuestion>) -> R<Option<String>> {
    let st = repo_status(loc)?;
    if st.behind > 0 {
        let Some((head, upstream)) = st.head.clone().zip(st.upstream_head.clone()) else { return Ok(None) };
        let target = if st.ahead == 0 {
            upstream
        } else {
            match join_sides(loc, &head, &upstream, None)? {
                Joined::Commit(commit) => commit,
                Joined::Ask(question) => {
                    let first = question.files.first().map(|f| f.path.clone()).unwrap_or_default();
                    *ask = Some(question);
                    return Err(format!("You and someone else changed the same text in {first}. Press Choose."));
                }
            }
        };
        *pulled = true;
        // Refused when a file was saved meanwhile: the next round commits it first.
        if !fast_forward(loc, keeper, &target)? {
            return Ok(None);
        }
    }
    let sent = send(loc)?;
    Ok(match (st.behind > 0, sent) {
        (true, true) => Some("Received and sent changes".into()),
        (true, false) => Some("Received changes".into()),
        (false, true) => Some("Sent your changes".into()),
        (false, false) => None,
    })
}

fn fast_forward(loc: &Loc, keeper: &Keeper, target: &str) -> R<bool> {
    keep_before_pull(loc, keeper)?;
    let out = run(loc, Mode::Auto, &["merge", "--ff-only", "--no-autostash", "-q", target])?;
    if out.ok {
        return Ok(true);
    }
    let later = ["would be overwritten", "not possible to fast-forward", "local changes", "would lose untracked"];
    let low = out.stderr.to_lowercase();
    if later.iter().any(|s| low.contains(s)) {
        Ok(false)
    } else {
        Err(format!("Cannot update the files: {}", last_lines(&out.stderr)))
    }
}

/// Push what is ahead. `false` if there was nothing, or the other person was faster.
fn send(loc: &Loc) -> R<bool> {
    let st = repo_status(loc)?;
    if st.ahead == 0 || st.behind > 0 {
        return Ok(false);
    }
    let hook = git_paths(loc, Mode::User, &["hooks/pre-push"])?;
    if test_paths(loc, true, &hook)?.contains(&true) {
        return Err("Push by hand: auto-sync doesn't run this repository's pre-push hook".into());
    }
    let out = run(loc, Mode::Auto, &["push", "--receive-pack=git-receive-pack", "--recurse-submodules=no"])?;
    if out.ok {
        Ok(true)
    } else if ["fetch first", "non-fast-forward"].iter().any(|s| out.stderr.contains(s)) {
        Ok(false)
    } else {
        Err(format!("Push failed: {}", last_lines(&out.stderr)))
    }
}

/// Answer the question `asked`. Returns a new question if that one is no longer current
/// (nothing is joined then). Edits elsewhere meanwhile don't matter: the clash is the same.
pub(super) fn answer(loc: &Loc, keeper: &Keeper, asked: &MergeQuestion, choices: &Choices) -> R<Option<MergeQuestion>> {
    check_idle(loc)?;
    check_auto_config(loc)?;
    commit_saved(loc)?;
    let st = repo_status(loc)?;
    let Some((now_head, now_upstream)) = st.head.zip(st.upstream_head) else { return Ok(None) };
    if st.ahead == 0 || st.behind == 0 {
        return Ok(None);
    }
    let mut current = now_head == asked.head && now_upstream == asked.upstream;
    if !current && shown_whole(asked) {
        current = matches!(join_sides(loc, &now_head, &now_upstream, None)?, Joined::Ask(now) if now.files == asked.files);
    }
    match join_sides(loc, &now_head, &now_upstream, current.then_some(choices))? {
        Joined::Ask(question) => Ok(Some(question)),
        Joined::Commit(_) if !current => Ok(None),
        Joined::Commit(commit) => {
            if !fast_forward(loc, keeper, &commit)? {
                return Err("A file changed while joining. Please try again.".into());
            }
            // A failed push is tried again by the next round.
            let _ = send(loc);
            Ok(None)
        }
    }
}

/// Whether the user saw everything that clashes, so that an equal question means the same.
fn shown_whole(q: &MergeQuestion) -> bool {
    let whole = |s: &String| s.chars().count() <= MAX_SHOWN;
    q.files.iter().all(|f| f.kind == "text" && f.passages.len() < MAX_PASSAGES && f.passages.iter().all(|(m, t)| whole(m) && whole(t)))
}

enum Joined {
    /// A commit of both sides, ready to fast-forward to.
    Commit(String),
    Ask(MergeQuestion),
}

/// The three versions of a clashing path, as (mode, blob): base, mine, theirs.
type Stages = [Option<(String, String)>; 3];

/// What a path becomes: (mode, blob), or removed.
type Entry = Option<(String, String)>;

fn join_sides(loc: &Loc, head: &str, upstream: &str, choices: Option<&Choices>) -> R<Joined> {
    let out = run(loc, Mode::Auto, &["merge-tree", "--write-tree", "-z", "--messages", head, upstream])?;
    if !out.ok && out.code != Some(1) {
        return Err(if out.stderr.contains("usage:") || out.stderr.contains("unknown") {
            "Joining changes needs Git 2.38 or newer. Please update Git.".into()
        } else {
            format!("Cannot join the changes: {}", last_lines(&out.stderr))
        });
    }
    let mut records = out.stdout.split('\0');
    let tree = records.next().unwrap_or_default().to_string();
    commit_id(&tree)?;
    let mut clashes: BTreeMap<String, Stages> = BTreeMap::new();
    if !out.ok {
        for record in records.take_while(|r| !r.is_empty()) {
            let Some((info, path)) = record.split_once('\t') else { continue };
            let mut fields = info.split(' ');
            let (Some(mode), Some(id), Some(stage)) = (fields.next(), fields.next(), fields.next()) else { continue };
            let Some(i) = stage.parse::<usize>().ok().filter(|i| (1..=3).contains(i)) else { continue };
            clashes.entry(path.to_string()).or_default()[i - 1] = Some((mode.to_string(), id.to_string()));
        }
        if clashes.is_empty() {
            return Err("Git cannot join these changes. Pull in a terminal and sort them out there.".into());
        }
    }

    let mut entries: Vec<(String, Entry)> = Vec::new();
    let mut unsolved = Vec::new();
    let mut taken = Vec::new();
    for (path, [base, mine, theirs]) in clashes {
        // Some clashes (rename against rename) store text with conflict markers as a side:
        // take each side's own file where it has one.
        let own = |commit: &str, stage: Option<(String, String)>| -> R<Entry> {
            Ok(match stage {
                Some((mode, id)) => Some((mode, rev(loc, &format!("{commit}:{path}"))?.unwrap_or(id))),
                None => None,
            })
        };
        let (mine, theirs) = (own(head, mine)?, own(upstream, theirs)?);
        let choice = choices.and_then(|c| c.get(&path)).map(String::as_str);
        let choice = choice.filter(|c| matches!(*c, "mine" | "theirs" | "both"));
        let (Some(m), Some(t)) = (&mine, &theirs) else {
            if mine.is_none() && theirs.is_none() {
                entries.push((path, None));
                continue;
            }
            let kind = if mine.is_none() { "deleted by me" } else { "deleted by them" };
            match choice {
                Some("mine") => entries.push((path, mine)),
                Some("theirs") => entries.push((path, theirs)),
                Some(_) => entries.push((path, mine.or(theirs))),
                None => unsolved.push(MergeFile { path, kind: kind.into(), passages: Vec::new() }),
            }
            continue;
        };
        let mode = match &base {
            Some((b, _)) if *b == m.0 => t.0.clone(),
            _ => m.0.clone(),
        };
        let text = |e: &(String, String)| -> R<Option<String>> {
            if !e.0.starts_with("100") {
                return Ok(None);
            }
            let bytes = blob(loc, &e.1)?;
            Ok(String::from_utf8(bytes).ok().filter(|s| !s.contains(['\0', NEWLINE, RETURN])))
        };
        let base_text = match &base {
            Some(b) => text(b)?,
            None => Some(String::new()),
        };
        if let (Some(b), Some(m_text), Some(t_text)) = (base_text, text(m)?, text(t)?) {
            let parts = word_merge(&b, &m_text, &t_text)?;
            let clash = parts.iter().any(|p| matches!(p, Part::Clash(..)));
            match choice {
                None if clash => unsolved.push(MergeFile { path, kind: "text".into(), passages: passages(&parts) }),
                _ => {
                    let id = store(loc, assemble(&parts, choice.unwrap_or("both")).as_bytes())?;
                    entries.push((path, Some((mode, id))));
                }
            }
        } else {
            match choice {
                Some("mine") => entries.push((path, mine)),
                Some("theirs") => entries.push((path, theirs)),
                Some(_) => {
                    let other = other_name(loc, &tree, &path, &taken)?;
                    taken.push(other.clone());
                    entries.push((path, mine));
                    entries.push((other, theirs));
                }
                None => unsolved.push(MergeFile { path, kind: "binary".into(), passages: Vec::new() }),
            }
        }
    }
    if !unsolved.is_empty() {
        return Ok(Joined::Ask(MergeQuestion { head: head.into(), upstream: upstream.into(), files: unsolved }));
    }

    let tree = if entries.is_empty() { tree } else { rewrite(loc, &tree, &entries)? };
    let commit = run_ok(loc, Mode::Auto, &["commit-tree", &tree, "-p", head, "-p", upstream, "-m", "Join changes"]).map_err(identity_help)?;
    Ok(Joined::Commit(commit.trim().to_string()))
}

/// "name (other copy).ext", not in the tree and not on disk.
fn other_name(loc: &Loc, tree: &str, path: &str, taken: &[String]) -> R<String> {
    let dir = folder(loc)?;
    let (parent, name) = path.rsplit_once('/').map_or(("", path), |(p, n)| (p, n));
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let slash = if parent.is_empty() { "" } else { "/" };
    let mut n = 1;
    loop {
        let number = if n == 1 { String::new() } else { format!(" {n}") };
        let other = format!("{parent}{slash}{stem} (other copy{number}){ext}");
        if !taken.contains(&other) && dir.join(&other).symlink_metadata().is_err() && rev(loc, &format!("{tree}:{other}"))?.is_none() {
            return Ok(other);
        }
        n += 1;
    }
}

/// A folder outside the library for scratch files.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> R<Scratch> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("notedeck-join-{}-{n}-{nanos}", std::process::id()));
        fs::create_dir(&dir).map_err(|e| format!("Cannot make a temporary folder: {e}"))?;
        Ok(Scratch(dir))
    }

    fn file(&self, name: &str, bytes: &[u8]) -> R<String> {
        let path = self.0.join(name);
        fs::write(&path, bytes).map_err(|e| format!("Cannot write a temporary file: {e}"))?;
        Ok(path.to_string_lossy().into_owned())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Add `bytes` to the repository as they are.
fn store(loc: &Loc, bytes: &[u8]) -> R<String> {
    let scratch = Scratch::new()?;
    let file = scratch.file("blob", bytes)?;
    Ok(run_ok(loc, Mode::Auto, &["hash-object", "-w", "--no-filters", "--", &file])?.trim().to_string())
}

/// `tree` with these paths replaced or removed, built in an index of its own.
fn rewrite(loc: &Loc, tree: &str, entries: &[(String, Entry)]) -> R<String> {
    let dir = folder(loc)?.to_path_buf();
    let scratch = Scratch::new()?;
    let index = scratch.0.join("index");
    let git = |args: &[&str]| -> R<String> {
        let mut cmd = local_git(&dir, Mode::Auto, args);
        cmd.env("GIT_INDEX_FILE", &index);
        let out = command_output(cmd, NO_GIT).map(decoded)?;
        if out.ok {
            Ok(out.stdout)
        } else {
            Err(format!("Cannot join the changes: {}", last_lines(&out.stderr)))
        }
    };
    git(&["read-tree", tree])?;
    // Removals first: a file may take the place of a folder.
    for (path, _) in entries.iter().filter(|e| e.1.is_none()) {
        git(&["update-index", "--force-remove", "--", path])?;
    }
    for (path, entry) in entries {
        if let Some((mode, id)) = entry {
            git(&["update-index", "--add", "--replace", "--cacheinfo", &format!("{mode},{id},{path}")])?;
        }
    }
    Ok(git(&["write-tree"])?.trim().to_string())
}

/// One token per line: a word with the blanks after it, leading blanks, or a line break.
fn to_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut blank = false;
    let mut open = false;
    for c in text.chars() {
        let is_blank = matches!(c, ' ' | '\t' | '\r');
        // A line break ends a token and is one itself; so does a word after blanks.
        if open && (c == '\n' || (blank && !is_blank)) {
            out.push('\n');
        }
        match c {
            '\n' => {
                out.push(NEWLINE);
                out.push('\n');
            }
            '\r' => out.push(RETURN),
            c => out.push(c),
        }
        open = c != '\n';
        blank = is_blank;
    }
    if open {
        out.push('\n');
    }
    out
}

fn from_tokens(tokens: &str) -> String {
    tokens.chars().filter(|c| *c != '\n').map(|c| match c {
        NEWLINE => '\n',
        RETURN => '\r',
        c => c,
    }).collect()
}

/// A piece of the word-by-word merge, as token lines.
#[derive(Debug, PartialEq)]
enum Part {
    Same(String),
    Clash(String, String),
}

fn word_merge(base: &str, mine: &str, theirs: &str) -> R<Vec<Part>> {
    let scratch = Scratch::new()?;
    scratch.file("base", to_tokens(base).as_bytes())?;
    scratch.file("mine", to_tokens(mine).as_bytes())?;
    scratch.file("theirs", to_tokens(theirs).as_bytes())?;
    // Longer than any row of `=` in the text, which could pass for the middle marker.
    let longest = |s: &str| s.split(|c| c != '=').map(str::len).max().unwrap_or(0);
    let marker = [base, mine, theirs].map(longest).into_iter().max().unwrap_or(0).max(7) + 1;
    let size = format!("--marker-size={marker}");
    let args = ["-c", "merge.conflictstyle=merge", "merge-file", "-p", &size, "-L", "mine", "-L", "base", "-L", "theirs", "mine", "base", "theirs"];
    let out = command_output(local_git(&scratch.0, Mode::Auto, &args), NO_GIT).map(decoded)?;
    // The exit code is the number of conflicts; 255 is an error.
    if !out.code.is_some_and(|c| (0..=127).contains(&c)) {
        return Err(format!("Cannot join the changes: {}", last_lines(&out.stderr)));
    }
    let (start, middle, end) = (format!("{} mine", "<".repeat(marker)), "=".repeat(marker), format!("{} theirs", ">".repeat(marker)));
    let mut parts = Vec::new();
    let mut same = String::new();
    let mut clash: Option<(String, String, bool)> = None;
    for line in out.stdout.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        match &mut clash {
            None if bare == start => {
                parts.push(Part::Same(std::mem::take(&mut same)));
                clash = Some(Default::default());
            }
            None => same.push_str(&line.replace('\r', "")),
            Some((_, _, second)) if bare == middle => *second = true,
            Some((m, t, _)) if bare == end => {
                parts.push(Part::Clash(std::mem::take(m), std::mem::take(t)));
                clash = None;
            }
            Some((m, t, second)) => if *second { t } else { m }.push_str(&line.replace('\r', "")),
        }
    }
    parts.push(Part::Same(same));
    Ok(parts)
}

/// The text with each clashing passage replaced by the chosen side.
fn assemble(parts: &[Part], choice: &str) -> String {
    let mut out = String::new();
    for part in parts {
        match part {
            Part::Same(s) => out.push_str(&from_tokens(s)),
            Part::Clash(mine, theirs) => {
                let (mine, theirs) = (from_tokens(mine), from_tokens(theirs));
                match choice {
                    "mine" => out.push_str(&mine),
                    "theirs" => out.push_str(&theirs),
                    _ => {
                        out.push_str(&mine);
                        // Two words must not grow together.
                        let blank = |c: Option<char>| c.is_none_or(char::is_whitespace);
                        if !blank(mine.chars().last()) && !blank(theirs.chars().next()) {
                            out.push(' ');
                        }
                        out.push_str(&theirs);
                    }
                }
            }
        }
    }
    out
}

/// The clashing passages with a few words around them, shortened for display.
fn passages(parts: &[Part]) -> Vec<(String, String)> {
    let same = |i: usize| match parts.get(i) {
        Some(Part::Same(s)) => s.split_inclusive('\n').collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    let short = |s: String| {
        if s.chars().count() <= MAX_SHOWN {
            s
        } else {
            s.chars().take(MAX_SHOWN).chain(['\u{2026}']).collect()
        }
    };
    parts
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let Part::Clash(mine, theirs) = p else { return None };
            let before = i.checked_sub(1).map(same).unwrap_or_default();
            let before = from_tokens(&before[before.len().saturating_sub(AROUND)..].concat());
            let after = from_tokens(&same(i + 1).into_iter().take(AROUND).collect::<String>());
            let show = |side: &str| short(format!("{before}{}{after}", from_tokens(side)));
            Some((show(mine), show(theirs)))
        })
        .take(MAX_PASSAGES)
        .collect()
}

/// The open question of a shared folder, if any.
#[tauri::command]
pub fn git_question(app: AppHandle, root: u32) -> Option<MergeQuestion> {
    app.state::<GitSync>().questions.lock().unwrap_or_else(|e| e.into_inner()).get(&root).cloned()
}

/// Answer it. Returns the new question if the files changed meanwhile.
#[tauri::command]
pub async fn git_answer(app: AppHandle, root: u32, asked: MergeQuestion, choices: Choices) -> R<Option<MergeQuestion>> {
    with_loc(app, root, None, move |app, _, loc| {
        let on = app.state::<AppState>().config.lock().unwrap_or_else(|e| e.into_inner()).git_auto_commit.contains(&root);
        if !on || !is_top(loc) {
            return Err("Committing by itself is turned off for this folder".into());
        }
        let keeper = keeper(&app.state::<AppState>(), root)?;
        let result = answer(loc, &keeper, &asked, &choices);
        tell_history(app, &keeper);
        if let Ok(question) = &result {
            let sync = app.state::<GitSync>();
            let mut open = sync.questions.lock().unwrap_or_else(|e| e.into_inner());
            match question {
                Some(q) => open.insert(root, q.clone()),
                None => open.remove(&root),
            };
            if question.is_none() {
                sync.last.lock().unwrap_or_else(|e| e.into_inner()).remove(&root);
            }
        }
        changed(app, root);
        let _ = app.emit("library-changed", root);
        result
    })
    .await
}

#[cfg(test)]
mod tests;
