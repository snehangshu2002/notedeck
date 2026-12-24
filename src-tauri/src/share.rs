//! "Share folder" and "Join shared folder": a folder in a private GitHub repository.
//!
//! No server, no GitHub API and no tokens: the installed `git` and the user's own credentials do
//! everything. What is cloned comes from someone else, so git runs as auto-sync runs it
//! (`Mode::Auto`: no hooks, no `ext::` programs, no password prompts), without submodules.

use std::fs;
use std::path::{Path, PathBuf};

use notedeck_types::{Root, ShareCheck};
use tauri::{AppHandle, Manager};

use crate::commands::{add_root_path, blocking};
use crate::proc::plain_path;
use crate::git::{decoded, last_lines, local_git, GitSync, Mode, Out};
use crate::state::AppState;

type R<T> = Result<T, String>;

/// GitHub refuses larger files.
const MAX_FILE: u64 = 100 * 1024 * 1024;
const PROTOCOLS: &str = "https";
const NO_GIT: &str = "Git is not installed (or cannot be run). Install Git, then try again.";
const EXCLUDE: &str = ".notedeck/";

const BAD_ADDRESS: &str = "Write the address as https://github.com/owner/repository";

struct Address {
    url: String,
    repo: String,
}

/// The only kind of address that is accepted: `https://github.com/<owner>/<repo>`.
fn parse_address(input: &str) -> R<Address> {
    const PREFIX: &str = "https://github.com/";
    let input = input.trim();
    let head = input.get(..PREFIX.len()).filter(|h| h.eq_ignore_ascii_case(PREFIX)).ok_or(BAD_ADDRESS)?;
    let rest = &input[head.len()..];
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (owner, repo) = rest.split_once('/').ok_or(BAD_ADDRESS)?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let fine = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s != "."
            && !s.contains("..")
            && !s.eq_ignore_ascii_case(".git")
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !fine(owner) || !fine(repo) {
        return Err(BAD_ADDRESS.into());
    }
    Ok(Address { url: format!("{PREFIX}{owner}/{repo}"), repo: repo.to_string() })
}

fn git(dir: &Path, protocols: &str, args: &[&str]) -> R<Out> {
    let mut cmd = local_git(&dir.to_path_buf(), Mode::Auto, args);
    cmd.env("GIT_ALLOW_PROTOCOL", protocols);
    #[cfg(test)]
    cmd.envs([("GIT_AUTHOR_NAME", "T"), ("GIT_AUTHOR_EMAIL", "t@example.com"), ("GIT_COMMITTER_NAME", "T"), ("GIT_COMMITTER_EMAIL", "t@example.com")]);
    cmd.output().map(decoded).map_err(|_| NO_GIT.to_string())
}

fn git_ok(dir: &Path, protocols: &str, args: &[&str]) -> R<String> {
    let out = git(dir, protocols, args)?;
    if out.ok {
        Ok(out.stdout)
    } else {
        Err(explain(&out.stderr))
    }
}

/// Git's common complaints in simple words.
fn explain(stderr: &str) -> String {
    let low = stderr.to_lowercase();
    let has = |all: &[&str]| all.iter().any(|s| low.contains(s));
    let simple = if has(&["please tell me who you are", "author identity unknown", "unable to auto-detect email", "empty ident name"]) {
        "Git does not know your name and email yet. In a terminal run:\n\
         git config --global user.name \"Your Name\"\n\
         git config --global user.email \"you@example.com\""
    } else if has(&["could not read username", "could not read password", "authentication failed", "terminal prompts disabled", "permission denied", "error: 403", "repository not found", "' not found"]) {
        "You are not signed in to GitHub in Git, or you have no access to this repository. Check the address, \
         accept the invitation from GitHub, and sign in once in a terminal."
    } else if has(&["fetch first", "non-fast-forward"]) {
        NOT_EMPTY
    } else if has(&["could not resolve host", "failed to connect", "couldn't connect", "timed out", "network is unreachable"]) {
        "Cannot reach GitHub. Check your internet connection."
    } else {
        return format!("Git failed: {}", last_lines(stderr));
    };
    simple.to_string()
}

const NOT_EMPTY: &str = "The repository is not empty. Make a new, empty repository on GitHub and use its address.";

fn temp_name(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{prefix}-{}-{nanos}", std::process::id())
}

/// Keep NoteDeck's own folder (tags, companion notes, index) out of the repository.
fn exclude_own(folder: &Path) -> R<()> {
    let info = folder.join(".git").join("info");
    let file = info.join("exclude");
    let mut text = fs::read_to_string(&file).unwrap_or_default();
    if text.lines().any(|l| l == EXCLUDE) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(EXCLUDE);
    text.push('\n');
    fs::create_dir_all(&info).and_then(|_| fs::write(&file, text)).map_err(|e| format!("Cannot write {}: {e}", file.display()))
}

/// The link of a folder that is the top of a repository connected to GitHub already.
fn shared_link(folder: &Path) -> R<Option<String>> {
    if !folder.join(".git").exists() {
        return Ok(None);
    }
    let origin = git(folder, "none", &["config", "--get", "remote.origin.url"])?;
    Ok(parse_address(&origin.stdout).ok().map(|a| a.url))
}

/// The files a new repository in `folder` would hold, and their size. Refuses what cannot be
/// shared. The folder is not touched: git lists it from a throwaway repository elsewhere.
fn listing(folder: &Path) -> R<(Vec<String>, u64)> {
    if folder.ancestors().any(|p| p.join(".git").symlink_metadata().is_ok()) {
        return Err("This folder is already in a Git repository, so it cannot be shared from here.".into());
    }
    let nested = walkdir::WalkDir::new(folder).into_iter().filter_map(Result::ok).find(|e| e.file_name() == ".git");
    if let Some(found) = nested {
        let at = found.path().parent().and_then(|p| p.strip_prefix(folder).ok()).unwrap_or(folder);
        return Err(format!("\u{201c}{}\u{201d} is a Git repository of its own. A folder with repositories in it cannot be shared.", at.display()));
    }
    let temp = std::env::temp_dir().join(temp_name("notedeck-share"));
    fs::create_dir(&temp).map_err(|e| format!("Cannot make a temporary folder: {e}"))?;
    let listed = git_ok(&temp, "none", &["init", "-q"]).and_then(|_| {
        let git_dir = format!("--git-dir={}", plain_path(&temp.join(".git")).display());
        let tree = format!("--work-tree={}", plain_path(folder).display());
        let exclude = format!("--exclude={EXCLUDE}");
        git_ok(folder, "none", &[&git_dir, &tree, "ls-files", "-z", "--others", "--exclude-standard", &exclude])
    });
    let _ = fs::remove_dir_all(&temp);
    let files: Vec<String> = listed?.split('\0').filter(|s| !s.is_empty()).map(str::to_string).collect();
    if files.is_empty() {
        return Err("There are no files to share in this folder.".into());
    }
    let mut bytes = 0;
    let mut large = Vec::new();
    for name in &files {
        let size = folder.join(name).symlink_metadata().map(|m| m.len()).unwrap_or(0);
        bytes += size;
        if size > MAX_FILE {
            large.push(name.as_str());
        }
    }
    if !large.is_empty() {
        return Err(format!("GitHub does not take files over 100 MB. Move these out of the folder first: {}", large.join(", ")));
    }
    Ok((files, bytes))
}

/// Make `folder` a repository and send it to `remote`, which must be empty. On failure the
/// `.git` made here is removed; the user's files are never touched.
fn share_to(folder: &Path, remote: &str, protocols: &str) -> R<()> {
    listing(folder)?;
    // Asked first, so a wrong address or a missing sign-in changes nothing.
    if !git_ok(folder, protocols, &["ls-remote", "--", remote])?.trim().is_empty() {
        return Err(NOT_EMPTY.into());
    }
    // `listing` saw no `.git`, so the one made from here on is ours.
    let made = (|| {
        git_ok(folder, protocols, &["init", "-q", "-b", "main"])?;
        exclude_own(folder)?;
        git_ok(folder, protocols, &["add", "-A"])?;
        git_ok(folder, protocols, &["commit", "-q", "-m", "Share folder from NoteDeck"])?;
        git_ok(folder, protocols, &["remote", "add", "--", "origin", remote])?;
        git_ok(folder, protocols, &["push", "-q", "--no-recurse-submodules", "-u", "--", "origin", "main"])?;
        Ok(())
    })();
    if made.is_err() {
        let _ = fs::remove_dir_all(folder.join(".git"));
    }
    made
}

/// Clone `remote` into `<parent>/<name>`. It is cloned into a temporary folder beside it first,
/// so a failure leaves nothing half-done.
fn join_from(remote: &str, parent: &Path, name: &str, protocols: &str) -> R<PathBuf> {
    let target = parent.join(name);
    let taken = || format!("\u{201c}{}\u{201d} already exists. Choose another place.", target.display());
    if target.symlink_metadata().is_ok() {
        return Err(taken());
    }
    let temp = parent.join(temp_name(&format!(".{name}.joining")));
    fs::create_dir(&temp).map_err(|e| format!("Cannot write in that folder: {e}"))?;
    let cloned = (|| {
        let into = plain_path(&temp);
        let into = into.to_string_lossy();
        git_ok(parent, protocols, &["clone", "-q", "--no-recurse-submodules", "--", remote, &into])?;
        if !git(&temp, "none", &["rev-parse", "--verify", "-q", "HEAD"])?.ok {
            return Err("The repository is empty. Ask the person who shares it to use \u{201c}Share folder\u{201d} first.".into());
        }
        // NoteDeck writes its index there: a link could lead anywhere on this computer.
        if temp.join(".notedeck").is_symlink() {
            return Err("This repository has a link in place of its .notedeck folder, so it was not opened.".into());
        }
        exclude_own(&temp)?;
        // Renaming would replace an empty folder that appeared meanwhile.
        if target.symlink_metadata().is_ok() {
            return Err(taken());
        }
        fs::rename(&temp, &target).map_err(|e| format!("Cannot make the folder: {e}"))
    })();
    if cloned.is_err() {
        let _ = fs::remove_dir_all(&temp);
    }
    cloned.map(|_| target)
}

fn local_folder(app: &AppHandle, root: u32, path: &str) -> R<PathBuf> {
    let folder = app.state::<AppState>().resolve(root, path)?;
    if !folder.is_dir() {
        return Err("Not a folder".into());
    }
    Ok(folder)
}

/// Open the repository's folder as a library and let it commit, pull and push by itself.
fn add_synced(app: &AppHandle, folder: &Path) -> R<Root> {
    let root = add_root_path(app, &app.state::<AppState>(), folder)?;
    crate::git::git_set_auto(app.clone(), app.state::<AppState>(), root.id, true, None, Some(true))?;
    crate::git::forget_repos(app, root.id);
    Ok(root)
}

#[tauri::command]
pub async fn share_check(app: AppHandle, root: u32, path: String) -> R<ShareCheck> {
    blocking(move || {
        let folder = local_folder(&app, root, &path)?;
        if let Some(link) = shared_link(&folder)? {
            return Ok(ShareCheck { link: Some(link), ..Default::default() });
        }
        let (files, bytes) = listing(&folder)?;
        let notes = files.iter().filter(|f| crate::meta_sync::is_adjacent_sidecar(&folder.join(f))).count();
        Ok(ShareCheck { link: None, files: files.len() as u64, bytes, notes: notes as u64 })
    })
    .await
}

/// Share the folder and return its link.
#[tauri::command]
pub async fn share_folder(app: AppHandle, root: u32, path: String, address: String) -> R<String> {
    blocking(move || {
        let address = parse_address(&address)?;
        let folder = local_folder(&app, root, &path)?;
        let turn = app.state::<GitSync>().lock_for(root);
        let guard = turn.lock().unwrap_or_else(|e| e.into_inner());
        share_to(&folder, &address.url, PROTOCOLS)?;
        drop(guard);
        crate::git::forget_repos(&app, root);
        // A folder inside a library becomes a library too: only those pull and push by themselves.
        add_synced(&app, &folder)?;
        Ok(address.url)
    })
    .await
}

#[tauri::command]
pub async fn join_folder(app: AppHandle, address: String, parent: String) -> R<Root> {
    blocking(move || {
        let address = parse_address(&address)?;
        let parent = fs::canonicalize(&parent).map_err(|_| "Folder not found".to_string())?;
        let folder = join_from(&address.url, &parent, &address.repo, PROTOCOLS)?;
        add_synced(&app, &folder)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Temp {
            let dir = std::env::temp_dir().join(temp_name(tag));
            fs::create_dir_all(&dir).unwrap();
            Temp(dir.canonicalize().unwrap())
        }

        fn write(&self, rel: &str, text: &str) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }

        fn bare(&self) -> String {
            git_ok(&self.0, "file", &["init", "-q", "--bare", "-b", "main", "remote.git"]).unwrap();
            // Git takes `\\?\C:\…` for the address of a server.
            plain_path(&self.0.join("remote.git")).to_string_lossy().into_owned()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn share_address_parsing() {
        for ok in [
            "https://github.com/ana/notes",
            " https://github.com/ana/notes.git ",
            "https://github.com/ana/notes/",
            "HTTPS://GitHub.com/ana/notes",
        ] {
            let a = parse_address(ok).unwrap();
            assert_eq!((a.url.as_str(), a.repo.as_str()), ("https://github.com/ana/notes", "notes"), "{ok}");
        }
        for bad in [
            "",
            "http://github.com/ana/notes",
            "git@github.com:ana/notes.git",
            "ssh://github.com/ana/notes",
            "https://user:token@github.com/ana/notes",
            "https://github.com@evil.example/ana/notes",
            "https://gitlab.com/ana/notes",
            "https://github.com/ana",
            "https://github.com/ana/notes/tree/main",
            "https://github.com/ana/notes?x=1",
            "https://github.com/ana/notes#readme",
            "https://github.com/ana/..",
            "https://github.com/../notes",
            "https://github.com/ana/a..b",
            "https://github.com/ana/.git",
            "https://github.com/ana/.git.git",
            "https://github.com/ana/-x",
            "https://github.com/-ana/notes",
            "https://github.com/ana/no tes",
            "https://github.com/ana/%2e%2e",
        ] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn share_then_join_without_own_folder() {
        let t = Temp::new("share-join");
        let remote = t.bare();
        t.write("folder/a.md", "hello");
        t.write("folder/sub/b.md", "there");
        t.write("folder/.notedeck/meta.json", "{}");
        t.write("folder/sub/.notedeck/x", "x");
        t.write("folder/.gitignore", "secret.txt\n");
        t.write("folder/secret.txt", "no");
        let folder = t.0.join("folder");

        let (files, bytes) = listing(&folder).unwrap();
        assert_eq!(files, [".gitignore", "a.md", "sub/b.md"]);
        assert_eq!(bytes, 21);
        assert!(!folder.join(".git").exists());

        share_to(&folder, &remote, "file").unwrap();
        fs::create_dir(t.0.join("ben")).unwrap();
        let joined = join_from(&remote, &t.0.join("ben"), "notes", "file").unwrap();
        assert_eq!(fs::read_to_string(joined.join("sub/b.md")).unwrap(), "there");
        assert!(!joined.join(".notedeck").exists());
        assert!(!joined.join("secret.txt").exists());
        assert!(fs::read_to_string(joined.join(".git/info/exclude")).unwrap().contains(EXCLUDE));
        let upstream = git_ok(&joined, "none", &["rev-parse", "--abbrev-ref", "@{upstream}"]).unwrap();
        assert_eq!(upstream.trim(), "origin/main");
        assert_eq!(fs::read_dir(t.0.join("ben")).unwrap().count(), 1, "no temporary folder is left");

        // The same repository cannot take a second folder.
        t.write("other/c.md", "c");
        assert_eq!(share_to(&t.0.join("other"), &remote, "file").unwrap_err(), NOT_EMPTY);
        assert!(!t.0.join("other/.git").exists());
    }

    #[test]
    fn share_refuses_inside_and_around_repositories() {
        let t = Temp::new("share-refuse");
        let remote = t.bare();
        t.write("outer/inner/a.md", "a");
        let outer = t.0.join("outer");
        git_ok(&outer, "none", &["init", "-q"]).unwrap();
        assert!(share_to(&outer.join("inner"), &remote, "file").unwrap_err().contains("already in a Git repository"));
        assert!(share_to(&outer, &remote, "file").is_err());
        assert!(outer.join(".git").exists());

        t.write("around/repo/.git/HEAD", "x");
        assert!(share_to(&t.0.join("around"), &remote, "file").unwrap_err().contains("repo"));
        assert!(!t.0.join("around/.git").exists());

        fs::create_dir(t.0.join("empty")).unwrap();
        assert!(share_to(&t.0.join("empty"), &remote, "file").unwrap_err().contains("no files"));
    }

    #[cfg(unix)]
    #[test]
    fn share_failed_push_removes_only_our_git() {
        let t = Temp::new("share-fail");
        let remote = t.bare();
        let hook = Path::new(&remote).join("hooks/pre-receive");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        crate::proc::test_script(&hook, "#!/bin/sh\nexit 1\n");
        t.write("folder/a.md", "hello");
        assert!(share_to(&t.0.join("folder"), &remote, "file").is_err());
        assert!(!t.0.join("folder/.git").exists());
        assert_eq!(fs::read_to_string(t.0.join("folder/a.md")).unwrap(), "hello");
    }

    #[cfg(unix)]
    #[test]
    fn share_join_refuses_a_linked_index_folder() {
        let t = Temp::new("share-link");
        let remote = t.bare();
        t.write("folder/a.md", "a");
        fs::create_dir(t.0.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(t.0.join("elsewhere"), t.0.join("folder/.notedeck")).unwrap();
        let folder = t.0.join("folder");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "-A"],
            &["-c", "user.name=a", "-c", "user.email=a@example.com", "commit", "-qm", "x"],
            &["push", "-q", &remote, "main"],
        ] {
            git_ok(&folder, "file", args).unwrap();
        }
        assert!(join_from(&remote, &t.0, "joined", "file").unwrap_err().contains(".notedeck"));
        assert!(!t.0.join("joined").exists());
    }

    #[test]
    fn share_join_refuses_an_existing_target() {
        let t = Temp::new("share-target");
        let remote = t.bare();
        t.write("notes/keep.md", "mine");
        assert!(join_from(&remote, &t.0, "notes", "file").unwrap_err().contains("already exists"));
        assert_eq!(fs::read_to_string(t.0.join("notes/keep.md")).unwrap(), "mine");
        // An empty repository, and one that is not there, leave nothing behind.
        assert!(join_from(&remote, &t.0, "new", "file").unwrap_err().contains("empty"));
        assert!(join_from("/nonexistent/repo", &t.0, "gone", "file").is_err());
        let mut left: Vec<_> = fs::read_dir(&t.0).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["notes", "remote.git"]);
    }
}
