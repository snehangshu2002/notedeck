//! Git source control for a library: status, diffs, stage/unstage, commit, pull and push,
//! plus optional automatic pull/push on a timer. Commits are made by itself only for shared
//! folders that have it switched on (`git/shared.rs`).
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
//!
//! Before a pull or a discard changes files, their content goes into the version history
//! ([`keep_before_pull`], [`keep_before_discard`]). Content that git has no copy of must be kept
//! or nothing happens; what git has only gets a warning. Where a file and a folder have changed
//! places, git would delete what is there without a word, so that stops both, unless a pull has
//! it in the index ([`check_in_place`]). All the looking is done in `ReadOnly` mode.
//!
//! A library can hold several repositories: every command takes the folder of one, relative to
//! the library ("" for the library folder itself, which may be inside a bigger repository).
//! The commit history is read in `ReadOnly` mode too. Auto-sync is for the folder "" only.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, State};

use crate::commands::{keeper, tell_history};
use crate::history::{Keeper, Unkept};
use crate::library::is_editable;
use crate::remote::shell_quote;
use crate::state::{self, AppState};
use notedeck_types::{GitChange, GitCommit, GitCommitInfo, GitFile, GitLog, GitRepos, GitStatus};

pub(crate) mod shared;

type R<T> = Result<T, String>;

/// Where git runs: the folder of a repository (or of the library).
enum Loc {
    Local(PathBuf),
    /// An SSH library and the folder in it ("" for the library's own).
    Remote(Arc<crate::remote::RemoteLib>, String),
}

impl Loc {
    fn read_opt(&self, rel: &str) -> R<Option<Vec<u8>>> {
        match self {
            Loc::Local(dir) => state::Loc::Local(dir.clone()).read_opt(rel),
            Loc::Remote(lib, folder) => lib.read_opt(&join(folder, rel)),
        }
    }
}

impl TryFrom<state::Loc> for Loc {
    type Error = String;

    /// A single file has no repository: git would act on its whole folder.
    fn try_from(loc: state::Loc) -> R<Loc> {
        match loc {
            state::Loc::Local(dir) => Ok(Loc::Local(dir)),
            state::Loc::Remote(lib) => Ok(Loc::Remote(lib, String::new())),
            state::Loc::One(..) => Err(state::ONLY_THIS_FILE.into()),
        }
    }
}

fn join(folder: &str, rel: &str) -> String {
    if folder.is_empty() {
        rel.to_string()
    } else {
        format!("{folder}/{rel}")
    }
}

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
    /// Repositories found in each library; scanned when first asked and on Refresh.
    repos: Mutex<HashMap<u32, Vec<String>>>,
    /// What a shared folder is asking about, per library.
    questions: Mutex<HashMap<u32, notedeck_types::MergeQuestion>>,
    /// Rings when the auto-sync settings change.
    alarm: Alarm,
}

/// What the auto-sync thread sleeps on. Ringing it wakes it; it never wakes by itself unless
/// it was given a time to.
#[derive(Default)]
struct Alarm {
    rings: Mutex<u64>,
    bell: Condvar,
}

impl Alarm {
    fn count(&self) -> u64 {
        *self.rings.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ring(&self) {
        *self.rings.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.bell.notify_all();
    }

    /// Sleep until it has rung since `seen` was counted, or for `timeout`.
    fn wait(&self, seen: u64, timeout: Option<Duration>) {
        let rings = self.rings.lock().unwrap_or_else(|e| e.into_inner());
        let quiet = |n: &mut u64| *n == seen;
        match timeout {
            Some(t) => drop(self.bell.wait_timeout_while(rings, t, quiet).unwrap_or_else(|e| e.into_inner())),
            None => drop(self.bell.wait_while(rings, quiet).unwrap_or_else(|e| e.into_inner())),
        }
    }
}

impl GitSync {
    pub fn wake(&self) {
        self.alarm.ring();
    }

    pub(crate) fn lock_for(&self, root: u32) -> Arc<Mutex<()>> {
        self.locks.lock().unwrap_or_else(|e| e.into_inner()).entry(root).or_default().clone()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Mode {
    /// Looking at the repository: nothing it configures may run, and nothing is written.
    ReadOnly,
    /// Fetch, pull and push done by auto-sync, with nobody watching.
    Auto,
    /// Something the user asked for: hooks, filters and helpers work as in a terminal.
    User,
}

pub(crate) struct Out {
    pub(crate) ok: bool,
    code: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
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

const NO_GIT: &str = "Cannot run git. Is git installed?";

fn command_output(mut cmd: Command, what: &str) -> R<Output> {
    cmd.output().map_err(|e| format!("{what} ({e})"))
}

pub(crate) fn decoded(out: Output) -> Out {
    Out {
        ok: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

pub(crate) fn local_git(dir: &PathBuf, mode: Mode, args: &[&str]) -> Command {
    let (argv, env) = invocation(mode, args);
    let mut cmd = crate::proc::command("git");
    cmd.current_dir(dir).args(argv).envs(env);
    // Tests must not depend on the developer's own git config.
    #[cfg(test)]
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    cmd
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

/// What is at a path, without following a link.
#[derive(Clone, Copy, PartialEq)]
enum There {
    Nothing,
    /// A file, or a link.
    File,
    Folder,
    EmptyFolder,
}

/// The shell line that prints what is at each path relative to `base`: n, f, d or e (empty).
fn remote_look_script(base: &str, paths: &[String]) -> String {
    let each = "for p; do if test -h \"$p\"; then echo f; elif test -d \"$p\"; then \
                if l=$(ls -A -- \"$p\") && test -z \"$l\"; then echo e; else echo d; fi; \
                elif test -e \"$p\"; then echo f; else echo n; fi; done";
    let paths: Vec<String> = paths.iter().map(|p| shell_quote(p)).collect();
    format!("cd {} && sh -c {} sh {}", shell_quote(base), shell_quote(each), paths.join(" "))
}

fn there(answer: &str) -> There {
    match answer.trim() {
        "f" => There::File,
        "d" => There::Folder,
        "e" => There::EmptyFolder,
        _ => There::Nothing,
    }
}

/// What is at each of these paths, relative to the library folder (`../` leads out of it).
fn look(loc: &Loc, paths: &[String]) -> R<Vec<There>> {
    match loc {
        Loc::Local(dir) => Ok(paths
            .iter()
            .map(|p| {
                let p = dir.join(p);
                match p.symlink_metadata() {
                    Ok(m) if m.is_dir() => {
                        if std::fs::read_dir(&p).is_ok_and(|mut d| d.next().is_none()) {
                            There::EmptyFolder
                        } else {
                            There::Folder
                        }
                    }
                    Ok(_) => There::File,
                    Err(_) => There::Nothing,
                }
            })
            .collect()),
        Loc::Remote(lib, folder) => {
            let mut found = Vec::new();
            for some in paths.chunks(AT_ONCE) {
                let out = ssh(lib, remote_look_script(&lib.abs(folder)?, some))?;
                let answers: Vec<There> = out.stdout.lines().map(there).collect();
                if !out.ok || answers.len() != some.len() {
                    return Err(format!("Cannot check the repository on the server: {}", last_lines(&out.stderr)));
                }
                found.extend(answers);
            }
            Ok(found)
        }
    }
}

/// The path and each folder above it: `a`, `a/b`, `a/b/c`.
fn lineage(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(i, _)| &path[..i]).chain([path])
}

/// What is at every path in `paths` and above them; `base` leads from the library to where the
/// paths start.
fn look_along<'a>(loc: &Loc, base: &str, paths: impl Iterator<Item = &'a str>) -> R<HashMap<&'a str, There>> {
    let all: Vec<&str> = paths.flat_map(lineage).collect::<BTreeSet<_>>().into_iter().collect();
    let found = look(loc, &all.iter().map(|p| format!("{base}{p}")).collect::<Vec<_>>())?;
    Ok(all.into_iter().zip(found).collect())
}

/// A tracked file that is missing under a name that is not UTF-8 cannot be looked for, so what
/// has taken its place is not known.
fn check_names(missing: &[Change]) -> R<()> {
    match missing.iter().find(|c| c.deleted && c.path.contains('\u{FFFD}')) {
        Some(c) => Err(format!(
            "{} is missing and its name is not UTF-8 text, so NoteDeck cannot check what is in its place. \
             Restore or commit it in a terminal, then try again. Nothing was changed.",
            c.path
        )),
        None => Ok(()),
    }
}

/// What the index holds, as far as a pull's autostash carries it through: plain files. One
/// marked "assume unchanged" or "skip worktree", a conflict or a submodule is not carried.
struct Index {
    carried: BTreeSet<String>,
    not_carried: BTreeSet<String>,
}

impl Index {
    /// Of the whole repository, with paths from its top folder.
    fn read(loc: &Loc) -> R<Index> {
        let listed = run_ok(loc, Mode::ReadOnly, &["ls-files", "-s", "-v", "-z", "--full-name", "--", ":/"])?;
        let mut index = Index { carried: BTreeSet::new(), not_carried: BTreeSet::new() };
        // "<tag> <mode> <id> <stage>\t<path>"
        for (info, path) in listed.split_terminator('\0').filter_map(|e| e.split_once('\t')) {
            if info.starts_with("H ") && !info.starts_with("H 160000 ") {
                index.carried.insert(path.to_string());
            } else {
                index.not_carried.insert(path.to_string());
            }
        }
        Ok(index)
    }

    /// Whether everything in the folder is carried: nothing in it is untracked or ignored (but
    /// for NoteDeck's own files), or in the index in another way.
    fn carries_folder(&self, loc: &Loc, folder: &str) -> R<bool> {
        let inside = format!("{folder}/");
        if self.not_carried.range(inside.clone()..).next().is_some_and(|p| p.starts_with(&inside)) {
            return Ok(false);
        }
        let spec = format!(":(top,literal){folder}");
        let untracked = run_ok(loc, Mode::ReadOnly, &["ls-files", "-z", "--others", "--full-name", "--", &spec])?;
        Ok(untracked.split_terminator('\0').all(is_own_file))
    }
}

/// `paths` are files git tracks and may write back. Where one is now a folder, or one of its
/// folders is now a file, git deletes what is there and says nothing. With `stashed`, what is
/// there may be something git puts aside first and brings back, as a pull does with what is in
/// the index; then `paths` start at the top of the repository.
fn check_in_place(loc: &Loc, base: &str, paths: &BTreeSet<String>, stashed: bool) -> R<()> {
    let found = look_along(loc, base, paths.iter().map(String::as_str))?;
    let mut index = None;
    for path in paths {
        for p in lineage(path) {
            let folder = match found[p] {
                There::File if p != path => false,
                There::Folder if p == path => true,
                _ => continue,
            };
            if stashed {
                if index.is_none() {
                    index = Some(Index::read(loc)?);
                }
                let index = index.as_ref().expect("just read");
                if if folder { index.carries_folder(loc, p)? } else { index.carried.contains(p) } {
                    continue;
                }
            }
            let what = if folder { "a folder, where git has a file" } else { "a file, where git has a folder" };
            return Err(format!("{p} is now {what} to write back. Move or rename it, then try again. Nothing was changed."));
        }
    }
    Ok(())
}

fn ssh_output(lib: &crate::remote::RemoteLib, script: String) -> R<Output> {
    let mut cmd = lib.target.command();
    cmd.arg(&lib.target.dest).arg(script);
    let out = command_output(cmd, "Cannot run ssh")?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(255) && stderr.contains("ssh") {
        return Err(crate::sftp::explain_ssh_error(&stderr));
    }
    Ok(out)
}

fn ssh(lib: &crate::remote::RemoteLib, script: String) -> R<Out> {
    ssh_output(lib, script).map(decoded)
}

/// Run git in the library folder (here or on the server).
fn run(loc: &Loc, mode: Mode, args: &[&str]) -> R<Out> {
    match loc {
        Loc::Local(dir) => command_output(local_git(dir, mode, args), NO_GIT).map(decoded),
        Loc::Remote(lib, folder) => ssh(lib, remote_script(&lib.abs(folder)?, mode, args)),
    }
}

/// The exact bytes of a blob, as git stores it.
fn blob(loc: &Loc, id: &str) -> R<Vec<u8>> {
    let args = ["cat-file", "blob", id];
    let out = match loc {
        Loc::Local(dir) => command_output(local_git(dir, Mode::ReadOnly, &args), NO_GIT)?,
        Loc::Remote(lib, folder) => ssh_output(lib, remote_script(&lib.abs(folder)?, Mode::ReadOnly, &args))?,
    };
    if !out.status.success() {
        return Err(last_lines(&String::from_utf8_lossy(&out.stderr)));
    }
    Ok(out.stdout)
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
        Loc::Remote(lib, folder) => {
            let flag = if executable { "-x" } else { "-e" };
            let out = ssh(lib, remote_test_script(&lib.abs(folder)?, flag, paths))?;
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
    let mut names = BTreeSet::new();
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
    // Fails without a commit or with an upstream that is gone, but prints what it could.
    let mut args = vec!["rev-parse", "HEAD"];
    if st.upstream.is_some() {
        args.push("@{upstream}");
    }
    let tips = run(loc, Mode::ReadOnly, &args)?.stdout;
    let mut tips = tips.lines().map(str::trim).map(|l| commit_id(l).ok().map(str::to_string));
    st.head = tips.next().flatten();
    st.upstream_head = tips.next().flatten();
    Ok(st)
}

/// `folder` is the repository's, "" for the library folder.
fn status_of(app: &AppHandle, root: u32, folder: &str, loc: &Loc) -> R<GitStatus> {
    let mut st = repo_status(loc)?;
    // Auto-sync is for the library's own folder only.
    if folder.is_empty() {
        st.auto_sync = app.state::<AppState>().config.lock().unwrap_or_else(|e| e.into_inner()).git_auto_sync.contains(&root);
        let last = app.state::<GitSync>().last.lock().unwrap_or_else(|e| e.into_inner()).get(&root).cloned();
        st.last_sync = last.as_ref().map(|l| l.1.clone());
        st.last_sync_ok = last.as_ref().map(|l| l.0).unwrap_or(true);
        st.last_sync_at = last.as_ref().map(|l| l.2).unwrap_or(0);
        st.can_auto_commit = shared::is_top(loc);
        st.auto_commit = app.state::<AppState>().config.lock().unwrap_or_else(|e| e.into_inner()).git_auto_commit.contains(&root);
        st.question = st.auto_commit && app.state::<GitSync>().questions.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&root);
    } else {
        st.last_sync_ok = true;
    }
    Ok(st)
}

/// The repository folder in the library that the UI names, checked: inside the library, and
/// still a repository of its own (else git would act on the one around it).
fn repo_folder(state: &AppState, root: u32, repo: &str) -> R<(String, Loc)> {
    let folder = crate::remote::rel_parts(repo)?.join("/");
    let loc = state.loc(root)?;
    if folder.is_empty() {
        return Ok((folder, loc.try_into()?));
    }
    const GONE: &str = "That folder is no longer a git repository";
    let loc = match loc {
        state::Loc::One(..) => return Err(state::ONLY_THIS_FILE.into()),
        state::Loc::Local(_) => {
            let dir = state.resolve(root, &folder)?;
            if !dir.join(".git").exists() {
                return Err(GONE.into());
            }
            Loc::Local(dir)
        }
        state::Loc::Remote(lib) => {
            let library = Loc::Remote(lib.clone(), String::new());
            if test_paths(&library, false, &[format!("{folder}/.git")])? != [true] {
                return Err(GONE.into());
            }
            Loc::Remote(lib, folder.clone())
        }
    };
    Ok((folder, loc))
}

async fn with_loc<T: Send + 'static>(
    app: AppHandle,
    root: u32,
    repo: Option<String>,
    f: impl FnOnce(&AppHandle, &str, &Loc) -> R<T> + Send + 'static,
) -> R<T> {
    tauri::async_runtime::spawn_blocking(move || {
        let lock = app.state::<GitSync>().lock_for(root);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (folder, loc) = repo_folder(&app.state::<AppState>(), root, repo.as_deref().unwrap_or(""))?;
        f(&app, &folder, &loc)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Look for repositories again when next asked: one was just made in this library.
pub(crate) fn forget_repos(app: &AppHandle, root: u32) {
    app.state::<GitSync>().repos.lock().unwrap_or_else(|e| e.into_inner()).remove(&root);
    changed(app, root);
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
    Ok(cap_diff(out))
}

fn cap_diff(mut out: String) -> String {
    if out.len() > MAX_DIFF {
        let mut cut = MAX_DIFF;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("\n… (diff truncated)\n");
    }
    out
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

/// How many paths go into one command.
const AT_ONCE: usize = 200;

/// A file in one of git's diffs. The modes are git's ("120000" a symbolic link, "160000" a
/// submodule, "000000" no file); `new_id` is the blob of the new side.
struct Change {
    path: String,
    old_mode: String,
    new_mode: String,
    new_id: String,
    deleted: bool,
}

/// Whether a file of this git mode has content of its own.
fn holds_content(mode: &str) -> bool {
    !matches!(mode, "120000" | "160000")
}

/// `--raw -z` output: ":<old mode> <new mode> <old id> <new id> <status>", then the path.
fn parse_raw(raw: &str) -> R<Vec<Change>> {
    let mut records = raw.split_terminator('\0');
    let mut found = Vec::new();
    while let (Some(info), Some(path)) = (records.next(), records.next()) {
        let fields: Vec<&str> = info.trim_start_matches([':', '\n']).split(' ').collect();
        let [old, new, _, new_id, status] = fields[..] else {
            return Err("Cannot read what git says has changed".into());
        };
        found.push(Change {
            path: path.into(),
            old_mode: old.into(),
            new_mode: new.into(),
            new_id: new_id.into(),
            deleted: status == "D",
        });
    }
    Ok(found)
}

/// The files in one diff: the worktree against the index, or what `what` says. With `whole`,
/// those of the whole repository, relative to its top folder; else those of the pathspecs,
/// relative to the library and without NoteDeck's own.
fn changes(loc: &Loc, overrides: &[String], what: &[&str], specs: &[&str], whole: bool) -> R<Vec<Change>> {
    let mut args = refs(overrides);
    args.extend(["diff", "--raw", "-z", "--no-renames", "--no-abbrev"]);
    args.push(if whole { "--no-relative" } else { "--relative" });
    args.extend(DIFF_FLAGS);
    args.extend_from_slice(what);
    args.push("--");
    args.extend_from_slice(if whole { &[":/"] } else { specs });
    let mut found = parse_raw(&run_ok(loc, Mode::ReadOnly, &args)?)?;
    if !whole {
        found.retain(|c| !is_own_file(&c.path));
    }
    Ok(found)
}

/// The files marked "assume unchanged", which no diff lists, among the pathspecs.
fn assumed_unchanged(loc: &Loc, specs: &[&str]) -> R<Vec<String>> {
    let mut args = vec!["ls-files", "-v", "-z", "--"];
    args.extend_from_slice(specs);
    let listed = run_ok(loc, Mode::ReadOnly, &args)?;
    Ok(listed
        .split_terminator('\0')
        .filter_map(|entry| entry.split_once(' '))
        .filter(|(tag, _)| tag.chars().all(|c| c.is_ascii_lowercase()))
        .map(|(_, path)| path.to_string())
        .collect())
}

/// Whether there can be no file at `path` because a folder stands there, or a file stands where
/// one of its folders was.
fn displaced(loc: &Loc, path: &str) -> R<bool> {
    let found = look_along(loc, "", std::iter::once(path))?;
    Ok(found.iter().any(|(p, there)| match there {
        There::File => *p != path,
        There::Folder | There::EmptyFolder => *p == path,
        There::Nothing => false,
    }))
}

/// Why a listed path was not found: git's output is decoded as UTF-8, which a name need not be.
fn not_found(path: &str) -> String {
    if path.contains('\u{FFFD}') {
        "Its name is not UTF-8 text.".into()
    } else {
        "It was not found.".into()
    }
}

/// Keep what `discard` is about to overwrite. An error means: discard nothing.
fn keep_before_discard(loc: &Loc, specs: &[&str], keeper: &Keeper) -> R<()> {
    let assumed = assumed_unchanged(loc, specs)?;
    let listed = changes(loc, &filter_overrides(loc)?, &[], specs, false)?;
    // Before reading: git deletes what has taken a file's place.
    check_names(&listed)?;
    let restored: BTreeSet<String> =
        listed.iter().filter(|c| c.old_mode != "160000").map(|c| c.path.clone()).chain(assumed.iter().cloned()).collect();
    // `git restore` keeps nothing, so whatever is there stops it. (What is only staged is not
    // among these: the index has no file where it has a folder.)
    check_in_place(loc, "", &restored, false)?;

    // Path -> whether it must be there to be read.
    let mut files: BTreeMap<String, bool> = assumed.into_iter().filter(|p| !is_own_file(p)).map(|p| (p, false)).collect();
    for c in listed {
        if !c.deleted && holds_content(&c.new_mode) {
            files.insert(c.path, true);
        }
    }
    for (path, listed) in files {
        let kept = match loc.read_opt(&path) {
            Ok(Some(bytes)) => keeper.force(&path, &bytes, "git-discard").map_err(Unkept::reason),
            Ok(None) if !listed => Ok(()),
            Ok(None) => Err(not_found(&path)),
            Err(e) => Err(e),
        };
        kept.map_err(|e| format!("NoteDeck could not keep {path} in the version history, so nothing was discarded. {e}"))?;
    }
    Ok(())
}

/// A pull puts uncommitted changes aside by resetting the worktree, even when nothing comes in
/// (with local commits), so this looks at the whole repository before anything else happens.
fn check_uncommitted_in_place(loc: &Loc) -> R<()> {
    let cdup = show_cdup(loc)?;
    let mut tracked = BTreeSet::new();
    for c in changes(loc, &[], &["--cached"], &[], true)? {
        if c.old_mode != "160000" && c.new_mode != "160000" {
            tracked.insert(c.path);
        }
    }
    let unstaged = changes(loc, &filter_overrides(loc)?, &[], &[], true)?;
    check_names(&unstaged)?;
    for c in unstaged {
        if c.old_mode != "160000" {
            tracked.insert(c.path);
        }
    }
    // Listed relative to the library, so only those in it.
    let prefix = show_prefix(loc)?;
    tracked.extend(assumed_unchanged(loc, &["."])?.into_iter().map(|p| format!("{prefix}{p}")));
    check_in_place(loc, &cdup, &tracked, true)
}

/// The way from the library folder to the top of the repository ("" there, else `../`s).
fn show_cdup(loc: &Loc) -> R<String> {
    Ok(run_ok(loc, Mode::ReadOnly, &["rev-parse", "--show-cdup"])?.trim_end_matches(['\r', '\n']).to_string())
}

/// The paths a pull writes: what differs from the upstream, and what the local commits that are
/// replayed on it touch (a file they add or remove is written and removed again).
fn pull_writes(loc: &Loc, incoming: &[Change], has_head: bool) -> R<BTreeSet<String>> {
    let writes = |c: &&Change| !c.deleted && c.new_mode != "160000";
    let mut paths: BTreeSet<String> = incoming.iter().filter(writes).map(|c| c.path.clone()).collect();
    if has_head {
        let mut args = vec!["log", "--raw", "-z", "--no-renames", "--no-abbrev", "--no-relative", "--no-show-signature", "--format="];
        args.extend(DIFF_FLAGS);
        args.extend(["@{upstream}..HEAD", "--"]);
        let replayed = parse_raw(&run_ok(loc, Mode::ReadOnly, &args)?)?;
        paths.extend(replayed.iter().filter(writes).map(|c| c.path.clone()));
    }
    Ok(paths)
}

/// Ignored files that the pull would overwrite or delete without a word; git has no copy of
/// them. (What is untracked and not ignored makes git refuse by itself.) Returns the files to
/// keep, relative to the repository's top folder. NoteDeck's own files don't count. Where one is in the way of a folder, or a
/// folder holding some is in the way of a file, there is nothing to do but stop.
fn ignored_in_the_way(loc: &Loc, cdup: &str, writes: &BTreeSet<String>) -> R<Vec<String>> {
    let tracked = run_ok(loc, Mode::ReadOnly, &["ls-files", "-z", "--full-name", "--", ":/"])?;
    let tracked: HashSet<&str> = tracked.split_terminator('\0').collect();
    let new: Vec<&str> = writes.iter().map(String::as_str).filter(|p| !tracked.contains(p)).collect();
    let found = look_along(loc, cdup, new.iter().copied())?;

    // (what is in the way, the path the pull writes)
    let mut in_the_way = Vec::new();
    // A name that is not UTF-8 cannot be looked for; it can only be searched among the ignored.
    let mut unreadable_name = false;
    for path in new {
        if path.contains('\u{FFFD}') {
            unreadable_name = true;
            in_the_way.push((path, path));
            continue;
        }
        for p in lineage(path) {
            match found[p] {
                There::Folder if p != path => continue,
                There::File if !tracked.contains(p) => in_the_way.push((p, path)),
                There::Folder => in_the_way.push((p, path)),
                _ => {}
            }
            break;
        }
    }
    if in_the_way.is_empty() {
        return Ok(Vec::new());
    }

    let specs: Vec<String> = if unreadable_name {
        vec![":/".into()]
    } else {
        in_the_way.iter().map(|(p, _)| format!(":(top,literal){p}")).collect()
    };
    let mut ignored = BTreeSet::new();
    for some in specs.chunks(AT_ONCE) {
        let mut args = vec!["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--full-name", "--"];
        args.extend(refs(some));
        ignored.extend(run_ok(loc, Mode::ReadOnly, &args)?.split_terminator('\0').map(str::to_string));
    }
    let mut keep = Vec::new();
    for (p, path) in in_the_way {
        // NoteDeck rebuilds its own files: nothing to keep, and nothing to stop for.
        if ignored.contains(p) && is_own_file(p) {
            continue;
        }
        let inside = format!("{p}/");
        let holds_ignored =
            ignored.range(inside.clone()..).take_while(|i| i.starts_with(&inside)).any(|i| !is_own_file(i));
        if ignored.contains(p) && p == path {
            keep.push(p.to_string());
        } else if ignored.contains(p) || holds_ignored {
            return Err(format!(
                "{p} holds files that are not in git, and the pull would delete them to write {path}, so nothing was \
                 pulled. Move or rename it, then try again."
            ));
        }
    }
    Ok(keep)
}

/// What the pull would destroy in the library's history: first what git has no copy of (ignored
/// files in its way, staged content that the autostash drops), then the other uncommitted
/// changes, then the editable files that the incoming commits change. Call it after the fetch.
/// An error means: don't pull.
fn keep_before_pull(loc: &Loc, keeper: &Keeper) -> R<()> {
    let upstream = rev(loc, "@{upstream}")?;
    let head = rev(loc, "HEAD")?;
    // Then the pull changes nothing. Counting incoming commits is not enough: after a force-push
    // that removed some, the pull takes files back.
    if upstream.is_some() && upstream == head {
        return Ok(());
    }
    let stop = |path: &str, e: String| {
        format!("NoteDeck could not keep {path} in the version history, so nothing was pulled and nothing was changed. {e}")
    };
    let prefix = show_prefix(loc)?;
    let cdup = show_cdup(loc)?;
    // A path from the top folder, as the library's history names it.
    let in_library = |path: &str| path.strip_prefix(&prefix).filter(|rel| !is_own_file(rel)).map(str::to_string);

    // What the pull brings. With no upstream, nothing is known and the pull will say so.
    let incoming = match &upstream {
        Some(_) => {
            let from = match &head {
                Some(_) => "HEAD".to_string(),
                None => run_ok(loc, Mode::ReadOnly, &["hash-object", "-t", "tree", "/dev/null"])?.trim().to_string(),
            };
            changes(loc, &[], &[&from, "@{upstream}"], &[], true)?
        }
        None => Vec::new(),
    };
    let mut done = HashSet::new();
    if upstream.is_some() {
        let writes = pull_writes(loc, &incoming, head.is_some())?;
        for path in ignored_in_the_way(loc, &cdup, &writes)? {
            let Some(rel) = in_library(&path) else {
                return Err(format!(
                    "{path} is not in git and the pull would overwrite it. It is outside this folder, so its history \
                     cannot keep it, and nothing was pulled. Move or rename it, then try again."
                ));
            };
            let bytes = loc.read_opt(&rel).map_err(|e| stop(&rel, e))?.ok_or_else(|| stop(&rel, not_found(&rel)))?;
            keeper.force_repeatable(&rel, &bytes, "git-pull").map_err(|e| stop(&rel, e.reason()))?;
            done.insert(rel);
        }
    }

    // Path -> (the staged blob, whether there is a file to keep). The worktree has the last word.
    let mut uncommitted: BTreeMap<String, (Option<String>, bool)> = BTreeMap::new();
    for c in changes(loc, &[], &["--cached"], &[], true)? {
        if let Some(rel) = in_library(&c.path) {
            let blob = (!c.deleted && holds_content(&c.new_mode)).then_some(c.new_id);
            uncommitted.insert(rel, (blob, holds_content(&c.new_mode)));
        }
    }
    let mut edited = HashSet::new();
    for c in changes(loc, &filter_overrides(loc)?, &[], &[], true)? {
        if let Some(rel) = in_library(&c.path) {
            uncommitted.entry(rel.clone()).or_default().1 = !c.deleted && holds_content(&c.new_mode);
            edited.insert(rel);
        }
    }
    // Staged and then edited again: the autostash comes back without what was staged.
    for (path, (staged, _)) in &uncommitted {
        if let Some(id) = staged.as_ref().filter(|_| edited.contains(path)) {
            let bytes = blob(loc, id).map_err(|e| stop(path, e))?;
            keeper.force_staged(path, &bytes, "git-pull").map_err(|e| stop(path, e.reason()))?;
        }
    }
    let mut not_kept = Vec::new();
    for (path, (_, on_disk)) in &uncommitted {
        if !on_disk || done.contains(path) {
            continue;
        }
        let read = match loc.read_opt(path) {
            // Reorganised: the file is not there to be read.
            Err(_) if displaced(loc, path)? => continue,
            read => read.map_err(|e| stop(path, e))?,
        };
        match read {
            Some(bytes) => match keeper.force_repeatable(path, &bytes, "git-pull") {
                Ok(()) => {}
                Err(Unkept::TooLarge(e)) => not_kept.push(format!("{path} ({e})")),
                Err(Unkept::Store(e)) => return Err(stop(path, e)),
            },
            // Removed from the index only, unless the name could not be read.
            None if path.contains('\u{FFFD}') => not_kept.push(format!("{path} ({})", not_found(path))),
            None => {}
        }
    }
    if !not_kept.is_empty() {
        keeper.warn(format!(
            "Uncommitted changes not kept in the version history: {}. Git carries them through the pull.",
            name_list(&not_kept)
        ));
    }

    let mut warned = false;
    for c in &incoming {
        let Some(path) = in_library(&c.path) else { continue };
        if c.old_mode == "000000"
            || !holds_content(&c.old_mode)
            || !is_editable(Path::new(&path))
            || done.contains(&path)
            || uncommitted.contains_key(&path)
        {
            continue;
        }
        let failed = match loc.read_opt(&path) {
            Ok(Some(bytes)) => match keeper.force_repeatable(&path, &bytes, "git-pull") {
                Ok(()) => continue,
                Err(e) => e,
            },
            Ok(None) if path.contains('\u{FFFD}') => Unkept::TooLarge(not_found(&path)),
            Ok(None) => continue,
            Err(_) if displaced(loc, &path)? => continue,
            Err(e) => Unkept::TooLarge(e),
        };
        let store_down = matches!(failed, Unkept::Store(_));
        if !std::mem::replace(&mut warned, true) {
            keeper.warn(format!(
                "NoteDeck could not keep the version of {path} from before the pull in the version history; \
                 git still has what was committed. {}",
                failed.reason()
            ));
        }
        if store_down {
            break;
        }
    }
    Ok(())
}

/// Throw away unstaged changes, after keeping them in the version history.
fn discard(loc: &Loc, paths: &[String], keeper: &Keeper) -> R<()> {
    let specs = literal(paths);
    keep_before_discard(loc, &refs(&specs), keeper)?;
    // With `submodule.recurse`, restore would also reset what was edited inside a submodule.
    let mut args = vec!["restore", "--no-recurse-submodules", "--"];
    args.extend(refs(&specs));
    run_ok(loc, Mode::User, &args).map(drop)
}

/// Commit what is staged; with nothing staged in the library, commit every change in it.
fn commit(loc: &Loc, identity: &[String], message: &str, include_outside: bool) -> R<String> {
    if !include_outside {
        let outside = outside_staged(loc, &show_prefix(loc)?)?;
        if !outside.is_empty() {
            return Err(format!(
                "Files outside this folder are also staged and would be committed: {}. Nothing was committed.",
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

/// How deep below the library folder repositories are looked for.
const SCAN_DEPTH: usize = 4;
/// Bounds of one scan, for a library that is something like a whole home folder.
const SCAN_FOLDERS: usize = 20_000;
const SCAN_REPOS: usize = 200;

/// Folders with `.git` at or below `root`, without following links or entering ignored folders.
fn scan_folders(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), String::new(), 0usize)]);
    let mut seen = 0;
    while let Some((dir, rel, depth)) = queue.pop_front() {
        if dir.join(".git").exists() {
            found.push(rel.clone());
            if found.len() >= SCAN_REPOS {
                break;
            }
        }
        seen += 1;
        if depth >= SCAN_DEPTH || seen >= SCAN_FOLDERS {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else { continue };
            if entry.file_type().is_ok_and(|t| t.is_dir()) && !crate::library::is_ignored_dir(&name) {
                queue.push_back((entry.path(), join(&rel, &name), depth + 1));
            }
        }
    }
    found
}

/// The `find` line that does the same on a server. It prints each `.git` it finds.
fn remote_scan_script(base: &str) -> String {
    // A repository at depth n has its `.git` at depth n+1. Names with a dot are hidden.
    let ignored = ["node_modules", "target", "venv", "dist", "build", "__pycache__"].map(|n| format!(" -o -name {n}")).concat();
    format!(
        "cd {} && find . -maxdepth {} -name .git -print0 -prune -o -type d \\( -name '.?*'{ignored} \\) -prune",
        shell_quote(base),
        SCAN_DEPTH + 1
    )
}

fn parse_scan(out: &str) -> Vec<String> {
    out.split_terminator('\0')
        .filter_map(|p| p.strip_prefix("./"))
        .filter_map(|p| if p == ".git" { Some(String::new()) } else { p.strip_suffix("/.git").map(str::to_string) })
        .take(SCAN_REPOS)
        .collect()
}

/// The repositories of a library, sorted; "" also when the library is inside a bigger one.
fn find_repos(loc: &Loc) -> R<Vec<String>> {
    let mut found = match loc {
        Loc::Local(dir) => scan_folders(dir),
        // A folder that can't be read makes `find` fail after listing the rest.
        Loc::Remote(lib, folder) => parse_scan(&ssh(lib, remote_scan_script(&lib.abs(folder)?))?.stdout),
    };
    let inside = run(loc, Mode::ReadOnly, &["rev-parse", "--is-inside-work-tree"])?;
    if inside.ok && inside.stdout.trim() == "true" {
        found.push(String::new());
    }
    found.sort();
    found.dedup();
    Ok(found)
}

/// The nearest folder with `.git` that contains `path` (a file or folder of the library).
fn nearest_repo(loc: &Loc, path: &str) -> R<Option<String>> {
    let path = crate::remote::rel_parts(path)?.join("/");
    let mut folders: Vec<&str> = if path.is_empty() { Vec::new() } else { lineage(&path).collect() };
    folders.reverse();
    folders.push("");
    if let Loc::Local(dir) = loc {
        folders.retain(|f| state::safe_join(dir, f).is_ok());
    }
    let marks: Vec<String> = folders.iter().map(|f| join(f, ".git")).collect();
    let found = test_paths(loc, false, &marks)?;
    Ok(folders.iter().zip(found).find(|(_, there)| *there).map(|(f, _)| f.to_string()))
}

/// Commits listed at once.
const LOG_PAGE: usize = 50;
/// Most commits listed as waiting to be pulled.
const INCOMING_MAX: usize = 200;
/// Most files listed for one commit.
const COMMIT_FILES: usize = 1000;

/// A commit id that came from outside: hex digits only, so git can't take it for an option.
fn commit_id(id: &str) -> R<&str> {
    if (4..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(id)
    } else {
        Err("Invalid commit id".into())
    }
}

fn log_entries(loc: &Loc, range: &[&str]) -> R<Vec<GitCommit>> {
    let mut args = vec![
        "log",
        "-z",
        "--no-show-signature",
        "--no-decorate",
        "--encoding=UTF-8",
        "--format=%H%x00%h%x00%an%x00%at%x00%P%x00%s",
    ];
    args.extend_from_slice(range);
    args.push("--");
    let raw = run_ok(loc, Mode::ReadOnly, &args)?;
    let fields: Vec<&str> = raw.split_terminator('\0').collect();
    Ok(fields
        .chunks_exact(6)
        .map(|c| GitCommit {
            id: c[0].into(),
            short: c[1].into(),
            author: c[2].into(),
            date: c[3].parse().unwrap_or(0),
            merge: c[4].contains(' '),
            subject: c[5].into(),
            unpushed: false,
        })
        .collect())
}

/// A page of the history, newest first, from HEAD or, for later pages, from where the first began.
fn log_page(loc: &Loc, from: Option<&str>, skip: usize) -> R<GitLog> {
    let head = match from {
        Some(id) => commit_id(id)?.to_string(),
        None => match rev(loc, "HEAD")? {
            Some(head) => head,
            None => return Ok(GitLog::default()),
        },
    };
    let upstream = rev(loc, "@{upstream}")?;
    // What no remote has: compared with the upstream, else with every remote branch.
    let unpushed = match &upstream {
        Some(up) => run_ok(loc, Mode::ReadOnly, &["rev-list", &format!("{up}..{head}"), "--"])?,
        None if !run_ok(loc, Mode::ReadOnly, &["remote"])?.trim().is_empty() => {
            run_ok(loc, Mode::ReadOnly, &["rev-list", &head, "--not", "--remotes", "--"])?
        }
        None => String::new(),
    };
    let unpushed: HashSet<&str> = unpushed.lines().collect();
    let mut commits = log_entries(loc, &["-n", &(LOG_PAGE + 1).to_string(), &format!("--skip={skip}"), &head])?;
    let more = commits.len() > LOG_PAGE;
    commits.truncate(LOG_PAGE);
    for c in &mut commits {
        c.unpushed = unpushed.contains(c.id.as_str());
    }
    let mut incoming = match &upstream {
        Some(up) if skip == 0 => log_entries(loc, &["-n", &(INCOMING_MAX + 1).to_string(), &format!("{head}..{up}")])?,
        _ => Vec::new(),
    };
    let incoming_more = incoming.len() > INCOMING_MAX;
    incoming.truncate(INCOMING_MAX);
    let shallow = run_ok(loc, Mode::ReadOnly, &["rev-parse", "--is-shallow-repository"])?.trim() == "true";
    Ok(GitLog { commits, incoming, incoming_more, more, shallow, head })
}

/// The trees to compare for a commit: its first parent and itself, or for one without a parent
/// (the first, or where a shallow clone ends) itself against nothing.
fn commit_trees(loc: &Loc, id: &str) -> R<Vec<String>> {
    let id = commit_id(id)?;
    let line = run_ok(loc, Mode::ReadOnly, &["log", "-1", "--no-show-signature", "--format=%H %P", &format!("{id}^{{commit}}"), "--"])?;
    let mut ids = line.split_whitespace();
    let commit = ids.next().ok_or("That commit was not found")?.to_string();
    Ok(match ids.next() {
        Some(parent) => vec![parent.to_string(), commit],
        None => vec!["--root".to_string(), commit],
    })
}

/// `--name-status -z` output: the status, then the path (two paths for a rename or copy).
fn parse_changes(raw: &str) -> Vec<GitChange> {
    let mut records = raw.split_terminator('\0');
    let mut found = Vec::new();
    while let (Some(status), Some(first)) = (records.next(), records.next()) {
        let status = status.trim_start_matches('\n').chars().take(1).collect::<String>();
        let (path, orig) = if status == "R" || status == "C" {
            let Some(path) = records.next() else { break };
            (path, Some(first.to_string()))
        } else {
            (first, None)
        };
        found.push(GitChange { path: path.to_string(), status, orig });
    }
    found
}

fn commit_info(loc: &Loc, id: &str) -> R<GitCommitInfo> {
    let spec = format!("{}^{{commit}}", commit_id(id)?);
    let format = "--format=%H%x00%h%x00%an%x00%ae%x00%at%x00%P%x00%B";
    let raw = run_ok(loc, Mode::ReadOnly, &["log", "-1", "--no-show-signature", "--encoding=UTF-8", format, &spec, "--"])?;
    let fields: Vec<&str> = raw.splitn(7, '\0').collect();
    let [full, short, author, email, date, parents, message] = fields[..] else {
        return Err("Cannot read that commit".into());
    };
    let trees = commit_trees(loc, full)?;
    let mut args = vec!["diff-tree", "-r", "-z", "-M", "--name-status", "--no-commit-id"];
    args.extend(DIFF_FLAGS);
    args.extend(refs(&trees));
    args.push("--");
    let mut files = parse_changes(&run_ok(loc, Mode::ReadOnly, &args)?);
    let truncated = files.len() > COMMIT_FILES;
    files.truncate(COMMIT_FILES);
    Ok(GitCommitInfo {
        id: full.into(),
        short: short.into(),
        author: author.into(),
        email: email.into(),
        date: date.parse().unwrap_or(0),
        message: message.trim_end().into(),
        parents: parents.split_whitespace().count() as u32,
        files,
        truncated,
        prefix: show_prefix(loc)?,
    })
}

/// The diff of one file of a commit; `path` and `orig` are relative to the repository's top.
fn commit_diff(loc: &Loc, id: &str, path: &str, orig: Option<&str>) -> R<String> {
    let trees = commit_trees(loc, id)?;
    let specs: Vec<String> = orig.into_iter().chain([path]).map(|p| format!(":(top,literal){p}")).collect();
    let mut args = vec!["diff-tree", "-r", "-p", "-M", "--no-color", "--no-commit-id"];
    args.extend(DIFF_FLAGS);
    args.extend(refs(&trees));
    args.push("--");
    args.extend(refs(&specs));
    Ok(cap_diff(run_ok(loc, Mode::ReadOnly, &args)?))
}

/// Ask the remote what is new, so that the counts are true. Like Pull, this runs what the
/// repository configures for a fetch: only ever on a click.
fn fetch(loc: &Loc) -> R<()> {
    if run_ok(loc, Mode::ReadOnly, &["remote"])?.trim().is_empty() {
        return Ok(());
    }
    let out = run(loc, Mode::User, &["fetch", "--quiet"])?;
    if out.ok {
        Ok(())
    } else {
        Err(last_lines(&out.stderr))
    }
}

/// The library's repositories and the one around `path`. The list is kept until `rescan`.
#[tauri::command]
pub async fn git_repos(app: AppHandle, root: u32, path: Option<String>, rescan: bool) -> R<GitRepos> {
    tauri::async_runtime::spawn_blocking(move || {
        let loc = Loc::try_from(app.state::<AppState>().loc(root)?)?;
        let sync = app.state::<GitSync>();
        let cached = sync.repos.lock().unwrap_or_else(|e| e.into_inner()).get(&root).cloned();
        let mut repos = match cached.filter(|_| !rescan) {
            Some(repos) => repos,
            None => find_repos(&loc)?,
        };
        let current = match &path {
            Some(path) => nearest_repo(&loc, path)?,
            None => None,
        };
        // One made or cloned since the scan, or deeper than it looks.
        if let Some(c) = current.as_ref().filter(|c| !repos.contains(c)) {
            repos.push(c.clone());
            repos.sort();
        }
        sync.repos.lock().unwrap_or_else(|e| e.into_inner()).insert(root, repos.clone());
        Ok(GitRepos { repos, current })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_fetch(app: AppHandle, root: u32, repo: Option<String>) -> R<()> {
    with_loc(app, root, repo, move |app, _, loc| {
        let fetched = fetch(loc);
        changed(app, root);
        fetched
    })
    .await
}

#[tauri::command]
pub async fn git_log(app: AppHandle, root: u32, repo: Option<String>, from: Option<String>, skip: u32) -> R<GitLog> {
    with_loc(app, root, repo, move |_, _, loc| log_page(loc, from.as_deref(), skip as usize)).await
}

#[tauri::command]
pub async fn git_commit_info(app: AppHandle, root: u32, repo: Option<String>, id: String) -> R<GitCommitInfo> {
    with_loc(app, root, repo, move |_, _, loc| commit_info(loc, &id)).await
}

#[tauri::command]
pub async fn git_commit_diff(
    app: AppHandle,
    root: u32,
    repo: Option<String>,
    id: String,
    path: String,
    orig: Option<String>,
) -> R<String> {
    for p in orig.iter().chain([&path]) {
        crate::remote::rel_parts(p)?;
    }
    with_loc(app, root, repo, move |_, _, loc| commit_diff(loc, &id, &path, orig.as_deref())).await
}

#[tauri::command]
pub async fn git_status(app: AppHandle, root: u32, repo: Option<String>) -> R<GitStatus> {
    with_loc(app, root, repo, move |app, folder, loc| status_of(app, root, folder, loc)).await
}

/// Diff of one file: staged (`index`) or unstaged changes; untracked files show as all new.
#[tauri::command]
pub async fn git_diff(app: AppHandle, root: u32, repo: Option<String>, path: String, staged: bool) -> R<String> {
    check_paths(std::slice::from_ref(&path))?;
    with_loc(app, root, repo, move |_, _, loc| diff(loc, &path, staged)).await
}

#[tauri::command]
pub async fn git_stage(app: AppHandle, root: u32, repo: Option<String>, paths: Vec<String>) -> R<()> {
    check_paths(&paths)?;
    with_loc(app, root, repo, move |app, _, loc| {
        stage(loc, &paths)?;
        changed(app, root);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn git_unstage(app: AppHandle, root: u32, repo: Option<String>, paths: Vec<String>) -> R<()> {
    check_paths(&paths)?;
    with_loc(app, root, repo, move |app, _, loc| {
        unstage(loc, &paths)?;
        changed(app, root);
        Ok(())
    })
    .await
}

/// Throw away unstaged changes of tracked files (untracked files are left alone).
#[tauri::command]
pub async fn git_discard(app: AppHandle, root: u32, repo: Option<String>, paths: Vec<String>) -> R<()> {
    check_paths(&paths)?;
    if paths.is_empty() {
        return Err("Choose the files to discard".into());
    }
    with_loc(app, root, repo, move |app, folder, loc| {
        discard(loc, &paths, &keeper(&app.state::<AppState>(), root)?.under(folder))?;
        changed(app, root);
        Ok(())
    })
    .await
}

/// Commit what is staged; with nothing staged, commit every change (like most editors).
/// Files staged outside the library are only committed with `include_outside`.
#[tauri::command]
pub async fn git_commit(
    app: AppHandle,
    root: u32,
    repo: Option<String>,
    message: String,
    include_outside: Option<bool>,
) -> R<String> {
    let message = message.trim().to_string();
    if message.is_empty() {
        return Err("Write a commit message".into());
    }
    with_loc(app, root, repo, move |app, _, loc| {
        let head = commit(loc, &identity_args(app, loc), &message, include_outside == Some(true));
        changed(app, root);
        head
    })
    .await
}

/// Whether the current branch is set to follow another.
fn has_upstream(loc: &Loc) -> R<bool> {
    let branch = run(loc, Mode::ReadOnly, &["symbolic-ref", "-q", "--short", "HEAD"])?;
    if !branch.ok {
        return Ok(false);
    }
    let key = format!("branch.{}.merge", branch.stdout.trim());
    Ok(run(loc, Mode::ReadOnly, &["config", "--get", &key])?.ok)
}

/// Pull with rebase, keeping uncommitted edits (autostash), and report truthfully where the
/// repository ends up: git exits 0 even when putting the edits back conflicts.
fn pull(loc: &Loc, mode: Mode, identity: &[String], keeper: &Keeper) -> R<String> {
    check_idle(loc)?;
    check_uncommitted_in_place(loc)?;
    // What comes in has to be known before it does. Auto-sync has fetched already.
    if mode == Mode::User {
        let fetch = run(loc, mode, &["fetch", "--quiet"])?;
        // With no upstream to fetch from, the pull says what is missing.
        if !fetch.ok && has_upstream(loc)? {
            return Err(format!("Pull failed (your files are unchanged): {}", last_lines(&fetch.stderr)));
        }
    }
    keep_before_pull(loc, keeper)?;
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

pub(crate) fn last_lines(s: &str) -> String {
    let lines: Vec<&str> = s.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("hint:")).collect();
    let n = lines.len();
    lines[n.saturating_sub(3)..].join(" ")
}

#[tauri::command]
pub async fn git_pull(app: AppHandle, root: u32, repo: Option<String>) -> R<String> {
    with_loc(app, root, repo, move |app, folder, loc| {
        let keeper = keeper(&app.state::<AppState>(), root)?.under(folder);
        let r = pull(loc, Mode::User, &identity_args(app, loc), &keeper);
        tell_history(app, &keeper);
        changed(app, root);
        let _ = app.emit("library-changed", root);
        r
    })
    .await
}

#[tauri::command]
pub async fn git_push(app: AppHandle, root: u32, repo: Option<String>) -> R<String> {
    with_loc(app, root, repo, move |app, _, loc| {
        let st = repo_status(loc)?;
        let r = push(loc, Mode::User, st.upstream.is_some());
        changed(app, root);
        r
    })
    .await
}

#[tauri::command]
pub async fn git_init(app: AppHandle, root: u32) -> R<()> {
    with_loc(app, root, None, move |app, _, loc| {
        run_ok(loc, Mode::User, &["init", "-q"])?;
        app.state::<GitSync>().repos.lock().unwrap_or_else(|e| e.into_inner()).remove(&root);
        changed(app, root);
        Ok(())
    })
    .await
}

/// Turn automatic pull/push on or off for a library, and set the interval (seconds, all libraries).
/// `commit`: also commit by itself (shared folders); it goes off with auto-sync.
#[tauri::command]
pub fn git_set_auto(app: AppHandle, state: State<AppState>, root: u32, enabled: bool, interval: Option<u32>, commit: Option<bool>) -> R<()> {
    let commit = if enabled { commit } else { Some(false) };
    if state.is_loose(root) {
        return Err(state::ONLY_THIS_FILE.into());
    }
    if commit == Some(true) && state.remote(root).is_some() {
        return Err("This isn't available for folders opened over SSH".into());
    }
    if commit == Some(false) {
        app.state::<GitSync>().questions.lock().unwrap_or_else(|e| e.into_inner()).remove(&root);
    }
    {
        let mut c = state.config.lock().unwrap_or_else(|e| e.into_inner());
        c.git_auto_sync.retain(|r| *r != root);
        if enabled {
            c.git_auto_sync.push(root);
        }
        if let Some(on) = commit {
            c.git_auto_commit.retain(|r| *r != root);
            if on {
                c.git_auto_commit.push(root);
            }
        }
        if let Some(i) = interval {
            c.git_sync_interval = i.clamp(MIN_INTERVAL, 24 * 3600);
        }
    }
    state.save_config()?;
    app.state::<GitSync>().wake();
    changed(&app, root);
    Ok(())
}

/// One automatic sync: fetch, then pull if behind (rebasing local commits if both sides
/// moved) and push if ahead. Uncommitted edits are kept (autostash) and never committed.
/// `pulled` is set once a pull has been tried, which may have changed files even if it failed.
/// Nobody is watching, so what the version history has to say becomes part of the result.
fn auto_sync(loc: &Loc, identity: &[String], keeper: &Keeper, pulled: &mut bool) -> R<Option<String>> {
    with_notice(sync_steps(loc, identity, keeper, pulled), keeper)
}

fn with_notice(result: R<Option<String>>, keeper: &Keeper) -> R<Option<String>> {
    let Some(warning) = keeper.take_notice() else { return result };
    match result {
        Ok(Some(done)) => Ok(Some(format!("{done}. {warning}"))),
        Ok(None) => Ok(Some(warning)),
        Err(e) => Err(format!("{e} {warning}")),
    }
}

fn sync_steps(loc: &Loc, identity: &[String], keeper: &Keeper, pulled: &mut bool) -> R<Option<String>> {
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
        pull(loc, Mode::Auto, identity, keeper)?;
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
    let loc = Loc::try_from(app.state::<AppState>().loc(root)?)?;
    let lock = app.state::<GitSync>().lock_for(root);
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut pulled = false;
    let history = keeper(&app.state::<AppState>(), root)?;
    let commits = app.state::<AppState>().config.lock().unwrap_or_else(|e| e.into_inner()).git_auto_commit.contains(&root);
    let result = if commits && shared::is_top(&loc) {
        let mut ask = None;
        let result = with_notice(shared::round(&loc, &history, &mut pulled, &mut ask), &history);
        let sync = app.state::<GitSync>();
        let mut open = sync.questions.lock().unwrap_or_else(|e| e.into_inner());
        match ask {
            Some(question) => {
                // Told once: a question that only moved on is not news.
                if open.insert(root, question).is_none() {
                    let _ = app.emit("git-question", root);
                }
            }
            None if result.is_ok() => {
                open.remove(&root);
            }
            None => {}
        }
        result
    } else {
        auto_sync(&loc, &identity_args(app, &loc), &history, &mut pulled)
    };
    if pulled {
        let _ = app.emit("library-changed", root);
    }
    result
}

/// The libraries to sync now; each is next due one `interval` after `now`. Turned-off ones are
/// forgotten, and a shorter interval applies to those already waiting.
fn due(enabled: &[u32], next: &mut HashMap<u32, Instant>, now: Instant, interval: Duration) -> Vec<u32> {
    next.retain(|r, _| enabled.contains(r));
    for at in next.values_mut() {
        *at = (*at).min(now + interval);
    }
    let due: Vec<u32> = enabled.iter().copied().filter(|r| next.get(r).is_none_or(|at| now >= *at)).collect();
    next.extend(due.iter().map(|r| (*r, now + interval)));
    due
}

/// How long the auto-sync thread can sleep; `None`: until something changes.
fn sleep_for(next: &HashMap<u32, Instant>, now: Instant) -> Option<Duration> {
    next.values().min().map(|at| at.saturating_duration_since(now))
}

pub fn start_auto_sync(app: AppHandle) {
    std::thread::spawn(move || {
        let mut next: HashMap<u32, Instant> = HashMap::new();
        // Once, so that the first sync doesn't compete with the app starting.
        std::thread::sleep(Duration::from_secs(3));
        loop {
            // Counted before the settings are read, so that no change in between is missed.
            let seen = app.state::<GitSync>().alarm.count();
            let (roots, interval) = {
                let st = app.state::<AppState>();
                let c = st.config.lock().unwrap_or_else(|e| e.into_inner());
                let roots: Vec<u32> =
                    c.git_auto_sync.iter().copied().filter(|id| c.roots.iter().any(|r| r.id == *id)).collect();
                (roots, c.git_sync_interval.max(MIN_INTERVAL))
            };
            for root in due(&roots, &mut next, Instant::now(), Duration::from_secs(interval as u64)) {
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
            app.state::<GitSync>().alarm.wait(seen, sleep_for(&next, Instant::now()));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::testing::Kept;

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

    /// A history for the tests that are about git alone.
    fn unkept() -> Kept {
        Kept::new(&std::env::temp_dir())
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
        let err = pull(&loc, Mode::User, &[], &unkept().keeper).unwrap_err();
        assert!(err.contains("rebase") && err.contains("nothing was changed"), "{err}");
        let err = auto_sync(&loc, &[], &unkept().keeper, &mut false).unwrap_err();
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
            let err = pull(&Loc::Local(dir.clone()), Mode::User, &[], &unkept().keeper).unwrap_err();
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
        let err = pull(&Loc::Local(a.clone()), Mode::User, &[], &unkept().keeper).unwrap_err();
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
            let err = auto_sync(&loc, &[], &unkept().keeper, &mut pulled).unwrap_err();
            assert!(pulled && err.contains("The pull went through") && err.contains("in: f.") && err.contains("git stash"), "{err}");
            assert!(git(&a, &["stash", "show", "-p"]).contains("+my edit"));
            assert_eq!(head(&bare), remote_before);
            let err = auto_sync(&loc, &[], &unkept().keeper, &mut false).unwrap_err();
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
        let done = auto_sync(&Loc::Local(a.clone()), &[], &unkept().keeper, &mut false).unwrap();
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
        let err = auto_sync(&Loc::Local(a.clone()), &[], &unkept().keeper, &mut false).unwrap_err();
        assert!(err.contains("credential.helper") && err.contains("by hand"), "{err}");
        // Refused before fetching.
        assert_eq!(git(&a, &["rev-parse", "origin/main"]), remote_main);
        assert_ne!(head(&a), head(&bare));
    }

    #[cfg(unix)]
    fn script(path: &std::path::Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::proc::test_script(path, &format!("#!/bin/sh\n{body}\n"));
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
        let err = auto_sync(&loc, &[], &unkept().keeper, &mut pulled).unwrap_err();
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

        // So must what is listed for the version history before a discard or a pull.
        let kept = Kept::new(&a);
        dirty(7);
        keep_before_discard(&loc, &["."], &kept.keeper).unwrap();
        check_uncommitted_in_place(&loc).unwrap();
        // With an upstream that is behind, so that everything about incoming files is listed too.
        git(&a, &["branch", "-q", "old", "HEAD~1"]);
        git(&a, &["branch", "-q", "--set-upstream-to=old"]);
        keep_before_pull(&loc, &kept.keeper).unwrap();
        assert!(!changes(&loc, &[], &["HEAD~2", "HEAD"], &["."], false).unwrap().is_empty());
        assert_eq!(blob(&loc, "HEAD:x.txt").unwrap(), text("one\n"));
        assert_eq!(kept.reasons("x.txt"), ["git-pull", "git-discard"]);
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
        std::fs::create_dir_all(a.join("empty")).unwrap();
        std::os::unix::fs::symlink("empty", a.join("link")).unwrap();
        let paths: Vec<String> = ["-n", "x.txt", ".git", "empty", "link"].map(String::from).into();
        let found = Command::new("sh").arg("-c").arg(remote_look_script(a.to_str().unwrap(), &paths)).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&found.stdout), "n\nf\nd\ne\nf\n");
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
        discard(&loc, &name, &Kept::new(&a.join("sub")).keeper).unwrap();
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

    fn text(s: &str) -> Vec<u8> {
        s.as_bytes().to_vec()
    }

    const NOTHING: [Vec<u8>; 0] = [];

    /// Names with everything that needs care in a pathspec or in git's output.
    fn odd_names() -> Vec<&'static str> {
        let mut v = vec!["a b.md", "it's.md", "n[1].md", "é ü 日本.md", " lead.md"];
        if cfg!(unix) {
            v.extend(["say \"hi\".md", "s*r?.md", ":(top)x.md", "back\\slash.md", "two\nlines.md"]);
        }
        v
    }

    /// Commit files in `b` and push them, for `a` to pull.
    fn send(b: &std::path::Path, files: &[(&str, &str)]) {
        for (rel, content) in files {
            save(b, rel, content);
        }
        git(b, &["push", "-q"]);
    }

    /// Commit files in `a`, push them and bring `b` up to date.
    fn share(a: &std::path::Path, b: &std::path::Path, files: &[(&str, &str)]) {
        send(a, files);
        git(b, &["pull", "-q"]);
    }

    #[test]
    fn discard_keeps_what_it_overwrites() {
        let t = Tmp::new();
        repo(&t.0);
        let lib = t.0.join("lib");
        let names = odd_names();
        for name in &names {
            save(&t.0, &format!("lib/{name}"), "one\n");
        }
        for name in ["lib/both.md", "lib/sub/x.md", "lib/sub/y.png", "lib/sub/gone.md", "lib/sub/same.md", "outside.md"] {
            save(&t.0, name, "one\n");
        }
        for name in &names {
            write(&lib, name, &format!("mine {name}"));
        }
        write(&lib, "both.md", "staged\n");
        git(&t.0, &["add", "lib/both.md"]);
        write(&lib, "both.md", "not staged\n");
        write(&lib, "sub/x.md", "mine x\n");
        write(&lib, "sub/y.png", "mine y\n");
        write(&lib, "sub/untracked.md", "new\n");
        write(&t.0, "outside.md", "mine\n");
        std::fs::remove_file(lib.join("sub/gone.md")).unwrap();

        let loc = Loc::Local(lib.clone());
        let kept = Kept::new(&lib);
        // Single files.
        let mut paths: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        paths.push("both.md".into());
        discard(&loc, &paths, &kept.keeper).unwrap();
        for name in &names {
            assert_eq!(read(&lib, name), "one\n", "{name:?}");
            assert_eq!(kept.of(name), [text(&format!("mine {name}"))], "{name:?}");
            assert_eq!(kept.reasons(name), ["git-discard"]);
        }
        assert_eq!((read(&lib, "both.md").as_str(), kept.of("both.md")), ("staged\n", vec![text("not staged\n")]));
        assert_eq!(kept.of("sub/x.md"), NOTHING);

        // A folder.
        discard(&loc, &["sub".into()], &kept.keeper).unwrap();
        assert_eq!((kept.of("sub/x.md"), kept.of("sub/y.png")), (vec![text("mine x\n")], vec![text("mine y\n")]));
        for name in ["sub/same.md", "sub/gone.md", "sub/untracked.md"] {
            assert_eq!(kept.of(name), NOTHING, "{name}");
        }
        assert_eq!((read(&lib, "sub/x.md"), read(&lib, "sub/gone.md")), ("one\n".into(), "one\n".into()));
        assert_eq!((read(&lib, "sub/untracked.md"), read(&t.0, "outside.md")), ("new\n".into(), "mine\n".into()));
    }

    #[test]
    fn discard_keeps_files_git_was_told_to_assume_unchanged() {
        let t = Tmp::new();
        repo(&t.0);
        save(&t.0, "a.md", "one\n");
        save(&t.0, "gone.md", "one\n");
        git(&t.0, &["update-index", "--assume-unchanged", "a.md", "gone.md"]);
        write(&t.0, "a.md", "mine\n");
        std::fs::remove_file(t.0.join("gone.md")).unwrap();
        let kept = Kept::new(&t.0);
        discard(&Loc::Local(t.0.clone()), &[".".into()], &kept.keeper).unwrap();
        assert_eq!(read(&t.0, "a.md"), "one\n");
        assert_eq!(kept.of("a.md"), [text("mine\n")]);
    }

    #[cfg(unix)]
    #[test]
    fn discard_leaves_links_out_but_keeps_a_file_in_their_place() {
        let t = Tmp::new();
        repo(&t.0);
        save(&t.0, "a.md", "one\n");
        std::os::unix::fs::symlink("a.md", t.0.join("link.md")).unwrap();
        git(&t.0, &["add", "link.md"]);
        git(&t.0, &["commit", "-q", "-m", "link"]);
        let loc = Loc::Local(t.0.clone());
        let kept = Kept::new(&t.0);
        // Pointing somewhere else: nothing of the user's text is in it.
        std::fs::remove_file(t.0.join("link.md")).unwrap();
        std::os::unix::fs::symlink("b.md", t.0.join("link.md")).unwrap();
        discard(&loc, &["link.md".into()], &kept.keeper).unwrap();
        assert_eq!(kept.of("link.md"), NOTHING);
        std::fs::remove_file(t.0.join("link.md")).unwrap();
        write(&t.0, "link.md", "typed here\n");
        discard(&loc, &["link.md".into()], &kept.keeper).unwrap();
        assert_eq!(kept.of("link.md"), [text("typed here\n")]);
    }

    #[test]
    fn discard_discards_nothing_when_a_file_cannot_be_kept() {
        let t = Tmp::new();
        repo(&t.0);
        for f in ["a.md", "big.md"] {
            save(&t.0, f, "one\n");
        }
        write(&t.0, "a.md", "mine\n");
        write(&t.0, "big.md", &"big\n".repeat(100));
        let loc = Loc::Local(t.0.clone());
        let unchanged = || {
            assert_eq!(read(&t.0, "a.md"), "mine\n");
            assert_eq!(read(&t.0, "big.md"), "big\n".repeat(100));
        };
        let paths = ["a.md".to_string(), "big.md".to_string()];

        let broken = Kept::broken(&t.0);
        let err = discard(&loc, &paths, &broken.keeper).unwrap_err();
        assert!(err.contains("a.md") && err.contains("nothing was discarded"), "{err}");
        unchanged();

        let kept = Kept::new(&t.0);
        let err = discard(&loc, &paths, &kept.limited(50)).unwrap_err();
        assert!(err.contains("big.md") && err.contains("size limit") && err.contains("nothing was discarded"), "{err}");
        unchanged();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_not_utf8_stops_a_discard_and_only_warns_in_a_pull() {
        use std::os::unix::ffi::OsStrExt;
        let (_t, _bare, a, b) = pair();
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9.md");
        std::fs::write(a.join(name), "one\n").unwrap();
        git(&a, &["add", "-A"]);
        git(&a, &["commit", "-q", "-m", "latin-1"]);
        git(&a, &["push", "-q"]);
        git(&b, &["pull", "-q"]);
        std::fs::write(a.join(name), "mine\n").unwrap();
        let loc = Loc::Local(a.clone());
        let kept = Kept::new(&a);
        let err = discard(&loc, &[".".into()], &kept.keeper).unwrap_err();
        assert!(err.contains("not UTF-8") && err.contains("nothing was discarded"), "{err}");
        assert_eq!(std::fs::read_to_string(a.join(name)).unwrap(), "mine\n");

        send(&b, &[("g", "theirs\n")]);
        pull(&loc, Mode::User, &[], &kept.keeper).unwrap();
        let notice = kept.keeper.take_notice().unwrap();
        assert!(notice.contains("not UTF-8"), "{notice}");
        assert_eq!(std::fs::read_to_string(a.join(name)).unwrap(), "mine\n");
    }

    #[test]
    fn pull_keeps_uncommitted_and_incoming_files() {
        let (t, bare, a, b) = pair();
        let mut shared: Vec<(String, &str)> = odd_names().into_iter().map(|n| (format!("lib/{n}"), "one\n")).collect();
        for f in ["lib/doc.md", "lib/gone.md", "lib/pic.png", "lib/staged.md", "lib/mine.md", "lib/same.md", "out.md"] {
            shared.push((f.to_string(), "one\n"));
        }
        let shared: Vec<(&str, &str)> = shared.iter().map(|(f, c)| (f.as_str(), *c)).collect();
        share(&a, &b, &shared);
        for name in odd_names() {
            save(&b, &format!("lib/{name}"), "theirs\n");
        }
        git(&b, &["rm", "-q", "lib/gone.md"]);
        git(&b, &["commit", "-q", "-m", "gone"]);
        send(&b, &[("lib/doc.md", "theirs\n"), ("lib/pic.png", "theirs\n"), ("lib/new.md", "theirs\n"), ("out.md", "theirs\n")]);
        write(&a, "lib/mine.md", "my edit\n");
        write(&a, "lib/staged.md", "staged\n");
        git(&a, &["add", "lib/staged.md"]);
        write(&a, "lib/untracked.md", "new\n");

        // What the same pull does without any of this.
        let plain = t.0.join("plain");
        git(&t.0, &["clone", "-q", "-c", "core.autocrlf=false", bare.to_str().unwrap(), "plain"]);
        configure(&plain);
        git(&plain, &["reset", "-q", "--hard", head(&a).trim()]);
        write(&plain, "lib/mine.md", "my edit\n");
        write(&plain, "lib/staged.md", "staged\n");
        git(&plain, &["add", "lib/staged.md"]);
        let expected = git(&plain, &["pull", "--rebase", "--autostash", "--no-edit"]);

        let lib = a.join("lib");
        let kept = Kept::new(&lib);
        let done = pull(&Loc::Local(lib.clone()), Mode::User, &[], &kept.keeper).unwrap();
        assert_eq!(done, first_line(&expected, "Up to date"));
        assert_eq!(head(&a), head(&plain));
        assert_eq!(git(&a, &["status", "--porcelain", "--untracked-files=no"]), git(&plain, &["status", "--porcelain", "--untracked-files=no"]));
        assert_eq!(kept.keeper.take_notice(), None);

        for name in odd_names() {
            assert_eq!(kept.of(name), [text("one\n")], "{name:?}");
            assert_eq!(kept.reasons(name), ["git-pull"]);
            assert_eq!(read(&lib, name), "theirs\n");
        }
        assert_eq!(kept.of("doc.md"), [text("one\n")]);
        assert_eq!(kept.of("gone.md"), [text("one\n")]);
        assert!(!lib.join("gone.md").exists());
        assert_eq!(kept.of("mine.md"), [text("my edit\n")]);
        assert_eq!(kept.of("staged.md"), [text("staged\n")]);
        // Nothing else: no image, new, unchanged, untracked or outside file.
        let mut want: Vec<String> = odd_names().into_iter().chain(["doc.md", "gone.md", "mine.md", "staged.md"]).map(str::to_string).collect();
        want.sort();
        assert_eq!(kept.files(), want);
    }

    #[test]
    fn a_pull_that_cannot_keep_uncommitted_edits_does_nothing() {
        for staged in [false, true] {
            let (_t, _bare, a, b) = pair();
            send(&b, &[("f", "theirs\n")]);
            write(&a, "g", "my edit\n");
            if staged {
                git(&a, &["add", "g"]);
            }
            let before = (head(&a), git(&a, &["status", "--porcelain"]));
            let loc = Loc::Local(a.clone());
            let broken = Kept::broken(&a);
            let err = pull(&loc, Mode::User, &[], &broken.keeper).unwrap_err();
            assert!(err.contains("keep g ") && err.contains("nothing was pulled"), "{err}");
            let err = auto_sync(&loc, &[], &broken.next_command(), &mut false).unwrap_err();
            assert!(err.contains("nothing was pulled"), "{err}");
            assert_eq!((head(&a), git(&a, &["status", "--porcelain"])), before);
            assert_eq!((read(&a, "f"), read(&a, "g")), ("one\n".into(), "my edit\n".into()));
            assert!(git(&a, &["stash", "list"]).is_empty());
        }
    }

    #[test]
    fn a_broken_history_only_warns_about_what_git_has() {
        let (_t, _bare, a, b) = pair();
        send(&b, &[("f.md", "theirs\n")]);
        git(&a, &["pull", "-q"]);
        send(&b, &[("f.md", "newer\n"), ("h.md", "new\n")]);
        let broken = Kept::broken(&a);
        pull(&Loc::Local(a.clone()), Mode::User, &[], &broken.keeper).unwrap();
        assert_eq!((read(&a, "f.md"), read(&a, "h.md")), ("newer\n".into(), "new\n".into()));
        let notice = broken.keeper.take_notice().unwrap();
        assert!(notice.contains("f.md") && notice.contains("git still has"), "{notice}");
        assert_eq!(notice.matches("could not keep").count(), 1, "{notice}");

        send(&b, &[("f.md", "newest\n"), ("h.md", "newer\n")]);
        let done = auto_sync(&Loc::Local(a.clone()), &[], &broken.next_command(), &mut false).unwrap().unwrap();
        assert!(done.starts_with("pulled 2 commits. ") && done.matches("could not keep").count() == 1, "{done}");
        assert_eq!(read(&a, "f.md"), "newest\n");
    }

    #[test]
    fn a_too_large_uncommitted_file_warns_and_still_pulls() {
        let (_t, _bare, a, b) = pair();
        let big = "big\n".repeat(100);
        send(&b, &[("f", "theirs\n")]);
        write(&a, "g", &big);
        write(&a, "z.md", "small\n");
        git(&a, &["add", "z.md"]);
        let kept = Kept::new(&a);
        let keeper = kept.limited(50);
        pull(&Loc::Local(a.clone()), Mode::User, &[], &keeper).unwrap();
        assert_eq!((read(&a, "f"), read(&a, "g"), read(&a, "z.md")), ("theirs\n".into(), big, "small\n".into()));
        let notice = keeper.take_notice().unwrap();
        assert!(notice.contains("g (g is larger than the whole history size limit)"), "{notice}");
        assert_eq!((kept.of("g"), kept.of("z.md")), (vec![], vec![text("small\n")]));
    }

    /// An ignored file is not in git, and a pull overwrites it without a word.
    #[test]
    fn an_ignored_file_that_comes_in_must_be_kept() {
        let (_t, _bare, a, b) = pair();
        share(&a, &b, &[(".gitignore", "local.md\n")]);
        send(&b, &[("local.md", "theirs\n")]);
        write(&a, "local.md", "only here\n");
        let loc = Loc::Local(a.clone());
        let before = head(&a);
        let err = pull(&loc, Mode::User, &[], &Kept::broken(&a).keeper).unwrap_err();
        assert!(err.contains("local.md") && err.contains("nothing was pulled"), "{err}");
        assert_eq!((head(&a), read(&a, "local.md")), (before, "only here\n".into()));

        let kept = Kept::new(&a);
        pull(&loc, Mode::User, &[], &kept.keeper).unwrap();
        assert_eq!(read(&a, "local.md"), "theirs\n");
        assert_eq!(kept.of("local.md"), [text("only here\n")]);
    }

    #[test]
    fn nothing_to_pull_takes_nothing() {
        let (_t, _bare, a, _b) = pair();
        write(&a, "f", "my edit\n");
        let kept = Kept::new(&a);
        pull(&Loc::Local(a.clone()), Mode::User, &[], &kept.keeper).unwrap();
        assert_eq!((kept.files(), read(&a, "f")), (vec![], "my edit\n".into()));
        // Not even a broken history matters then.
        pull(&Loc::Local(a.clone()), Mode::User, &[], &Kept::broken(&a).keeper).unwrap();
        // With a commit of its own, git stashes and resets, so the edit is kept.
        save(&a, "g", "not pushed\n");
        pull(&Loc::Local(a.clone()), Mode::User, &[], &kept.keeper).unwrap();
        assert_eq!(kept.of("f"), [text("my edit\n")]);
    }

    #[test]
    fn commits_outside_the_library_still_keep_its_uncommitted_edits() {
        let (_t, _bare, a, b) = pair();
        share(&a, &b, &[("lib/x.md", "one\n")]);
        send(&b, &[("f", "theirs\n")]);
        write(&a, "lib/x.md", "my edit\n");
        let kept = Kept::new(&a.join("lib"));
        pull(&Loc::Local(a.join("lib")), Mode::User, &[], &kept.keeper).unwrap();
        assert_eq!(kept.of("x.md"), [text("my edit\n")]);
    }

    #[test]
    fn a_pull_without_upstream_keeps_uncommitted_edits_and_reports_as_git_does() {
        let t = Tmp::new();
        repo(&t.0);
        save(&t.0, "a.md", "one\n");
        write(&t.0, "a.md", "mine\n");
        let kept = Kept::new(&t.0);
        let err = pull(&Loc::Local(t.0.clone()), Mode::User, &[], &kept.keeper).unwrap_err();
        assert!(err.starts_with("Pull failed (your files are unchanged)"), "{err}");
        assert_eq!(kept.of("a.md"), [text("mine\n")]);
    }

    #[test]
    fn auto_sync_keeps_files_and_does_not_repeat_itself() {
        let (_t, _bare, a, b) = pair();
        share(&a, &b, &[("f.md", "one\n")]);
        send(&b, &[("f.md", "theirs\n")]);
        save(&a, "f.md", "mine\n");
        write(&a, "g", "uncommitted\n");
        let kept = Kept::new(&a);
        let loc = Loc::Local(a.clone());
        // The two sides conflict, so every interval tries and fails again.
        for _ in 0..3 {
            let err = auto_sync(&loc, &[], &kept.next_command(), &mut false).unwrap_err();
            assert!(err.contains("your files are unchanged"), "{err}");
        }
        assert_eq!(kept.of("g"), [text("uncommitted\n")]);
        assert_eq!(kept.of("f.md"), [text("mine\n")]);
        assert_eq!(kept.reasons("g"), ["git-pull"]);
    }

    /// Everything an operation that stops must leave alone: HEAD, the index, the stash and every
    /// file of the worktree (`None`: it cannot be read).
    fn state(dir: &std::path::Path) -> (String, String, String, BTreeMap<PathBuf, Option<Vec<u8>>>) {
        fn walk(at: &std::path::Path, found: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            for entry in std::fs::read_dir(at).unwrap().map(Result::unwrap) {
                let path = entry.path();
                if entry.file_name() == ".git" {
                } else if entry.file_type().unwrap().is_dir() {
                    found.insert(path.clone(), None);
                    walk(&path, found);
                } else {
                    found.insert(path.clone(), std::fs::read(&path).ok());
                }
            }
        }
        let mut files = BTreeMap::new();
        walk(dir, &mut files);
        (head(dir), git(dir, &["ls-files", "-s"]), git(dir, &["stash", "list"]), files)
    }

    /// (a) a file became a folder; (b) a folder became a file. Both in `lib`.
    fn swap(a: &std::path::Path, case: char) {
        if case == 'a' {
            std::fs::remove_file(a.join("lib/f.md")).unwrap();
            write(a, "lib/f.md/untracked.md", "only here\n");
        } else {
            std::fs::remove_dir_all(a.join("lib/d")).unwrap();
            write(a, "lib/d", "only here\n");
        }
    }

    #[test]
    fn a_swapped_file_and_folder_stop_discard_and_pull() {
        for case in ['a', 'b'] {
            let (name, what) = if case == 'a' { ("f.md", "folder") } else { ("d", "file") };
            // The library holds the files, or the swap is outside it.
            for (library, staged) in [("lib", false), ("lib", true), ("other", false)] {
                let (_t, _bare, a, b) = pair();
                share(&a, &b, &[("lib/f.md", "one\n"), ("lib/d/file.md", "one\n"), ("other/x.md", "one\n")]);
                send(&b, &[("g", "theirs\n")]);
                // A local commit: the pull then stashes and resets before it looks at what comes.
                save(&a, "local.md", "local\n");
                if staged {
                    git(&a, &["rm", "-q", "-r", if case == 'a' { "lib/f.md" } else { "lib/d" }]);
                    std::fs::create_dir_all(a.join("lib")).unwrap();
                    if case == 'a' {
                        write(&a, "lib/f.md/untracked.md", "only here\n");
                    } else {
                        write(&a, "lib/d", "only here\n");
                    }
                } else {
                    swap(&a, case);
                }
                let lib = a.join(library);
                let loc = Loc::Local(lib.clone());
                let kept = Kept::new(&lib);
                let before = state(&a);
                let check = |err: String| {
                    let message = format!("{name} is now a {what}");
                    assert!(err.contains(&message) && err.contains("Move or rename") && err.contains("Nothing was changed"), "{case} {library}: {err}");
                    assert_eq!(state(&a), before, "{case} {library}");
                };
                check(pull(&loc, Mode::User, &[], &kept.keeper).unwrap_err());
                check(auto_sync(&loc, &[], &kept.next_command(), &mut false).unwrap_err());
                if library == "lib" && !staged {
                    let paths: &[&str] = if case == 'a' { &["f.md", "."] } else { &["d/file.md", "d", "."] };
                    for path in paths {
                        check(discard(&loc, &[path.to_string()], &kept.keeper).unwrap_err());
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_swap_under_a_name_that_is_not_utf8_stops_too() {
        use std::os::unix::ffi::OsStrExt;
        let (_t, _bare, a, b) = pair();
        let name = a.join(std::ffi::OsStr::from_bytes(b"caf\xe9.md"));
        std::fs::write(&name, "one\n").unwrap();
        git(&a, &["add", "-A"]);
        git(&a, &["commit", "-q", "-m", "latin-1"]);
        git(&a, &["push", "-q"]);
        git(&b, &["pull", "-q"]);
        send(&b, &[("g", "theirs\n")]);
        save(&a, "local", "local\n");
        std::fs::remove_file(&name).unwrap();
        std::fs::create_dir(&name).unwrap();
        std::fs::write(name.join("untracked.md"), "only here\n").unwrap();
        let loc = Loc::Local(a.clone());
        let kept = Kept::new(&a);
        for err in [discard(&loc, &[".".into()], &kept.keeper).unwrap_err(), pull(&loc, Mode::User, &[], &kept.keeper).unwrap_err()] {
            assert!(err.contains("not UTF-8") && err.contains("Nothing was changed"), "{err}");
            assert_eq!(std::fs::read_to_string(name.join("untracked.md")).unwrap(), "only here\n");
        }
    }

    #[test]
    fn an_empty_folder_in_the_way_does_not_stop_a_discard() {
        let t = Tmp::new();
        repo(&t.0);
        save(&t.0, "f.md", "one\n");
        std::fs::remove_file(t.0.join("f.md")).unwrap();
        std::fs::create_dir(t.0.join("f.md")).unwrap();
        discard(&Loc::Local(t.0.clone()), &["f.md".into()], &Kept::new(&t.0).keeper).unwrap();
        assert_eq!(read(&t.0, "f.md"), "one\n");
    }

    #[test]
    fn discard_leaves_submodules_alone() {
        let t = Tmp::new();
        let (sm, a) = (t.0.join("sm"), t.0.join("a"));
        repo(&sm);
        save(&sm, "s.md", "one\n");
        repo(&a);
        save(&a, "a.md", "one\n");
        git(&a, &["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", sm.to_str().unwrap(), "sub"]);
        git(&a, &["commit", "-q", "-m", "sub"]);
        git(&a, &["config", "submodule.recurse", "true"]);
        write(&a, "sub/s.md", "mine\n");
        for path in ["a.md", "."] {
            write(&a, "a.md", "mine\n");
            discard(&Loc::Local(a.clone()), &[path.into()], &Kept::new(&a).keeper).unwrap();
            assert_eq!((read(&a, "a.md"), read(&a, "sub/s.md")), ("one\n".into(), "mine\n".into()), "{path}");
        }
    }

    /// An ignored file that a local commit took out of git, or added and removed: the rebase
    /// writes git's copy over it and then deletes it.
    #[test]
    fn a_pull_keeps_what_replaying_local_commits_would_remove() {
        for added in [false, true] {
            let (_t, _bare, a, b) = pair();
            share(&a, &b, &[(".gitignore", "x.md\n")]);
            if !added {
                save(&a, "x.md", "committed\n");
                git(&a, &["push", "-q"]);
                git(&b, &["pull", "-q"]);
            }
            send(&b, &[("g", "theirs\n")]);
            if added {
                save(&a, "x.md", "committed\n");
            }
            git(&a, &["rm", "-q", "--cached", "x.md"]);
            git(&a, &["commit", "-q", "-m", "out of git"]);
            write(&a, "x.md", "only here\n");
            let loc = Loc::Local(a.clone());
            let before = state(&a);
            let err = pull(&loc, Mode::User, &[], &Kept::broken(&a).keeper).unwrap_err();
            assert!(err.contains("x.md") && err.contains("nothing was pulled"), "{added}: {err}");
            assert_eq!(state(&a), before);
            let kept = Kept::new(&a);
            pull(&loc, Mode::User, &[], &kept.keeper).unwrap();
            assert_eq!(kept.of("x.md"), [text("only here\n")], "{added}");
        }
    }

    #[test]
    fn a_pull_after_a_force_push_keeps_what_it_takes_back() {
        let (_t, _bare, a, b) = pair();
        share(&a, &b, &[("f.md", "one\n")]);
        share(&a, &b, &[("f.md", "two\n")]);
        git(&b, &["reset", "-q", "--hard", "HEAD~1"]);
        git(&b, &["push", "-q", "-f"]);
        let kept = Kept::new(&a);
        pull(&Loc::Local(a.clone()), Mode::User, &[], &kept.keeper).unwrap();
        assert_eq!(read(&a, "f.md"), "one\n", "git takes the removed commit back");
        assert_eq!(kept.of("f.md"), [text("two\n")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_pull_stops_for_anything_untracked_it_cannot_keep() {
        use std::os::unix::fs::PermissionsExt;
        // (what is only here, what comes in, the name in the message)
        for (here, coming, named) in [
            ("lib/pic.png", "lib/pic.png", "pic.png"),
            ("lib/big.png", "lib/big.png", "big.png"),
            ("lib/locked.png", "lib/locked.png", "locked.png"),
            ("outside.png", "outside.png", "outside.png"),
            ("lib/n.md", "lib/n.md/c.md", "n.md"),
            ("lib/n.md/mine.png", "lib/n.md", "n.md"),
            ("lib/d/mine.png", "lib/d", "d"),
        ] {
            let (_t, _bare, a, b) = pair();
            share(&a, &b, &[(".gitignore", "*.png\n/lib/n.md\n"), ("lib/d/tracked.md", "one\n")]);
            if coming == "lib/d" {
                git(&b, &["rm", "-q", "-r", "lib/d"]);
            }
            write(&b, coming, "theirs\n");
            git(&b, &["add", "-f", "-A"]);
            git(&b, &["commit", "-q", "-m", "in"]);
            git(&b, &["push", "-q"]);
            write(&a, here, &"only here\n".repeat(10));
            if named == "locked.png" {
                std::fs::set_permissions(a.join(here), std::fs::Permissions::from_mode(0)).unwrap();
            }
            let lib = a.join("lib");
            let loc = Loc::Local(lib.clone());
            let before = state(&a);
            let kept = Kept::new(&lib);
            let broken = Kept::broken(&lib);
            let keeper = match named {
                "pic.png" => broken.next_command(),
                "big.png" => kept.limited(20),
                _ => kept.next_command(),
            };
            let err = pull(&loc, Mode::User, &[], &keeper).expect_err(here);
            assert!(err.contains(named) && err.contains("nothing was") , "{here}: {err}");
            assert_eq!(state(&a), before, "{here}");
        }
    }

    #[test]
    fn an_ignored_image_that_can_be_kept_is_and_then_overwritten() {
        let (_t, _bare, a, b) = pair();
        share(&a, &b, &[(".gitignore", "*.png\n")]);
        write(&b, "pic.png", "theirs\n");
        git(&b, &["add", "-f", "pic.png"]);
        git(&b, &["commit", "-q", "-m", "pic"]);
        git(&b, &["push", "-q"]);
        write(&a, "pic.png", "only here\n");
        let kept = Kept::new(&a);
        pull(&Loc::Local(a.clone()), Mode::User, &[], &kept.keeper).unwrap();
        assert_eq!((read(&a, "pic.png"), kept.of("pic.png")), ("theirs\n".into(), vec![text("only here\n")]));
    }

    #[test]
    fn a_failed_fetch_stops_the_users_pull() {
        let (t, _bare, a, _b) = pair();
        write(&a, "g", "mine\n");
        git(&a, &["remote", "set-url", "origin", t.0.join("nowhere").to_str().unwrap()]);
        let loc = Loc::Local(a.clone());
        let kept = Kept::new(&a);
        let before = state(&a);
        let err = pull(&loc, Mode::User, &[], &kept.keeper).unwrap_err();
        assert!(err.starts_with("Pull failed (your files are unchanged): "), "{err}");
        assert_eq!((state(&a), kept.files()), (before, vec![]));
        // With no upstream, git says what it always said.
        git(&a, &["branch", "--unset-upstream"]);
        let err = pull(&loc, Mode::User, &[], &kept.keeper).unwrap_err();
        assert!(err.starts_with("Pull failed"), "{err}");
    }

    #[test]
    fn a_pull_keeps_staged_content_that_git_would_drop() {
        let staged: &[u8] = b"staged \xff\r\n\0";
        let (_t, _bare, a, b) = pair();
        share(&a, &b, &[("s.md", "one\n"), ("gone.md", "one\n")]);
        send(&b, &[("g", "theirs\n")]);
        std::fs::write(a.join("s.md"), staged).unwrap();
        write(&a, "gone.md", "staged too\n");
        git(&a, &["add", "s.md", "gone.md"]);
        write(&a, "s.md", "edited\n");
        std::fs::remove_file(a.join("gone.md")).unwrap();
        let loc = Loc::Local(a.clone());

        let before = state(&a);
        let err = pull(&loc, Mode::User, &[], &Kept::new(&a).limited(5)).unwrap_err();
        assert!(err.contains("nothing was pulled"), "{err}");
        assert_eq!(state(&a), before);

        let kept = Kept::new(&a);
        pull(&loc, Mode::User, &[], &kept.keeper).unwrap();
        assert_eq!(kept.of("s.md"), [text("edited\n"), staged.to_vec()]);
        assert_eq!(kept.of("gone.md"), [text("staged too\n")]);
    }

    #[test]
    fn a_failing_auto_sync_does_not_repeat_staged_content() {
        let (_t, _bare, a, b) = pair();
        share(&a, &b, &[("f.md", "one\n"), ("s.md", "one\n")]);
        send(&b, &[("f.md", "theirs\n")]);
        save(&a, "f.md", "mine\n");
        write(&a, "s.md", "staged\n");
        git(&a, &["add", "s.md"]);
        write(&a, "s.md", "edited\n");
        let kept = Kept::new(&a);
        for _ in 0..3 {
            // The stash that the failed pull puts back has lost the index: stage again.
            write(&a, "s.md", "staged\n");
            git(&a, &["add", "s.md"]);
            write(&a, "s.md", "edited\n");
            auto_sync(&Loc::Local(a.clone()), &[], &kept.next_command(), &mut false).unwrap_err();
        }
        assert_eq!(kept.of("s.md"), [text("edited\n"), text("staged\n")]);
    }

    #[test]
    fn the_size_limit_holds_for_one_operation() {
        let (_t, _bare, a, b) = pair();
        share(&a, &b, &[("x.md", "one\n"), ("y.md", "one\n")]);
        send(&b, &[("g", "theirs\n")]);
        let (x, y) = ("x".repeat(60), "y".repeat(60));
        write(&a, "x.md", &x);
        write(&a, "y.md", &y);
        let loc = Loc::Local(a.clone());
        let kept = Kept::new(&a);
        let before = state(&a);
        let err = discard(&loc, &[".".into()], &kept.limited(100)).unwrap_err();
        assert!(err.contains("y.md") && err.contains("size limit") && err.contains("nothing was discarded"), "{err}");
        assert_eq!(state(&a), before);

        let keeper = kept.limited(100);
        pull(&loc, Mode::User, &[], &keeper).unwrap();
        let notice = keeper.take_notice().unwrap();
        assert!(notice.contains("y.md") && notice.contains("size limit"), "{notice}");
        assert_eq!((read(&a, "x.md"), read(&a, "y.md")), (x, y));

        // What one operation kept is safe from pruning until it is done.
        let keeper = kept.limited(1000);
        discard(&loc, &[".".into()], &keeper).unwrap();
        kept.history.prune(1_700_000_000, crate::history::Limits { days: 0, max_bytes: 1 }, None).unwrap();
        assert_eq!((kept.of("x.md").len(), kept.of("y.md").len()), (2, 1));
    }

    /// NoteDeck rebuilds its own files, so one in the way of a pull is nothing to stop for.
    #[test]
    fn a_pull_does_not_stop_for_notedecks_own_files() {
        for library in ["", "lib"] {
            let (_t, _bare, a, b) = pair();
            let own = |rel: &str| if library.is_empty() { rel.to_string() } else { format!("{library}/{rel}") };
            let (index, nested) = (own(".notedeck/index.db"), own("d/.notedeck/index.db"));
            share(&a, &b, &[(&index, "theirs\n"), (&own("d/tracked.md"), "one\n"), (&nested, "theirs\n")]);
            // Upstream puts a file where the folder was.
            git(&b, &["rm", "-q", "-r", &own("d")]);
            send(&b, &[(&own("d"), "now a file\n")]);
            git(&a, &["rm", "-q", "--cached", &index, &nested]);
            write(&a, ".gitignore", "**/.notedeck/index.db\n");
            git(&a, &["add", ".gitignore"]);
            git(&a, &["commit", "-q", "-m", "out of git"]);
            write(&a, &index, "rebuilt\n");
            write(&a, &nested, "rebuilt\n");
            let lib = a.join(library);
            let kept = Kept::new(&lib);
            // With other ignored files in that folder, it still stops.
            write(&a, ".git/info/exclude", "*.png\n");
            write(&a, &own("d/pic.png"), "only here\n");
            let before = state(&a);
            let err = pull(&Loc::Local(lib.clone()), Mode::User, &[], &kept.keeper).unwrap_err();
            assert!(err.contains("holds files that are not in git"), "{library}: {err}");
            assert_eq!(state(&a), before);
            std::fs::remove_file(a.join(own("d/pic.png"))).unwrap();

            auto_sync(&Loc::Local(lib.clone()), &[], &kept.next_command(), &mut false).unwrap();
            assert_eq!(read(&a, &own("d")), "now a file\n", "{library}");
            assert!(kept.files().iter().all(|f| !is_own_file(f)), "{:?}", kept.files());
        }
    }

    /// A reorganisation that is only staged: git carries all of it through a pull.
    #[test]
    fn a_pull_goes_through_with_a_staged_reorganisation() {
        for case in ["folder to file", "file to folder"] {
            for (ahead, edited) in [(false, false), (true, false), (false, true), (true, true)] {
                let (_t, _bare, a, b) = pair();
                share(&a, &b, &[("lib/d/x.md", "dx\n"), ("lib/topic.md", "topic\n")]);
                send(&b, &[("g", "theirs\n")]);
                if ahead {
                    save(&a, "local", "local\n");
                }
                let file = if case == "folder to file" {
                    git(&a, &["rm", "-q", "-r", "lib/d"]);
                    write(&a, "lib/d", "staged\n");
                    git(&a, &["add", "lib/d"]);
                    "lib/d"
                } else {
                    git(&a, &["mv", "lib/topic.md", "t"]);
                    std::fs::create_dir(a.join("lib/topic.md")).unwrap();
                    git(&a, &["mv", "t", "lib/topic.md/index.md"]);
                    "lib/topic.md/index.md"
                };
                if edited {
                    write(&a, file, "edited\n");
                }
                let lib = a.join("lib");
                let kept = Kept::new(&lib);
                let staged = git(&a, &["diff", "--cached", "--name-status", "--no-renames"]);
                let content = read(&a, file);
                // Discard has nothing to do here, and does not stop.
                if !edited {
                    discard(&Loc::Local(lib.clone()), &[".".into()], &kept.keeper).unwrap();
                }
                pull(&Loc::Local(lib.clone()), Mode::User, &[], &kept.keeper)
                    .unwrap_or_else(|e| panic!("{case} {ahead} {edited}: {e}"));
                assert_eq!(read(&a, "g"), "theirs\n");
                assert_eq!(read(&a, file), content, "{case} {ahead} {edited}");
                assert_eq!(git(&a, &["diff", "--cached", "--name-status", "--no-renames"]), staged, "{case} {ahead} {edited}");
                assert!(git(&a, &["stash", "list"]).is_empty());
                // What was staged and then edited: the index now has the edit, the history the rest.
                if edited && case == "folder to file" {
                    assert_eq!(kept.of("d"), [text("edited\n"), text("staged\n")]);
                }
            }
        }
    }

    /// When upstream changed what was reorganised, git reports a conflict and keeps both.
    #[test]
    fn a_staged_reorganisation_that_clashes_keeps_both_sides() {
        let (_t, _bare, a, b) = pair();
        share(&a, &b, &[("d/x.md", "dx\n")]);
        send(&b, &[("d/x.md", "theirs\n")]);
        git(&a, &["rm", "-q", "-r", "d"]);
        write(&a, "d", "mine\n");
        git(&a, &["add", "d"]);
        let err = pull(&Loc::Local(a.clone()), Mode::User, &[], &Kept::new(&a).keeper).unwrap_err();
        assert!(err.contains("git stash"), "{err}");
        assert_eq!(read(&a, "d/x.md"), "theirs\n");
        assert_eq!(git(&a, &["show", "stash@{0}:d"]), "mine\n");
    }

    #[test]
    fn a_staged_reorganisation_with_something_untracked_in_it_still_stops() {
        for extra in ["untracked", "ignored", "assumed unchanged"] {
            let (_t, _bare, a, b) = pair();
            share(&a, &b, &[("topic.md", "topic\n")]);
            send(&b, &[("g", "theirs\n")]);
            save(&a, "local", "local\n");
            git(&a, &["mv", "topic.md", "t"]);
            std::fs::create_dir(a.join("topic.md")).unwrap();
            git(&a, &["mv", "t", "topic.md/index.md"]);
            match extra {
                "assumed unchanged" => {
                    git(&a, &["update-index", "--assume-unchanged", "topic.md/index.md"]);
                    write(&a, "topic.md/index.md", "only here\n");
                }
                _ => write(&a, "topic.md/more.md", "only here\n"),
            }
            if extra == "ignored" {
                write(&a, ".git/info/exclude", "more.md\n");
            }
            let before = state(&a);
            let err = pull(&Loc::Local(a.clone()), Mode::User, &[], &Kept::new(&a).keeper).unwrap_err();
            assert!(err.contains("topic.md is now a folder") && err.contains("Nothing was changed"), "{extra}: {err}");
            assert_eq!(state(&a), before, "{extra}");
        }
    }

    /// A library that is no repository, holding `projects/app`, a clone of a bare remote, and
    /// `other`, another clone of it outside the library.
    fn nested() -> (Tmp, PathBuf, PathBuf, PathBuf, PathBuf) {
        let (t, bare, a, b) = pair();
        let lib = t.0.join("lib");
        let app = lib.join("projects/app");
        std::fs::create_dir_all(app.parent().unwrap()).unwrap();
        std::fs::rename(&a, &app).unwrap();
        (t, bare, lib, app, b)
    }

    fn state_of(t: &Tmp, lib: &std::path::Path) -> AppState {
        AppState::for_test(&t.0.join("state"), &[lib])
    }

    /// Finds a POSIX `sh` for running server-side command-line checks in tests.
    /// On Unix, always returns `"sh"` so the check fails if it is missing.
    /// On Windows, checks `PATH`, then Git for Windows's bundled `bin/sh.exe`
    /// (preferred so MSYS puts GNU `find` ahead of `System32\find.exe`) or `usr/bin/sh.exe`.
    fn find_sh() -> Option<PathBuf> {
        #[cfg(not(windows))]
        {
            Some(PathBuf::from("sh"))
        }
        #[cfg(windows)]
        {
            if let Some(paths) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&paths) {
                    let cand = dir.join("sh.exe");
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
            if let Ok(out) = Command::new("git").arg("--exec-path").output() {
                if out.status.success() {
                    let exec_path = String::from_utf8_lossy(&out.stdout);
                    let mut usr_bin_sh = None;
                    for dir in std::path::Path::new(exec_path.trim()).ancestors() {
                        let bin_sh = dir.join("bin").join("sh.exe");
                        if bin_sh.is_file() {
                            return Some(bin_sh);
                        }
                        if usr_bin_sh.is_none() {
                            let cand = dir.join("usr").join("bin").join("sh.exe");
                            if cand.is_file() {
                                usr_bin_sh = Some(cand);
                            }
                        }
                    }
                    if usr_bin_sh.is_some() {
                        return usr_bin_sh;
                    }
                }
            }
            for fallback in [r"C:\Program Files\Git\bin\sh.exe", r"C:\Program Files (x86)\Git\bin\sh.exe"] {
                let cand = PathBuf::from(fallback);
                if cand.is_file() {
                    return Some(cand);
                }
            }
            None
        }
    }

    #[test]
    fn finds_nested_repositories() {
        let (t, _bare, lib, _app, _b) = nested();
        repo(&lib.join("second"));
        // A worktree or submodule has a file.
        write(&lib, "linked/.git", "gitdir: ../second/.git\n");
        for hidden in ["node_modules/dep", ".cache/x", "target/y", "a/b/c/d/e"] {
            repo(&lib.join(hidden));
        }
        write(&lib, "projects/app/sub/note.md", "x\n");
        let loc = Loc::Local(lib.clone());
        assert_eq!(find_repos(&loc).unwrap(), ["linked", "projects/app", "second"]);
        for (path, want) in [
            ("projects/app/sub/note.md", Some("projects/app")),
            ("projects/app", Some("projects/app")),
            ("projects", None),
            ("", None),
            // Deeper than the scan goes, but found from the open file.
            ("a/b/c/d/e/f.md", Some("a/b/c/d/e")),
        ] {
            assert_eq!(nearest_repo(&loc, path).unwrap().as_deref(), want, "{path}");
        }
        assert!(nearest_repo(&loc, "../x").is_err());

        // The same through the command line used on a server.
        if let Some(sh) = find_sh() {
            let base = if cfg!(windows) { lib.to_str().unwrap().replace('\\', "/") } else { lib.to_str().unwrap().to_string() };
            let mut cmd = Command::new(&sh);
            cmd.arg("-c").arg(remote_scan_script(&base));
            #[cfg(windows)]
            if let Some(parent) = sh.parent().filter(|p| p.ends_with(std::path::Path::new("usr").join("bin"))) {
                // Ensure MSYS coreutils (GNU `find`) win over `System32\find.exe`.
                let mut path = std::ffi::OsString::from(parent);
                if let Some(existing) = std::env::var_os("PATH") {
                    path.push(";");
                    path.push(existing);
                }
                cmd.env("PATH", path);
            }
            let out = cmd.output().unwrap();
            let mut found = parse_scan(&String::from_utf8_lossy(&out.stdout));
            found.sort();
            assert_eq!(found, ["linked", "projects/app", "second"], "{}", String::from_utf8_lossy(&out.stderr));
        } else {
            eprintln!("skipping remote_scan_script check: POSIX sh not found on PATH or in Git for Windows");
        }

        // A library inside a repository is listed as "" too.
        let inner = lib.join("projects/app/sub");
        assert_eq!(find_repos(&Loc::Local(inner)).unwrap(), [""]);

        let state = state_of(&t, &lib);
        assert_eq!(repo_folder(&state, 1, "projects/app/").unwrap().0, "projects/app");
        assert_eq!(repo_folder(&state, 1, "").unwrap().0, "");
        for bad in ["..", "projects/../..", "projects", "no/such", "/etc"] {
            assert!(repo_folder(&state, 1, bad).is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(t.0.join("b"), lib.join("out")).unwrap();
            assert!(repo_folder(&state, 1, "out").is_err(), "leads out of the library");
        }
    }

    #[test]
    fn status_commit_pull_and_push_in_a_nested_repository() {
        let (t, bare, lib, app, b) = nested();
        let state = state_of(&t, &lib);
        let (folder, loc) = repo_folder(&state, 1, "projects/app").unwrap();
        assert_eq!(folder, "projects/app");
        write(&app, "f", "mine\n");
        let st = repo_status(&loc).unwrap();
        assert!(st.is_repo && st.outside_staged.is_empty());
        assert_eq!(st.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["f"]);
        assert_eq!(st.head.as_deref(), Some(head(&app).trim()));
        assert_eq!(st.upstream_head, st.head);
        assert!(diff(&loc, "f", false).unwrap().contains("+mine"));
        commit(&loc, &[], "from the panel", false).unwrap();

        save(&b, "g", "theirs\n");
        git(&b, &["push", "-q"]);
        // Not seen until a fetch.
        assert_eq!(repo_status(&loc).unwrap().behind, 0);
        fetch(&loc).unwrap();
        let st = repo_status(&loc).unwrap();
        assert_eq!((st.ahead, st.behind), (1, 1));
        let log = log_page(&loc, None, 0).unwrap();
        let waiting: Vec<&str> = log.incoming.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(waiting, ["g"]);
        let marks: Vec<(&str, bool)> = log.commits.iter().map(|c| (c.subject.as_str(), c.unpushed)).collect();
        assert_eq!(marks, [("from the panel", true), ("g", false), ("f", false)]);

        pull(&loc, Mode::User, &[], &Kept::new(&lib).keeper.clone().under(&folder)).unwrap();
        assert_eq!(read(&app, "g"), "theirs\n");
        push(&loc, Mode::User, true).unwrap();
        assert_eq!(head(&bare), head(&app));
        assert!(log_page(&loc, None, 0).unwrap().commits.iter().all(|c| !c.unpushed));

        git(&app, &["remote", "set-url", "origin", t.0.join("gone").to_str().unwrap()]);
        assert!(fetch(&loc).is_err());
        assert_eq!(log_page(&loc, None, 0).unwrap().commits.len(), 4);
    }

    #[test]
    fn history_is_kept_under_the_library_path_of_a_nested_repository() {
        let (t, _bare, lib, app, b) = nested();
        let state = state_of(&t, &lib);
        let (folder, loc) = repo_folder(&state, 1, "projects/app").unwrap();
        let kept = Kept::new(&lib);
        let keeper = kept.keeper.clone().under(&folder);

        write(&app, "f", "discard me\n");
        discard(&loc, &["f".into()], &keeper).unwrap();
        assert_eq!(read(&app, "f"), "one\n");
        assert_eq!(kept.reasons("projects/app/f"), ["git-discard"]);
        assert!(kept.reasons("f").is_empty());

        // An uncommitted edit, and an ignored file that the pull would overwrite.
        write(&app, ".git/info/exclude", "secret.txt\n");
        write(&app, "secret.txt", "only here\n");
        write(&app, "f", "uncommitted\n");
        save(&b, "secret.txt", "theirs\n");
        git(&b, &["push", "-q"]);
        pull(&loc, Mode::User, &[], &keeper).unwrap();
        assert_eq!(read(&app, "secret.txt"), "theirs\n");
        assert_eq!(kept.reasons("projects/app/f"), ["git-pull", "git-discard"]);
        assert_eq!(kept.reasons("projects/app/secret.txt"), ["git-pull"]);
        assert!(kept.reasons("secret.txt").is_empty());
    }

    #[test]
    fn lists_history_in_pages() {
        let t = Tmp::new();
        let a = t.0.join("a");
        repo(&a);
        let loc = Loc::Local(a.clone());
        assert_eq!(log_page(&loc, None, 0).unwrap(), GitLog::default());
        for n in 0..LOG_PAGE + 3 {
            git(&a, &["commit", "-q", "--allow-empty", "-m", &format!("c{n}")]);
        }
        let first = log_page(&loc, None, 0).unwrap();
        assert_eq!((first.commits.len(), first.more, first.shallow), (LOG_PAGE, true, false));
        assert_eq!(first.commits[0].subject, format!("c{}", LOG_PAGE + 2));
        // With no remote nothing is "not pushed".
        assert!(!first.commits[0].unpushed);
        // A commit made meanwhile does not move the next page.
        git(&a, &["commit", "-q", "--allow-empty", "-m", "later"]);
        let next = log_page(&loc, Some(&first.head), first.commits.len()).unwrap();
        let subjects: Vec<&str> = next.commits.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!((subjects, next.more), (vec!["c2", "c1", "c0"], false));

        // Detached, and a shallow clone.
        git(&a, &["checkout", "-q", "--detach", "HEAD~1"]);
        assert_eq!(log_page(&loc, None, 0).unwrap().commits[0].subject, format!("c{}", LOG_PAGE + 2));
        git(&a, &["checkout", "-q", "main"]);
        let url = format!("file://{}", a.display());
        git(&t.0, &["clone", "-q", "--depth", "1", &url, "shallow"]);
        let loc = Loc::Local(t.0.join("shallow"));
        let log = log_page(&loc, None, 0).unwrap();
        assert_eq!((log.commits.len(), log.shallow, log.more), (1, true, false));
        commit_info(&loc, &log.commits[0].id).unwrap();
    }

    #[test]
    fn shows_commits_with_merges_and_unusual_text() {
        let t = Tmp::new();
        let a = t.0.join("a");
        // Windows has no `<` in file names.
        let odd = if cfg!(windows) { "sub/a[1] üb.md" } else { "sub/a[1] <b>.md" };
        repo(&a);
        write(&a, odd, "one\n");
        git(&a, &["add", "-A"]);
        let message = "fix <script> \"q\" %H %x00 ünï 🎉\ttab\n\nbody line\n--not-an-option";
        git(&a, &["commit", "-q", "-m", message, "--author", "O'Brien \"é\" <o@x>"]);
        let loc = Loc::Local(a.clone());
        let first = log_page(&loc, None, 0).unwrap().commits.remove(0);
        assert_eq!(first.subject, "fix <script> \"q\" %H %x00 ünï 🎉\ttab");

        // The first commit.
        let info = commit_info(&loc, &first.short).unwrap();
        assert_eq!((info.message.as_str(), info.parents, info.email.as_str()), (message, 0, "o@x"));
        assert_eq!(info.files, [GitChange { path: odd.into(), status: "A".into(), orig: None }]);
        assert!(commit_diff(&loc, &info.id, &info.files[0].path, None).unwrap().contains("+one"));

        // A rename, seen from a library that is a subfolder.
        git(&a, &["mv", odd, "sub/new.md"]);
        git(&a, &["commit", "-q", "-m", "", "--allow-empty-message"]);
        let sub = Loc::Local(a.join("sub"));
        let info = commit_info(&sub, head(&a).trim()).unwrap();
        assert_eq!((info.prefix.as_str(), info.message.as_str()), ("sub/", ""));
        let f = &info.files[0];
        assert_eq!((f.status.as_str(), f.path.as_str(), f.orig.as_deref()), ("R", "sub/new.md", Some(odd)));
        assert!(commit_diff(&sub, &info.id, &f.path, f.orig.as_deref()).unwrap().contains("rename to sub/new.md"));
        assert_eq!(log_page(&sub, None, 0).unwrap().commits[0].subject, "");

        // A merge is compared with its first parent.
        git(&a, &["checkout", "-q", "-b", "other"]);
        save(&a, "from-other", "o\n");
        git(&a, &["checkout", "-q", "main"]);
        save(&a, "on-main", "m\n");
        git(&a, &["merge", "-q", "--no-edit", "other"]);
        let top = log_page(&loc, None, 0).unwrap().commits.remove(0);
        assert!(top.merge);
        let info = commit_info(&loc, &top.id).unwrap();
        assert_eq!(info.parents, 2);
        assert_eq!(info.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["from-other"]);
        assert!(commit_diff(&loc, &top.id, "from-other", None).unwrap().contains("+o"));

        for bad in ["", "HEAD", "-1", "--all", "main", "abc", "abcd..ef01", "zzzz", &"a".repeat(65)] {
            assert!(commit_info(&loc, bad).is_err(), "{bad:?}");
            assert!(commit_diff(&loc, bad, "on-main", None).is_err(), "{bad:?}");
            assert!(log_page(&loc, Some(bad), 0).is_err(), "{bad:?}");
        }
        assert!(commit_info(&loc, "0123456789").is_err(), "no such commit");
    }

    #[cfg(unix)]
    #[test]
    fn listing_commits_runs_nothing_the_repository_names() {
        let t = Tmp::new();
        let a = t.0.join("a");
        repo(&a);
        save(&a, ".gitattributes", "*.txt diff=evil\n");
        save(&a, "x.txt", "one\n");
        // A commit with a signature, for git to want to check.
        let raw = git(&a, &["cat-file", "commit", "HEAD"]);
        let signed = raw.replacen("\n\n", "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n\n", 1);
        write(&t.0, "signed", &signed);
        let id = git(&a, &["hash-object", "-t", "commit", "-w", t.0.join("signed").to_str().unwrap()]);
        git(&a, &["update-ref", "HEAD", id.trim()]);
        let marker = t.0.join("ran");
        let tool = t.0.join("tool");
        script(&tool, &format!("touch '{}'", marker.display()));
        for key in ["gpg.program", "diff.external", "diff.evil.textconv", "diff.evil.command", "core.fsmonitor"] {
            git(&a, &["config", key, tool.to_str().unwrap()]);
        }
        git(&a, &["config", "log.showSignature", "true"]);
        try_git(&a, &["log", "-1"]);
        assert!(marker.exists(), "plain git runs it");
        std::fs::remove_file(&marker).unwrap();

        let loc = Loc::Local(a.clone());
        let log = log_page(&loc, None, 0).unwrap();
        assert_eq!(log.commits[0].subject, "x.txt");
        commit_info(&loc, &log.head).unwrap();
        assert!(commit_diff(&loc, &log.head, "x.txt", None).unwrap().contains("+one"));
        repo_status(&loc).unwrap();
        find_repos(&loc).unwrap();
        assert!(!marker.exists());
    }

    #[test]
    fn auto_sync_thread_sleeps_until_something_is_due() {
        let (start, minute) = (Instant::now(), Duration::from_secs(60));
        let mut next = HashMap::new();
        // Nothing turned on: nothing to do and no time to wake at.
        assert!(due(&[], &mut next, start, minute).is_empty());
        assert_eq!(sleep_for(&next, start), None);
        // Turned on: due at once, then in an interval.
        assert_eq!(due(&[1], &mut next, start, minute), [1]);
        assert_eq!(sleep_for(&next, start), Some(minute));
        // Another one is turned on: only it is due, and the sleep ends with the first.
        let later = start + Duration::from_secs(20);
        assert_eq!(due(&[1, 2], &mut next, later, minute), [2]);
        assert_eq!(sleep_for(&next, later), Some(Duration::from_secs(40)));
        // A shorter interval applies to those waiting.
        assert!(due(&[1, 2], &mut next, later, Duration::from_secs(15)).is_empty());
        assert_eq!(sleep_for(&next, later), Some(Duration::from_secs(15)));
        // Turned off.
        assert!(due(&[], &mut next, later, minute).is_empty());
        assert_eq!(sleep_for(&next, later), None);
    }

    #[test]
    fn alarm_wakes_the_sleeper() {
        let alarm = Arc::new(Alarm::default());
        // A ring between counting and waiting is not lost.
        let seen = alarm.count();
        alarm.ring();
        alarm.wait(seen, None);
        let seen = alarm.count();
        let woke = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (a, w) = (alarm.clone(), woke.clone());
        let sleeper = std::thread::spawn(move || {
            a.wait(seen, None);
            w.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!woke.load(std::sync::atomic::Ordering::SeqCst));
        alarm.ring();
        sleeper.join().unwrap();
        // With a time, it wakes by itself.
        alarm.wait(alarm.count(), Some(Duration::from_millis(10)));
    }
}
