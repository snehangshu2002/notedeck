//! Git source control for a library: status, diffs, stage/unstage, commit, pull and push,
//! plus optional automatic pull/push on a timer (never automatic commits).
//!
//! It runs the installed `git`, so the user's config, credentials and SSH keys apply. For SSH
//! libraries git runs on the server (`ssh host 'cd <folder> && git …'`); commits made there
//! carry the local git identity, so co-authors sharing a server account stay distinct.
//!
//! A library's own `.git/config` is untrusted (it may arrive with a shared or downloaded
//! folder), so every call has a [`Mode`]. Reading (which happens by itself) runs no program
//! named by the repository. Auto-sync runs no hooks and refuses a repository whose config names
//! other programs. What the user clicks (stage, discard, commit, pull, push) behaves as in a
//! terminal: that leaves the repository's hooks, filters, merge drivers, credential helpers,
//! signing program, submodule settings and `remote.*.uploadpack`/`receivepack` able to run
//! commands, so those buttons are only as safe as running git in that folder.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, State};

use crate::remote::shell_quote;
use crate::state::{AppState, Loc};
use notedeck_types::{GitFile, GitStatus};

type R<T> = Result<T, String>;

/// Shortest allowed auto-sync interval.
const MIN_INTERVAL: u32 = 15;
/// What git prints (LC_ALL=C) when it cannot re-apply the edits it stashed for a pull.
const AUTOSTASH_CONFLICT: &str = "Applying autostash resulted in conflicts";
const MAX_DIFF: usize = 400_000;
/// Keeps reading a diff from running external diff or textconv programs, or a submodule's config.
const DIFF_FLAGS: [&str; 3] = ["--no-ext-diff", "--no-textconv", "--ignore-submodules=dirty"];
/// NoteDeck's own files, which "stage all" and "commit all" leave alone. `meta.json` and
/// `sidecars/` are the user's data and are not listed.
const OWN_EXCLUDES: [&str; 6] = [
    ":(exclude,glob)**/.notedeck/index.db",
    ":(exclude,glob)**/.notedeck/index.db-wal",
    ":(exclude,glob)**/.notedeck/index.db-shm",
    ":(exclude,glob)**/.notedeck/index.db-journal",
    ":(exclude,glob)**/.notedeck/trash/**",
    ":(exclude,glob)**/.notedeck/collab/**",
];
/// Files in the git dir that show an unfinished operation.
const OPERATIONS: [(&str, &str); 7] = [
    ("rebase-merge", "A rebase"),
    ("rebase-apply", "A rebase or `git am`"),
    ("MERGE_HEAD", "A merge"),
    ("CHERRY_PICK_HEAD", "A cherry-pick"),
    ("REVERT_HEAD", "A revert"),
    ("sequencer", "A cherry-pick or revert"),
    ("BISECT_LOG", "A bisect"),
];
/// The commands `git lfs install` writes; safe to keep when they come from the repository.
const LFS_COMMANDS: [(&str, &str); 5] = [
    ("clean", "git-lfs clean -- %f"),
    ("smudge", "git-lfs smudge -- %f"),
    ("smudge", "git-lfs smudge --skip -- %f"),
    ("process", "git-lfs filter-process"),
    ("process", "git-lfs filter-process --skip"),
];

#[derive(Default)]
pub struct GitSync {
    /// One git operation at a time per library.
    locks: Mutex<HashMap<u32, Arc<Mutex<()>>>>,
    /// Outcome of the last automatic sync per library: (ok, message, unix time).
    last: Mutex<HashMap<u32, (bool, String, i64)>>,
}

impl GitSync {
    fn lock_for(&self, root: u32) -> Arc<Mutex<()>> {
        self.locks.lock().unwrap_or_else(|e| e.into_inner()).entry(root).or_default().clone()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// Looking at the repository: nothing it configures may run, and nothing is written.
    ReadOnly,
    /// Fetch, pull and push done by auto-sync, with nobody watching.
    Auto,
    /// Something the user asked for: hooks, filters and helpers work as in a terminal.
    User,
}

struct Out {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// The full argument list and environment of one git call.
fn invocation(mode: Mode, args: &[&str]) -> (Vec<String>, Vec<(&'static str, &'static str)>) {
    let mut argv = vec!["--no-pager", "-c", "core.fsmonitor=false", "-c", "protocol.ext.allow=never"];
    let mut env = vec![("GIT_TERMINAL_PROMPT", "0"), ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"), ("LC_ALL", "C")];
    match mode {
        Mode::ReadOnly => {
            argv.extend(["--no-optional-locks", "-c", "core.hooksPath=/dev/null"]);
            // A promisor remote could otherwise make a mere diff fetch missing objects.
            env.extend([("GIT_ALLOW_PROTOCOL", "none"), ("GIT_NO_LAZY_FETCH", "1")]);
        }
        Mode::Auto => {
            argv.extend(["-c", "core.hooksPath=/dev/null"]);
            env.extend([("GIT_ASKPASS", ""), ("GIT_ALLOW_PROTOCOL", "file:http:https:ssh")]);
        }
        Mode::User => {}
    }
    argv.extend_from_slice(args);
    (argv.into_iter().map(str::to_string).collect(), env)
}

fn output_of(mut cmd: Command, what: &str) -> R<Out> {
    let out = cmd.output().map_err(|e| format!("{what} ({e})"))?;
    Ok(Out {
        ok: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

fn local_git(dir: &PathBuf, mode: Mode, args: &[&str]) -> R<Out> {
    let (argv, env) = invocation(mode, args);
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(argv).envs(env);
    // Tests must not depend on the developer's own git config.
    #[cfg(test)]
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    crate::sftp::hide_window(&mut cmd);
    output_of(cmd, "Cannot run git. Is git installed?")
}

/// The shell line that runs git in folder `base` on a server.
fn remote_script(base: &str, mode: Mode, args: &[&str]) -> String {
    let (argv, env) = invocation(mode, args);
    let env: Vec<String> = env.iter().map(|(k, v)| format!("{k}={}", shell_quote(v))).collect();
    let argv: Vec<String> = argv.iter().map(|a| shell_quote(a)).collect();
    format!("cd {} && {} git {}", shell_quote(base), env.join(" "), argv.join(" "))
}

/// The shell line that prints 1 or 0 for `test <flag>` on each path, relative to `base`.
fn remote_test_script(base: &str, flag: &str, paths: &[String]) -> String {
    let each = format!("for p; do if test {flag} \"$p\"; then echo 1; else echo 0; fi; done");
    let paths: Vec<String> = paths.iter().map(|p| shell_quote(p)).collect();
    format!("cd {} && sh -c {} sh {}", shell_quote(base), shell_quote(&each), paths.join(" "))
}

fn ssh(lib: &crate::remote::RemoteLib, script: String) -> R<Out> {
    let mut cmd = lib.target.command();
    cmd.arg(&lib.target.dest).arg(script);
    let out = output_of(cmd, "Cannot run ssh")?;
    if out.code == Some(255) && out.stderr.contains("ssh") {
        return Err(crate::sftp::explain_ssh_error(&out.stderr));
    }
    Ok(out)
}

/// Run git in the library folder (here or on the server).
fn run(loc: &Loc, mode: Mode, args: &[&str]) -> R<Out> {
    match loc {
        Loc::Local(dir) => local_git(dir, mode, args),
        Loc::Remote(lib) => ssh(lib, remote_script(&lib.base()?, mode, args)),
    }
}

fn run_ok(loc: &Loc, mode: Mode, args: &[&str]) -> R<String> {
    let out = run(loc, mode, args)?;
    if out.ok {
        return Ok(out.stdout);
    }
    // Some failures ("nothing to commit") are only explained on stdout.
    let msg = if out.stderr.trim().is_empty() { last_lines(&out.stdout) } else { out.stderr.trim().to_string() };
    Err(if msg.is_empty() { format!("git {} failed", args.first().unwrap_or(&"")) } else { msg })
}

fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

/// The object a ref points at, if it exists.
fn rev(loc: &Loc, name: &str) -> R<Option<String>> {
    let out = run(loc, Mode::ReadOnly, &["rev-parse", "-q", "--verify", name])?;
    Ok(out.ok.then(|| out.stdout.trim().to_string()))
}

/// Where files of the git dir are, relative to the library folder.
fn git_paths(loc: &Loc, mode: Mode, names: &[&str]) -> R<Vec<String>> {
    let mut args = vec!["rev-parse"];
    for n in names {
        args.extend(["--git-path", n]);
    }
    Ok(run_ok(loc, mode, &args)?.lines().map(str::to_string).collect())
}

/// Whether each path exists, or with `executable` is a program git would run.
fn test_paths(loc: &Loc, executable: bool, paths: &[String]) -> R<Vec<bool>> {
    match loc {
        Loc::Local(dir) => Ok(paths
            .iter()
            .map(|p| {
                let p = dir.join(p);
                if !executable {
                    return p.exists();
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                }
                #[cfg(not(unix))]
                p.is_file()
            })
            .collect()),
        Loc::Remote(lib) => {
            let flag = if executable { "-x" } else { "-e" };
            let out = ssh(lib, remote_test_script(&lib.base()?, flag, paths))?;
            let found: Vec<bool> = out.stdout.lines().map(|l| l.trim() == "1").collect();
            if !out.ok || found.len() != paths.len() {
                return Err(format!("Cannot check the repository on the server: {}", last_lines(&out.stderr)));
            }
            Ok(found)
        }
    }
}

/// Entries matching `pattern` that come from the repository's own config (local and worktree
/// scope, includes followed), as opposed to the user's global and system config.
fn repo_config(loc: &Loc, pattern: &str) -> R<Vec<(String, String)>> {
    let mut out = run(loc, Mode::ReadOnly, &["config", "--show-scope", "-z", "--get-regexp", pattern])?;
    let mut scoped = true;
    if !out.ok && out.stderr.contains("unknown option") {
        out = run(loc, Mode::ReadOnly, &["config", "--local", "--includes", "-z", "--get-regexp", pattern])?;
        scoped = false;
    }
    // Exit code 1 means nothing matched.
    if !out.ok && out.code != Some(1) {
        return Err(format!("Cannot read the repository config: {}", last_lines(&out.stderr)));
    }
    let mut records = out.stdout.split_terminator('\0');
    let mut found = Vec::new();
    while let Some(first) = records.next() {
        let entry = if scoped {
            let Some(entry) = records.next() else { break };
            if first != "local" && first != "worktree" {
                continue;
            }
            entry
        } else {
            first
        };
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        found.push((key.to_string(), value.to_string()));
    }
    Ok(found)
}

/// `filter.<name>.<var>` split into name and var (the name may itself contain dots).
fn filter_key(key: &str) -> Option<(&str, &str)> {
    key.strip_prefix("filter.")?.rsplit_once('.')
}

fn is_lfs_command(var: &str, value: &str) -> bool {
    value.is_empty() || LFS_COMMANDS.contains(&(var, value))
}

/// `-c` options that switch off the content filters the repository defines.
fn overrides_for(config: &[(String, String)]) -> R<Vec<String>> {
    let mut names = std::collections::BTreeSet::new();
    for (key, value) in config {
        match filter_key(key) {
            Some((name, var)) if !is_lfs_command(var, value) => names.insert(name),
            // Git LFS runs its configured extensions from inside its own, trusted, filter.
            None if key.starts_with("lfs.extension.") => names.insert("lfs"),
            _ => false,
        };
    }
    let mut args = Vec::new();
    for name in names {
        if name.contains('=') {
            return Err(format!("This repository defines a filter named \"{name}\", which NoteDeck cannot switch off"));
        }
        for setting in ["clean=", "smudge=", "process=", "required=false"] {
            args.push("-c".to_string());
            args.push(format!("filter.{name}.{setting}"));
        }
    }
    Ok(args)
}

/// Needed by whatever reads worktree files (status and unstaged diffs run clean filters).
fn filter_overrides(loc: &Loc) -> R<Vec<String>> {
    overrides_for(&repo_config(loc, r"^(filter\..*\.(clean|smudge|process)|lfs\.extension\..*\.(clean|smudge))$")?)
}

/// Whether a repository setting would make an unattended fetch, pull or push run a program.
fn runs_a_program(key: &str, value: &str) -> bool {
    if let Some((_, var)) = filter_key(key) {
        return !is_lfs_command(var, value);
    }
    if key.starts_with("credential.") {
        // A bare name is one of git's installed helpers; "!cmd", paths and arguments are not.
        return !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    }
    if key.starts_with("submodule.") {
        return value.starts_with('!');
    }
    true
}

/// Refuse to sync unattended when the repository's config names programs. Switching filters off
/// instead would corrupt the files a checkout writes.
fn check_auto_config(loc: &Loc) -> R<()> {
    let pattern = concat!(
        r"^(filter\..*\.(clean|smudge|process)|merge\..*\.driver|credential\.(.*\.)?helper",
        r"|gpg\.(.*\.)?program|gpg\.ssh\.defaultkeycommand|core\.alternaterefscommand",
        r"|gc\.recentobjectshook|remote\..*\.vcs|submodule\..*\.update|hook\..*\.command",
        r"|lfs\.extension\..*\.(clean|smudge)|lfs\.customtransfer\..*\.path)$"
    );
    match repo_config(loc, pattern)?.iter().find(|(k, v)| runs_a_program(k, v)) {
        Some((key, _)) => Err(format!(
            "Auto pull & push is off for this repository: its git config sets {key}, which runs a program. \
             Pull and Push by hand still work."
        )),
        None => Ok(()),
    }
}

/// The unfinished operations in the repository, as indexes into `OPERATIONS`.
fn operations(loc: &Loc) -> R<Vec<usize>> {
    let paths = git_paths(loc, Mode::ReadOnly, &OPERATIONS.map(|o| o.0))?;
    let found = test_paths(loc, false, &paths)?;
    Ok((0..found.len()).filter(|i| found[*i]).collect())
}

/// Files with merge conflicts anywhere in the repository, relative to its top folder.
fn unmerged(loc: &Loc) -> R<Vec<String>> {
    let raw = run_ok(loc, Mode::ReadOnly, &["ls-files", "-u", "-z", "--full-name", "--", ":/"])?;
    let mut files: Vec<String> =
        raw.split_terminator('\0').filter_map(|l| l.split_once('\t')).map(|(_, p)| p.to_string()).collect();
    files.dedup();
    Ok(files)
}

fn name_list(names: &[String]) -> String {
    let mut s = names.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > 8 {
        s.push_str(&format!(" and {} more", names.len() - 8));
    }
    s
}

/// Pulling on top of someone's half-finished rebase or merge would lose their work.
fn check_idle(loc: &Loc) -> R<()> {
    if let Some(i) = operations(loc)?.first() {
        return Err(format!("{} is in progress in this repository. Finish or abort it first; nothing was changed.", OPERATIONS[*i].1));
    }
    let files = unmerged(loc)?;
    if !files.is_empty() {
        return Err(format!(
            "There are unresolved conflicts in {}. Resolve and stage them first; nothing was changed.",
            name_list(&files)
        ));
    }
    Ok(())
}

/// `-c user.name=… -c user.email=…` from the local git config, so commits made on a server
/// are signed with your own name.
fn identity_args(app: &AppHandle, loc: &Loc) -> Vec<String> {
    // Local repositories: let git pick the identity (repo config, includeIf rules, ...).
    if matches!(loc, Loc::Local(_)) {
        return Vec::new();
    }
    let id = crate::collab::identity(&app.state::<crate::collab::Collab>());
    let mut v = Vec::new();
    if !id.name.is_empty() {
        v.push("-c".into());
        v.push(format!("user.name={}", id.name));
    }
    if !id.email.is_empty() {
        v.push("-c".into());
        v.push(format!("user.email={}", id.email));
    }
    v
}

/// The index database, trash and relay socket folder in a `.notedeck` folder at any depth.
fn is_own_file(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts.iter().enumerate().any(|(i, p)| {
        *p == ".notedeck"
            && match &parts[i + 1..] {
                [f] => matches!(*f, "index.db" | "index.db-wal" | "index.db-shm" | "index.db-journal"),
                [d, ..] => matches!(*d, "trash" | "collab"),
                [] => false,
            }
    })
}

/// Parse `git status --porcelain=v1 -z -b` (paths relative to the library folder: callers
/// pass `--relative`-style paths via the `prefix` that `rev-parse --show-prefix` gave).
pub fn parse_status(raw: &str, prefix: &str) -> (Option<String>, Option<String>, u32, u32, Vec<GitFile>) {
    let mut branch = None;
    let mut upstream = None;
    let (mut ahead, mut behind) = (0, 0);
    let mut files = Vec::new();
    let mut parts = raw.split('\0').filter(|s| !s.is_empty());
    while let Some(entry) = parts.next() {
        if let Some(head) = entry.strip_prefix("## ") {
            // "main...origin/main [ahead 1, behind 2]" | "No commits yet on main" | "HEAD (no branch)"
            let (names, counts) = match head.find(" [") {
                Some(i) => (&head[..i], &head[i + 2..head.len().saturating_sub(1)]),
                None => (head, ""),
            };
            let names = names.strip_prefix("No commits yet on ").unwrap_or(names);
            match names.split_once("...") {
                Some((b, u)) => {
                    branch = Some(b.to_string());
                    upstream = Some(u.to_string());
                }
                None => branch = Some(names.to_string()),
            }
            for c in counts.split(", ") {
                if let Some(n) = c.strip_prefix("ahead ") {
                    ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = c.strip_prefix("behind ") {
                    behind = n.parse().unwrap_or(0);
                }
            }
            continue;
        }
        if entry.len() < 4 {
            continue;
        }
        let x = entry[..1].to_string();
        let y = entry[1..2].to_string();
        let path = &entry[3..];
        let orig = if x == "R" || x == "C" { parts.next().map(|s| s.to_string()) } else { None };
        let Some(rel) = path.strip_prefix(prefix) else { continue };
        // NoteDeck's own files show only when already staged: those will be committed.
        let mut y = y;
        if is_own_file(rel) {
            if x == " " || x == "?" {
                continue;
            }
            y = " ".to_string();
        }
        files.push(GitFile {
            path: rel.to_string(),
            index: x,
            worktree: y,
            orig: orig.and_then(|o| o.strip_prefix(prefix).map(str::to_string)),
        });
    }
    (branch, upstream, ahead, behind, files)
}

/// The library's folder inside the repository ("" at the top, else ending in `/`).
fn show_prefix(loc: &Loc) -> R<String> {
    Ok(run_ok(loc, Mode::ReadOnly, &["rev-parse", "--show-prefix"])?.trim_end_matches(['\r', '\n']).to_string())
}

/// Staged files outside the library folder, relative to the repository's top folder.
fn outside_staged(loc: &Loc, prefix: &str) -> R<Vec<String>> {
    if prefix.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec!["-c", "diff.relative=false", "diff", "--cached", "--name-only", "-z", "--no-renames"];
    args.extend(DIFF_FLAGS);
    let raw = run_ok(loc, Mode::ReadOnly, &args)?;
    Ok(raw.split_terminator('\0').filter(|p| !p.starts_with(prefix)).map(str::to_string).collect())
}

/// What git says about the library (without the auto-sync fields).
fn repo_status(loc: &Loc) -> R<GitStatus> {
    let mut st = GitStatus::default();
    let inside = run(loc, Mode::ReadOnly, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.ok || inside.stdout.trim() != "true" {
        return Ok(st);
    }
    st.is_repo = true;
    let prefix = show_prefix(loc)?;
    let overrides = filter_overrides(loc)?;
    let mut args = refs(&overrides);
    args.extend(["status", "--porcelain=v1", "-z", "-b", "--untracked-files=all", "--ignore-submodules=dirty", "--", "."]);
    let raw = run_ok(loc, Mode::ReadOnly, &args)?;
    let (branch, upstream, ahead, behind, files) = parse_status(&raw, &prefix);
    st.branch = branch;
    st.upstream = upstream;
    st.ahead = ahead;
    st.behind = behind;
    st.files = files;
    st.has_remote = !run_ok(loc, Mode::ReadOnly, &["remote"]).unwrap_or_default().trim().is_empty();
    st.outside_staged = outside_staged(loc, &prefix)?;
    Ok(st)
}

fn status_of(app: &AppHandle, root: u32, loc: &Loc) -> R<GitStatus> {
    let auto = app.state::<AppState>().config.lock().unwrap_or_else(|e| e.into_inner()).git_auto_sync.contains(&root);
    let last = app.state::<GitSync>().last.lock().unwrap_or_else(|e| e.into_inner()).get(&root).cloned();
    let mut st = repo_status(loc)?;
    st.auto_sync = auto;
    st.last_sync = last.as_ref().map(|l| l.1.clone());
    st.last_sync_ok = last.as_ref().map(|l| l.0).unwrap_or(true);
    st.last_sync_at = last.as_ref().map(|l| l.2).unwrap_or(0);
    Ok(st)
}

async fn with_loc<T: Send + 'static>(app: AppHandle, root: u32, f: impl FnOnce(&AppHandle, &Loc) -> R<T> + Send + 'static) -> R<T> {
    tauri::async_runtime::spawn_blocking(move || {
        let loc = app.state::<AppState>().loc(root)?;
        let lock = app.state::<GitSync>().lock_for(root);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        f(&app, &loc)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn changed(app: &AppHandle, root: u32) {
    let _ = app.emit("git-changed", root);
}

fn check_paths(paths: &[String]) -> R<()> {
    for p in paths {
        crate::remote::rel_parts(p)?;
        if p.starts_with('-') {
            return Err("Invalid path".into());
        }
    }
    Ok(())
}

/// Pathspecs for exactly these paths. As they are, git takes `*`, `?` and `[` in a file name as
/// wildcards, so discarding `a[1].md` would also discard `a1.md`.
fn literal(paths: &[String]) -> Vec<String> {
    paths.iter().map(|p| format!(":(literal){p}")).collect()
}

fn diff(loc: &Loc, path: &str, staged: bool) -> R<String> {
    let spec = format!(":(literal){path}");
    let overrides = if staged { Vec::new() } else { filter_overrides(loc)? };
    let diff_args = |extra: &[&'static str]| {
        let mut args = refs(&overrides);
        args.extend(["diff", "--no-color"]);
        args.extend(DIFF_FLAGS);
        args.extend_from_slice(extra);
        args
    };
    let mut args = diff_args(if staged { &["--cached"] } else { &[] });
    args.extend(["--", &spec]);
    let mut out = run_ok(loc, Mode::ReadOnly, &args)?;
    if out.trim().is_empty() && !staged {
        let untracked = run_ok(loc, Mode::ReadOnly, &["ls-files", "--others", "--exclude-standard", "--", &spec])?;
        if !untracked.trim().is_empty() {
            let mut args = diff_args(&["--no-index"]);
            args.extend(["--", "/dev/null", path]);
            // Exit code 1 means "differences found" here.
            out = run(loc, Mode::ReadOnly, &args)?.stdout;
        }
    }
    if out.len() > MAX_DIFF {
        let mut cut = MAX_DIFF;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("\n… (diff truncated)\n");
    }
    Ok(out)
}

/// Stage `paths`, or with none everything in the library.
fn stage(loc: &Loc, paths: &[String]) -> R<()> {
    let specs = literal(paths);
    let mut args = vec!["add", "-A", "--"];
    if paths.is_empty() {
        args.push(".");
        args.extend(OWN_EXCLUDES);
    } else {
        args.extend(refs(&specs));
    }
    run_ok(loc, Mode::User, &args).map(drop)
}

fn unstage(loc: &Loc, paths: &[String]) -> R<()> {
    let specs = literal(paths);
    let paths = if paths.is_empty() { vec!["."] } else { refs(&specs) };
    // With no commit yet there is no HEAD to restore from.
    let mut args = if rev(loc, "HEAD")?.is_some() {
        vec!["restore", "--staged", "--"]
    } else {
        vec!["rm", "--cached", "-r", "-f", "-q", "--"]
    };
    args.extend(paths);
    run_ok(loc, Mode::User, &args).map(drop)
}

fn discard(loc: &Loc, paths: &[String]) -> R<()> {
    let specs = literal(paths);
    let mut args = vec!["restore", "--"];
    args.extend(refs(&specs));
    run_ok(loc, Mode::User, &args).map(drop)
}

/// Commit what is staged; with nothing staged in the library, commit every change in it.
fn commit(loc: &Loc, identity: &[String], message: &str, include_outside: bool) -> R<String> {
    if !include_outside {
        let outside = outside_staged(loc, &show_prefix(loc)?)?;
        if !outside.is_empty() {
            return Err(format!(
                "Files outside this library are also staged and would be committed: {}. Nothing was committed.",
                name_list(&outside)
            ));
        }
    }
    let mut args = vec!["diff", "--cached", "--quiet"];
    args.extend(DIFF_FLAGS);
    args.extend(["--", "."]);
    if run(loc, Mode::ReadOnly, &args)?.ok {
        stage(loc, &[])?;
    }
    let mut args = refs(identity);
    args.extend(["commit", "-q", "-m", message]);
    run_ok(loc, Mode::User, &args)?;
    let head = run_ok(loc, Mode::ReadOnly, &["log", "-1", "--no-show-signature", "--format=%h %s"]).unwrap_or_default();
    Ok(head.trim().to_string())
}

#[tauri::command]
pub async fn git_status(app: AppHandle, root: u32) -> R<GitStatus> {
    with_loc(app, root, move |app, loc| status_of(app, root, loc)).await
}

/// Diff of one file: staged (`index`) or unstaged changes; untracked files show as all new.
#[tauri::command]
pub async fn git_diff(app: AppHandle, root: u32, path: String, staged: bool) -> R<String> {
    check_paths(std::slice::from_ref(&path))?;
    with_loc(app, root, move |_, loc| diff(loc, &path, staged)).await
}

#[tauri::command]
pub async fn git_stage(app: AppHandle, root: u32, paths: Vec<String>) -> R<()> {
    check_paths(&paths)?;
    with_loc(app, root, move |app, loc| {
        stage(loc, &paths)?;
        changed(app, root);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn git_unstage(app: AppHandle, root: u32, paths: Vec<String>) -> R<()> {
    check_paths(&paths)?;
    with_loc(app, root, move |app, loc| {
        unstage(loc, &paths)?;
        changed(app, root);
        Ok(())
    })
    .await
}

/// Throw away unstaged changes of tracked files (untracked files are left alone).
#[tauri::command]
pub async fn git_discard(app: AppHandle, root: u32, paths: Vec<String>) -> R<()> {
    check_paths(&paths)?;
    if paths.is_empty() {
        return Err("Choose the files to discard".into());
    }
    with_loc(app, root, move |app, loc| {
        discard(loc, &paths)?;
        changed(app, root);
        Ok(())
    })
    .await
}

/// Commit what is staged; with nothing staged, commit every change (like most editors).
/// Files staged outside the library are only committed with `include_outside`.
#[tauri::command]
pub async fn git_commit(app: AppHandle, root: u32, message: String, include_outside: Option<bool>) -> R<String> {
    let message = message.trim().to_string();
    if message.is_empty() {
        return Err("Write a commit message".into());
    }
    with_loc(app, root, move |app, loc| {
        let head = commit(loc, &identity_args(app, loc), &message, include_outside == Some(true));
        changed(app, root);
        head
    })
    .await
}

/// Pull with rebase, keeping uncommitted edits (autostash), and report truthfully where the
/// repository ends up: git exits 0 even when putting the edits back conflicts.
fn pull(loc: &Loc, mode: Mode, identity: &[String]) -> R<String> {
    check_idle(loc)?;
    let head = rev(loc, "HEAD")?;
    let stash = rev(loc, "refs/stash")?;
    let mut args = refs(identity);
    args.extend(["pull", "--rebase", "--autostash", "--no-edit"]);
    if mode == Mode::Auto {
        args.extend(["--upload-pack=git-upload-pack", "--no-recurse-submodules"]);
    }
    let out = run(loc, mode, &args)?;
    let mut clashed = out.stdout.contains(AUTOSTASH_CONFLICT) || out.stderr.contains(AUTOSTASH_CONFLICT);
    if out.ok {
        return match autostash_left(loc, &stash, clashed)? {
            Some(kept) => Err(format!("The pull went through, but your uncommitted edits clash with it{kept}")),
            None => Ok(first_line(&out.stdout, "Up to date")),
        };
    }

    let why = last_lines(&out.stderr);
    // Abort only a rebase that this pull started: check_idle saw none before it.
    if operations(loc)?.iter().any(|i| OPERATIONS[*i].0.starts_with("rebase-")) && !out.stderr.contains("already a rebase-") {
        let abort = run(loc, mode, &["rebase", "--abort"])?;
        if !abort.ok {
            return Err(format!(
                "Pull failed: {why}. Undoing it failed too ({}), so the repository is still mid-rebase; \
                 run `git rebase --abort` there.",
                last_lines(&abort.stderr)
            ));
        }
        clashed |= abort.stdout.contains(AUTOSTASH_CONFLICT) || abort.stderr.contains(AUTOSTASH_CONFLICT);
    }
    if let Some(kept) = autostash_left(loc, &stash, clashed)? {
        return Err(format!("Pull failed: {why}. Putting your uncommitted edits back then clashed{kept}"));
    }

    let mut state = Vec::new();
    if let Some(i) = operations(loc)?.first() {
        state.push(format!("{} is in progress", OPERATIONS[*i].1.to_lowercase()));
    }
    let now = rev(loc, "HEAD")?;
    if now != head {
        let short = |h: &Option<String>| h.as_deref().map_or("none".to_string(), |h| h.chars().take(7).collect());
        state.push(format!("HEAD moved from {} to {}", short(&head), short(&now)));
    }
    if rev(loc, "refs/stash")? != stash {
        state.push("there is a new entry in `git stash`".to_string());
    }
    if !unmerged(loc)?.is_empty() {
        state.push("there are unresolved conflicts".to_string());
    }
    Err(if state.is_empty() {
        format!("Pull failed (your files are unchanged): {why}")
    } else {
        format!("Pull failed: {why}. Check the repository: {}.", state.join("; "))
    })
}

/// If re-applying the autostash conflicted, say where the edits are now. The stash is never
/// popped or dropped here.
fn autostash_left(loc: &Loc, before: &Option<String>, reported: bool) -> R<Option<String>> {
    let now = rev(loc, "refs/stash")?;
    let added = now != *before
        && now.is_some()
        && run_ok(loc, Mode::ReadOnly, &["log", "-1", "--no-show-signature", "--format=%s", "refs/stash"])?
            .trim()
            .ends_with("autostash");
    if !reported && !added {
        return Ok(None);
    }
    let files = unmerged(loc)?;
    let hash: String = now.unwrap_or_default().chars().take(7).collect();
    // Git can also fail to apply the stash without writing any conflict.
    Ok(Some(if files.is_empty() {
        format!(". They could not be put back; they are kept in `git stash` (stash@{{0}}, {hash}).")
    } else {
        format!(
            " in: {}. Those files now hold conflict markers. Your edits are also kept in `git stash` \
             (stash@{{0}}, {hash}); once the files are resolved and staged, run `git stash drop`.",
            name_list(&files)
        )
    }))
}

fn push(loc: &Loc, mode: Mode, has_upstream: bool) -> R<String> {
    let mut args = vec!["push"];
    if mode == Mode::Auto {
        args.extend(["--receive-pack=git-receive-pack", "--recurse-submodules=no"]);
    }
    if !has_upstream {
        args.extend(["-u", "origin", "HEAD"]);
    }
    let out = run(loc, mode, &args)?;
    if out.ok {
        Ok(first_line(&out.stderr, "Pushed"))
    } else {
        Err(format!("Push failed: {}", last_lines(&out.stderr)))
    }
}

fn first_line(s: &str, fallback: &str) -> String {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(fallback).to_string()
}

fn last_lines(s: &str) -> String {
    let lines: Vec<&str> = s.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("hint:")).collect();
    let n = lines.len();
    lines[n.saturating_sub(3)..].join(" ")
}

#[tauri::command]
pub async fn git_pull(app: AppHandle, root: u32) -> R<String> {
    with_loc(app, root, move |app, loc| {
        let r = pull(loc, Mode::User, &identity_args(app, loc));
        changed(app, root);
        let _ = app.emit("library-changed", root);
        r
    })
    .await
}

#[tauri::command]
pub async fn git_push(app: AppHandle, root: u32) -> R<String> {
    with_loc(app, root, move |app, loc| {
        let st = repo_status(loc)?;
        let r = push(loc, Mode::User, st.upstream.is_some());
        changed(app, root);
        r
    })
    .await
}

#[tauri::command]
pub async fn git_init(app: AppHandle, root: u32) -> R<()> {
    with_loc(app, root, move |app, loc| {
        run_ok(loc, Mode::User, &["init", "-q"])?;
        changed(app, root);
        Ok(())
    })
    .await
}

/// Turn automatic pull/push on or off for a library, and set the interval (seconds, all libraries).
#[tauri::command]
pub fn git_set_auto(app: AppHandle, state: State<AppState>, root: u32, enabled: bool, interval: Option<u32>) -> R<()> {
    {
        let mut c = state.config.lock().unwrap_or_else(|e| e.into_inner());
        c.git_auto_sync.retain(|r| *r != root);
        if enabled {
            c.git_auto_sync.push(root);
        }
        if let Some(i) = interval {
            c.git_sync_interval = i.clamp(MIN_INTERVAL, 24 * 3600);
        }
    }
    state.save_config()?;
    changed(&app, root);
    Ok(())
}

/// One automatic sync: fetch, then pull if behind (rebasing local commits if both sides
/// moved) and push if ahead. Uncommitted edits are kept (autostash) and never committed.
/// `pulled` is set once a pull has been tried, which may have changed files even if it failed.
fn auto_sync(loc: &Loc, identity: &[String], pulled: &mut bool) -> R<Option<String>> {
    let st = repo_status(loc)?;
    if !st.is_repo || !st.has_remote {
        return Ok(None);
    }
    // Before looking for the upstream: a rebase detaches HEAD, which has none.
    check_idle(loc)?;
    if st.upstream.is_none() {
        return Ok(None);
    }
    check_auto_config(loc)?;
    let fetch = run(loc, Mode::Auto, &["fetch", "--quiet", "--upload-pack=git-upload-pack", "--no-recurse-submodules"])?;
    if !fetch.ok {
        return Err(format!("Fetch failed: {}", last_lines(&fetch.stderr)));
    }
    let commits = |n: u32| format!("{n} commit{}", if n == 1 { "" } else { "s" });
    let st = repo_status(loc)?;
    let mut did = Vec::new();
    if st.behind > 0 {
        *pulled = true;
        pull(loc, Mode::Auto, identity)?;
        did.push(format!("pulled {}", commits(st.behind)));
    }
    let st = repo_status(loc)?;
    if st.ahead > 0 && st.behind == 0 {
        // With hooks off a pre-push hook (Git LFS uploads its files there) would be skipped.
        // Asked in user mode, which is the one that sees the repository's hooks folder.
        let hook = git_paths(loc, Mode::User, &["hooks/pre-push"])?;
        if test_paths(loc, true, &hook)?.contains(&true) {
            let done = did.first().map(|d| format!("{d}; ")).unwrap_or_default();
            return Err(format!(
                "{done}{} to push with the Push button: auto-sync doesn't run this repository's pre-push hook",
                commits(st.ahead)
            ));
        }
        push(loc, Mode::Auto, true)?;
        did.push(format!("pushed {}", commits(st.ahead)));
    }
    Ok((!did.is_empty()).then(|| did.join(", ")))
}

fn auto_sync_once(app: &AppHandle, root: u32) -> R<Option<String>> {
    let loc = app.state::<AppState>().loc(root)?;
    let lock = app.state::<GitSync>().lock_for(root);
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut pulled = false;
    let result = auto_sync(&loc, &identity_args(app, &loc), &mut pulled);
    if pulled {
        let _ = app.emit("library-changed", root);
    }
    result
}

pub fn start_auto_sync(app: AppHandle) {
    std::thread::spawn(move || {
        let mut next: HashMap<u32, Instant> = HashMap::new();
        loop {
            std::thread::sleep(Duration::from_secs(3));
            let (roots, interval) = {
                let st = app.state::<AppState>();
                let c = st.config.lock().unwrap_or_else(|e| e.into_inner());
                (c.git_auto_sync.clone(), c.git_sync_interval.max(MIN_INTERVAL))
            };
            next.retain(|r, _| roots.contains(r));
            for root in roots {
                let due = next.get(&root).is_none_or(|t| Instant::now() >= *t);
                if !due {
                    continue;
                }
                next.insert(root, Instant::now() + Duration::from_secs(interval as u64));
                let result = auto_sync_once(&app, root);
                let now = crate::db::now();
                let entry = match result {
                    Ok(Some(msg)) => Some((true, msg, now)),
                    Ok(None) => None,
                    Err(e) => Some((false, e, now)),
                };
                {
                    let sync = app.state::<GitSync>();
                    let mut last = sync.last.lock().unwrap_or_else(|e| e.into_inner());
                    match entry {
                        Some(entry) => {
                            last.insert(root, entry);
                        }
                        // In sync again: an earlier failure no longer applies.
                        None => last.retain(|r, l| *r != root || l.0),
                    }
                }
                changed(&app, root);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_status() {
        let raw = "## main...origin/main [ahead 2, behind 1]\0 M notes/a.md\0A  new.md\0?? draft.tex\0R  b.md\0old b.md\0";
        let (branch, up, ahead, behind, files) = parse_status(raw, "");
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(up.as_deref(), Some("origin/main"));
        assert_eq!((ahead, behind), (2, 1));
        let got: Vec<(&str, &str, &str)> = files.iter().map(|f| (f.path.as_str(), f.index.as_str(), f.worktree.as_str())).collect();
        assert_eq!(got, [("notes/a.md", " ", "M"), ("new.md", "A", " "), ("draft.tex", "?", "?"), ("b.md", "R", " ")]);
        assert_eq!(files[3].orig.as_deref(), Some("old b.md"));
    }

    #[test]
    fn parses_new_repo_and_strips_prefix() {
        let (branch, up, a, b, files) = parse_status("## No commits yet on main\0?? lib/x.md\0?? other/y.md\0", "lib/");
        assert_eq!(branch.as_deref(), Some("main"));
        assert!(up.is_none());
        assert_eq!((a, b), (0, 0));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "x.md");
    }

    #[test]
    fn rejects_option_like_paths() {
        assert!(check_paths(&["-rf".into()]).is_err());
        assert!(check_paths(&["../x".into()]).is_err());
        assert!(check_paths(&["a/b.md".into()]).is_ok());
    }

    #[test]
    fn builds_the_remote_command_line() {
        let script = remote_script("/srv/it's here", Mode::ReadOnly, &["status", "--", "a b;$(x)'.md"]);
        assert!(script.starts_with(r"cd '/srv/it'\''s here' && GIT_TERMINAL_PROMPT='0' GIT_SSH_COMMAND='ssh -o BatchMode=yes' LC_ALL='C' "), "{script}");
        assert!(script.contains("GIT_ALLOW_PROTOCOL='none' GIT_NO_LAZY_FETCH='1' git '--no-pager' '-c' 'core.fsmonitor=false' '-c' 'protocol.ext.allow=never' '--no-optional-locks' '-c' 'core.hooksPath=/dev/null' 'status'"), "{script}");
        assert!(script.ends_with(r"'--' 'a b;$(x)'\''.md'"), "{script}");
        let auto = remote_script("/x", Mode::Auto, &["fetch"]);
        assert!(auto.contains("GIT_ASKPASS='' GIT_ALLOW_PROTOCOL='file:http:https:ssh' git"), "{auto}");
        assert!(auto.contains("'core.hooksPath=/dev/null' 'fetch'") && !auto.contains("optional-locks"), "{auto}");
        let user = remote_script("/x", Mode::User, &["commit"]);
        assert!(!user.contains("hooksPath") && !user.contains("ALLOW_PROTOCOL") && !user.contains("ASKPASS"), "{user}");
        assert!(user.contains("core.fsmonitor=false") && user.contains("protocol.ext.allow=never"), "{user}");
        assert_eq!(
            remote_test_script("/x", "-e", &["../.git/MERGE_HEAD".into(), "a'b".into()]),
            r#"cd '/x' && sh -c 'for p; do if test -e "$p"; then echo 1; else echo 0; fi; done' sh '../.git/MERGE_HEAD' 'a'\''b'"#
        );
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn overrides_only_non_standard_filters() {
        let lfs = pairs(&[
            ("filter.lfs.clean", "git-lfs clean -- %f"),
            ("filter.lfs.smudge", "git-lfs smudge --skip -- %f"),
            ("filter.lfs.process", "git-lfs filter-process"),
        ]);
        assert!(overrides_for(&lfs).unwrap().is_empty());
        let args = overrides_for(&pairs(&[("filter.a.b.clean", "evil")])).unwrap();
        assert!(args.contains(&"filter.a.b.clean=".to_string()) && args.contains(&"filter.a.b.required=false".to_string()));
        let ext = overrides_for(&pairs(&[("lfs.extension.x.clean", "evil")])).unwrap();
        assert!(ext.contains(&"filter.lfs.process=".to_string()));
        assert!(overrides_for(&pairs(&[("filter.a=b.smudge", "evil")])).is_err());
    }

    #[test]
    fn knows_which_settings_run_programs() {
        for (k, v) in [
            ("filter.lfs.clean", "git-lfs clean -- %f; evil"),
            ("merge.x.driver", "evil"),
            ("credential.helper", "!evil"),
            ("credential.https://x.y.helper", "/tmp/evil"),
            ("credential.helper", "store --file=x"),
            ("gpg.program", "evil"),
            ("gpg.ssh.program", "evil"),
            ("remote.origin.vcs", "evil"),
            ("submodule.s.update", "!evil"),
        ] {
            assert!(runs_a_program(k, v), "{k}={v}");
        }
        for (k, v) in [
            ("filter.lfs.clean", "git-lfs clean -- %f"),
            ("credential.helper", ""),
            ("credential.helper", "manager-core"),
            ("submodule.s.update", "rebase"),
        ] {
            assert!(!runs_a_program(k, v), "{k}={v}");
        }
    }

    #[test]
    fn recognises_notedeck_files() {
        for p in [".notedeck/index.db", "a/.notedeck/index.db-wal", ".notedeck/trash/1-x/y.md", ".notedeck/collab/s"] {
            assert!(is_own_file(p), "{p}");
        }
        for p in [".notedeck/meta.json", ".notedeck/sidecars/a.notes.md", "index.db", "trash/x", ".notedeck/index.db.bak"] {
            assert!(!is_own_file(p), "{p}");
        }
        let (.., files) = parse_status("## main\0?? .notedeck/index.db\0AM .notedeck/index.db-wal\0D  .notedeck/index.db-shm\0", "");
        let got: Vec<(&str, &str)> = files.iter().map(|f| (f.index.as_str(), f.worktree.as_str())).collect();
        assert_eq!(got, [("A", " "), ("D", " ")]);
    }

    /// A temporary folder, removed when dropped.
    struct Tmp(PathBuf);

    impl Tmp {
        fn new() -> Tmp {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("nd-git-{}-{n}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Tmp(dir)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Plain git, as typed in a terminal (without the user's own config).
    fn try_git(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .output()
            .unwrap()
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = try_git(dir, args);
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn write(dir: &std::path::Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn read(dir: &std::path::Path, rel: &str) -> String {
        std::fs::read_to_string(dir.join(rel)).unwrap()
    }

    fn configure(dir: &std::path::Path) {
        for (k, v) in [("user.name", "t"), ("user.email", "t@t"), ("core.autocrlf", "false"), ("commit.gpgsign", "false")] {
            git(dir, &["config", k, v]);
        }
    }

    fn save(dir: &std::path::Path, rel: &str, text: &str) {
        write(dir, rel, text);
        git(dir, &["add", "-f", "--", rel]);
        git(dir, &["commit", "-q", "-m", rel]);
    }

    fn repo(dir: &std::path::Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
        git(dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        configure(dir);
    }

    /// A bare remote and two clones of it, each with `f` and `g` committed.
    fn pair() -> (Tmp, PathBuf, PathBuf, PathBuf) {
        let t = Tmp::new();
        let (bare, a, b) = (t.0.join("remote.git"), t.0.join("a"), t.0.join("b"));
        std::fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "-q", "--bare"]);
        git(&bare, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        repo(&a);
        save(&a, "f", "one\n");
        save(&a, "g", "one\n");
        git(&a, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(&a, &["push", "-q", "-u", "origin", "main"]);
        git(&t.0, &["clone", "-q", "-c", "core.autocrlf=false", bare.to_str().unwrap(), "b"]);
        configure(&b);
        (t, bare, a, b)
    }

    fn head(dir: &std::path::Path) -> String {
        git(dir, &["rev-parse", "HEAD"])
    }

    /// `main` and `other` change `f` differently; `main` is checked out.
    fn diverge(dir: &std::path::Path) {
        git(dir, &["checkout", "-q", "-b", "other"]);
        save(dir, "f", "other\n");
        git(dir, &["checkout", "-q", "main"]);
        save(dir, "f", "main\n");
    }

    #[test]
    fn pull_refuses_during_a_rebase_and_leaves_it() {
        let (_t, _bare, a, _b) = pair();
        diverge(&a);
        assert!(!try_git(&a, &["rebase", "other"]).status.success());
        let before = (head(&a), read(&a, "f"));
        let loc = Loc::Local(a.clone());
        let err = pull(&loc, Mode::User, &[]).unwrap_err();
        assert!(err.contains("rebase") && err.contains("nothing was changed"), "{err}");
        let err = auto_sync(&loc, &[], &mut false).unwrap_err();
        assert!(err.contains("rebase"), "{err}");
        assert!(a.join(".git/rebase-merge").exists() || a.join(".git/rebase-apply").exists());
        assert_eq!((head(&a), read(&a, "f")), before);
    }

    #[test]
    fn pull_refuses_during_a_merge_also_in_a_linked_worktree() {
        let (t, _bare, a, _b) = pair();
        diverge(&a);
        let linked = t.0.join("linked");
        git(&a, &["worktree", "add", "-q", "-b", "side", linked.to_str().unwrap(), "main"]);
        for dir in [&a, &linked] {
            assert!(!try_git(dir, &["merge", "other"]).status.success());
            let before = read(dir, "f");
            let err = pull(&Loc::Local(dir.clone()), Mode::User, &[]).unwrap_err();
            assert!(err.contains("merge") && err.contains("nothing was changed"), "{err}");
            assert_eq!(read(dir, "f"), before);
            git(dir, &["rev-parse", "--verify", "MERGE_HEAD"]);
        }
    }

    #[test]
    fn conflicting_pull_is_undone() {
        let (_t, _bare, a, b) = pair();
        save(&b, "f", "theirs\n");
        git(&b, &["push", "-q"]);
        save(&a, "f", "mine\n");
        write(&a, "g", "uncommitted\n");
        let before = head(&a);
        let err = pull(&Loc::Local(a.clone()), Mode::User, &[]).unwrap_err();
        assert!(err.contains("your files are unchanged"), "{err}");
        assert_eq!(head(&a), before);
        assert_eq!((read(&a, "f"), read(&a, "g")), ("mine\n".into(), "uncommitted\n".into()));
        assert!(!a.join(".git/rebase-merge").exists() && !a.join(".git/rebase-apply").exists());
        assert!(git(&a, &["stash", "list"]).is_empty());
    }

    #[test]
    fn autostash_conflict_is_an_error_and_nothing_is_pushed() {
        // With a local commit the pull rebases; without one it fast-forwards.
        for local_commit in [true, false] {
            let (_t, bare, a, b) = pair();
            save(&b, "f", "theirs\n");
            git(&b, &["push", "-q"]);
            if local_commit {
                save(&a, "g", "local\n");
            }
            write(&a, "f", "my edit\n");
            let remote_before = head(&bare);
            let loc = Loc::Local(a.clone());
            let mut pulled = false;
            let err = auto_sync(&loc, &[], &mut pulled).unwrap_err();
            assert!(pulled && err.contains("The pull went through") && err.contains("in: f.") && err.contains("git stash"), "{err}");
            assert!(git(&a, &["stash", "show", "-p"]).contains("+my edit"));
            assert_eq!(head(&bare), remote_before);
            let err = auto_sync(&loc, &[], &mut false).unwrap_err();
            assert!(err.contains("unresolved conflicts in f"), "{err}");
            assert_eq!(head(&bare), remote_before);
        }
    }

    #[test]
    fn auto_sync_pulls_and_pushes() {
        let (_t, bare, a, b) = pair();
        save(&b, "f", "theirs\n");
        git(&b, &["push", "-q"]);
        save(&a, "g", "mine\n");
        write(&a, "f.new", "uncommitted\n");
        let done = auto_sync(&Loc::Local(a.clone()), &[], &mut false).unwrap();
        assert_eq!(done.as_deref(), Some("pulled 1 commit, pushed 1 commit"));
        assert_eq!(head(&bare), head(&a));
    }

    #[test]
    fn auto_sync_refuses_a_credential_helper_command() {
        let (_t, bare, a, b) = pair();
        save(&b, "f", "theirs\n");
        git(&b, &["push", "-q"]);
        // Through an include, which counts as the repository's own config.
        write(&a, ".git/extra", "[credential]\n\thelper = \"!evil\"\n");
        git(&a, &["config", "include.path", "extra"]);
        let remote_main = git(&a, &["rev-parse", "origin/main"]);
        let err = auto_sync(&Loc::Local(a.clone()), &[], &mut false).unwrap_err();
        assert!(err.contains("credential.helper") && err.contains("by hand"), "{err}");
        // Refused before fetching.
        assert_eq!(git(&a, &["rev-parse", "origin/main"]), remote_main);
        assert_ne!(head(&a), head(&bare));
    }

    #[cfg(unix)]
    fn script(path: &std::path::Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn auto_sync_leaves_pushing_to_the_user_when_there_is_a_pre_push_hook() {
        let (t, bare, a, b) = pair();
        save(&b, "f", "theirs\n");
        git(&b, &["push", "-q"]);
        save(&a, "lib/x", "mine\n");
        // A relative hooks folder, seen from a library in a subfolder.
        git(&a, &["config", "core.hooksPath", "hooks"]);
        let marker = t.0.join("hook-ran");
        script(&a.join("hooks/pre-push"), &format!("touch '{}'", marker.display()));
        let remote_before = head(&bare);
        let loc = Loc::Local(a.join("lib"));
        let mut pulled = false;
        let err = auto_sync(&loc, &[], &mut pulled).unwrap_err();
        assert!(pulled && err.starts_with("pulled 1 commit; 1 commit to push with the Push button"), "{err}");
        assert_eq!(read(&a, "f"), "theirs\n");
        assert_eq!(head(&bare), remote_before);
        assert!(!marker.exists());
        push(&loc, Mode::User, true).unwrap();
        assert!(marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn reading_runs_nothing_the_repository_names() {
        let t = Tmp::new();
        let a = t.0.join("a");
        repo(&a);
        save(&a, ".gitattributes", "*.txt filter=evil\n*.doc diff=evil\n");
        save(&a, "x.txt", "one\n");
        save(&a, "y.doc", "one\n");
        let marks = t.0.join("marks");
        std::fs::create_dir_all(&marks).unwrap();
        let tool = |name: &str, then: &str| {
            let p = t.0.join(name);
            script(&p, &format!("touch '{}'\n{then}", marks.join(name).display()));
            p.to_str().unwrap().to_string()
        };
        git(&a, &["config", "core.fsmonitor", &tool("fsmonitor", "")]);
        git(&a, &["config", "filter.evil.clean", &tool("clean", "cat")]);
        git(&a, &["config", "diff.external", &tool("external", "")]);
        git(&a, &["config", "diff.evil.textconv", &tool("textconv", "cat \"$1\"")]);
        script(&a.join(".git/hooks/post-index-change"), &format!("touch '{}'", marks.join("hook").display()));
        let dirty = |n: usize| {
            write(&a, "x.txt", &"x\n".repeat(n));
            write(&a, "y.doc", &"y\n".repeat(n));
            write(&a, "new.txt", &"n\n".repeat(n));
        };
        let ran = || {
            let mut v: Vec<String> =
                std::fs::read_dir(&marks).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            v.sort();
            v
        };
        let clear = || ran().iter().for_each(|n| std::fs::remove_file(marks.join(n)).unwrap());

        // Plain git does run all of them here.
        clear();
        dirty(3);
        git(&a, &["status"]);
        git(&a, &["diff"]);
        git(&a, &["diff", "--no-ext-diff"]);
        assert_eq!(ran(), ["clean", "external", "fsmonitor", "hook", "textconv"]);

        clear();
        dirty(5);
        let loc = Loc::Local(a.clone());
        assert_eq!(repo_status(&loc).unwrap().files.len(), 3);
        for path in ["x.txt", "y.doc", "new.txt"] {
            assert!(!diff(&loc, path, false).unwrap().is_empty(), "{path}");
            diff(&loc, path, true).unwrap();
        }
        assert_eq!(ran(), [""; 0]);

        // The same through the command line used on a server.
        let overrides = filter_overrides(&loc).unwrap();
        for command in [&["status", "--porcelain"][..], &["diff", "--no-ext-diff", "--no-textconv"]] {
            let mut args = refs(&overrides);
            args.extend_from_slice(command);
            let out = Command::new("sh")
                .arg("-c")
                .arg(remote_script(a.to_str().unwrap(), Mode::ReadOnly, &args))
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success() && !out.stdout.is_empty());
        }
        assert_eq!(ran(), [""; 0]);
        let found = Command::new("sh")
            .arg("-c")
            .arg(remote_test_script(a.to_str().unwrap(), "-e", &[".git/HEAD".into(), "no such".into()]))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&found.stdout), "1\n0\n");
    }

    const OWN: [&str; 6] = [
        ".notedeck/index.db",
        ".notedeck/index.db-wal",
        ".notedeck/index.db-shm",
        ".notedeck/trash/1-old.md",
        ".notedeck/collab/relay",
        "deep/.notedeck/index.db",
    ];
    const DATA: [&str; 3] = [".notedeck/meta.json", ".notedeck/sidecars/a.md.notes.md", "a.md"];

    #[test]
    fn stage_all_and_commit_all_leave_notedeck_files_alone() {
        // In a library that is a subfolder, with and without .notedeck being ignored.
        for ignore in ["", ".notedeck\n", "index.db\ntrash/\n"] {
            let t = Tmp::new();
            repo(&t.0);
            save(&t.0, ".gitignore", ignore);
            let lib = t.0.join("lib");
            for f in OWN.iter().chain(&DATA) {
                write(&lib, f, "x\n");
            }
            let mut want: Vec<String> = DATA
                .iter()
                .filter(|f| !(ignore == ".notedeck\n" && f.starts_with(".notedeck")))
                .map(|f| format!("lib/{f}"))
                .collect();
            want.sort();
            let staged = || {
                let mut v: Vec<String> = git(&t.0, &["diff", "--cached", "--name-only"]).lines().map(str::to_string).collect();
                v.sort();
                v
            };
            let loc = Loc::Local(lib.clone());
            let shown: Vec<String> = repo_status(&loc).unwrap().files.iter().map(|f| format!("lib/{}", f.path)).collect();
            assert!(shown.iter().all(|f| want.contains(f)) && shown.len() == want.len(), "{ignore:?} {shown:?}");

            stage(&loc, &[]).unwrap();
            assert_eq!(staged(), want, "{ignore:?}");
            unstage(&loc, &[]).unwrap();
            assert_eq!(staged(), [""; 0]);

            commit(&loc, &[], "all", false).unwrap();
            let mut committed: Vec<String> =
                git(&t.0, &["show", "--name-only", "--format=", "HEAD"]).lines().map(str::to_string).collect();
            committed.sort();
            assert_eq!(committed, want, "{ignore:?}");

            // One that the user staged by hand shows, and can be unstaged.
            git(&t.0, &["add", "-f", "lib/.notedeck/index.db"]);
            let files = repo_status(&loc).unwrap().files;
            assert!(files.iter().any(|f| f.path == ".notedeck/index.db" && f.index == "A" && f.worktree == " "));
            unstage(&loc, &[".notedeck/index.db".into()]).unwrap();
            assert_eq!(staged(), [""; 0]);
        }
    }

    #[test]
    fn a_file_name_is_never_a_wildcard() {
        let t = Tmp::new();
        let (a, odd) = (t.0.join("a"), "sub/n[1].md".to_string());
        repo(&a);
        std::fs::create_dir_all(a.join("sub")).unwrap();
        for f in [odd.as_str(), "sub/n1.md"] {
            save(&a, f, "one\n");
            write(&a, f, "two\n");
        }
        let loc = Loc::Local(a.join("sub"));
        let name = ["n[1].md".to_string()];
        let staged = || git(&a, &["diff", "--cached", "--name-only"]).trim().to_string();
        assert!(!diff(&loc, &name[0], false).unwrap().contains("n1.md"));
        stage(&loc, &name).unwrap();
        assert_eq!(staged(), odd);
        git(&a, &["add", "-A"]);
        unstage(&loc, &name).unwrap();
        assert_eq!(staged(), "sub/n1.md");
        git(&a, &["reset", "-q"]);
        discard(&loc, &name).unwrap();
        assert_eq!((read(&a, &odd).as_str(), read(&a, "sub/n1.md").as_str()), ("one\n", "two\n"));
        write(&a, "sub/new[2].md", "x\n");
        assert!(diff(&loc, "new[2].md", false).unwrap().contains("+x"), "untracked files show too");
    }

    #[test]
    fn files_staged_outside_the_library_need_consent() {
        let t = Tmp::new();
        repo(&t.0);
        save(&t.0, "lib/part.md", "one\n");
        save(&t.0, "other.txt", "one\n");
        let loc = Loc::Local(t.0.join("lib"));
        // Staged outside; inside, one version staged and a newer one not.
        write(&t.0, "other.txt", "two\n");
        git(&t.0, &["add", "other.txt"]);
        write(&t.0, "lib/part.md", "staged\n");
        git(&t.0, &["add", "lib/part.md"]);
        write(&t.0, "lib/part.md", "not staged\n");
        write(&t.0, "lib/new.md", "new\n");
        assert_eq!(repo_status(&loc).unwrap().outside_staged, ["other.txt"]);

        let (before, index) = (head(&t.0), git(&t.0, &["diff", "--cached"]));
        let err = commit(&loc, &[], "m", false).unwrap_err();
        assert!(err.contains("other.txt") && err.contains("Nothing was committed"), "{err}");
        assert_eq!((head(&t.0), git(&t.0, &["diff", "--cached"])), (before, index));

        commit(&loc, &[], "m", true).unwrap();
        assert_eq!(git(&t.0, &["show", "HEAD:lib/part.md"]), "staged\n");
        assert_eq!(git(&t.0, &["show", "HEAD:other.txt"]), "two\n");
        assert_eq!(read(&t.0, "lib/part.md"), "not staged\n");
        assert!(!try_git(&t.0, &["cat-file", "-e", "HEAD:lib/new.md"]).status.success());

        // Only something outside is staged: the library's changes are still all committed.
        write(&t.0, "other.txt", "three\n");
        git(&t.0, &["add", "other.txt"]);
        commit(&loc, &[], "m2", true).unwrap();
        assert_eq!(git(&t.0, &["show", "HEAD:lib/part.md"]), "not staged\n");
        assert_eq!(git(&t.0, &["show", "HEAD:lib/new.md"]), "new\n");
        assert!(repo_status(&loc).unwrap().outside_staged.is_empty());
    }
}
