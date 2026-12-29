//! Starting other programs.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A command for a program that is not part of NoteDeck: without a console window on Windows, and
/// with the user's environment when NoteDeck runs from an AppImage.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    hide_window(&mut cmd);
    if let Some(app) = std::env::var_os("APPDIR").filter(|d| !d.is_empty()) {
        for (name, value) in host_env(std::env::vars_os(), &app) {
            match value {
                Some(v) => cmd.env(name, v),
                None => cmd.env_remove(name),
            };
        }
    }
    cmd
}

#[cfg(windows)]
pub fn hide_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}

#[cfg(not(windows))]
pub fn hide_window(_cmd: &mut Command) {}

/// An app started from Finder has only the system's folders on `PATH`: add where Homebrew, other
/// installers and MacTeX put programs. Only before the first thread starts.
#[cfg(target_os = "macos")]
pub fn add_mac_paths() {
    if let Some(path) = with_mac_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        std::env::set_var("PATH", path);
    }
}

/// The missing folders go first, as a shell has them; one that is there keeps its place.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn with_mac_paths(path: &OsStr) -> Option<OsString> {
    let have: Vec<PathBuf> = std::env::split_paths(path).filter(|p| !p.as_os_str().is_empty()).collect();
    let missing = ["/opt/homebrew/bin", "/usr/local/bin", "/Library/TeX/texbin"].map(PathBuf::from).into_iter().filter(|p| !have.contains(p));
    let all: Vec<PathBuf> = missing.chain(have.iter().cloned()).collect();
    std::env::join_paths(all).ok()
}

/// What to change so that a program of the system doesn't load what is in the AppImage at `app`:
/// its start script points Python and the library search there. Lists lose the entries inside it.
fn host_env(vars: impl Iterator<Item = (OsString, OsString)>, app: &OsStr) -> Vec<(OsString, Option<OsString>)> {
    let inside = |p: &Path| p.starts_with(app);
    vars.filter_map(|(name, value)| {
        if name == "PYTHONDONTWRITEBYTECODE" {
            return Some((name, None));
        }
        let all: Vec<PathBuf> = std::env::split_paths(&value).collect();
        if !all.iter().any(|p| inside(p)) {
            return None;
        }
        let kept: Vec<&PathBuf> = all.iter().filter(|p| !inside(p) && !p.as_os_str().is_empty()).collect();
        let value = if kept.is_empty() { None } else { std::env::join_paths(kept).ok() };
        Some((name, value))
    })
    .collect()
}

/// `path` as other programs understand it: Windows gives resolved paths a `\\?\` in front, which
/// LibreOffice and TeX can't read.
pub fn plain_path(path: &Path) -> PathBuf {
    match path.to_str().and_then(without_verbatim) {
        Some(p) => PathBuf::from(p),
        None => path.to_path_buf(),
    }
}

fn without_verbatim(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    match rest.strip_prefix(r"UNC\") {
        Some(share) => Some(format!(r"\\{share}")),
        None => (rest.as_bytes().get(1) == Some(&b':')).then(|| rest.to_string()),
    }
}

/// A shell script that a test starts afterwards. Another process writes it: a file that this one has
/// open for writing goes along to whatever other tests start meanwhile, and Linux then refuses to
/// run it ("text file busy").
#[cfg(all(test, unix))]
pub fn test_script(path: &Path, text: &str) {
    let write = "printf %s \"$2\" > \"$1\" && chmod 755 \"$1\"";
    assert!(Command::new("sh").args(["-c", write, "sh"]).arg(path).arg(text).status().unwrap().success());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn programs_of_the_system_get_nothing_of_the_app_image() {
        let app = OsStr::new("/tmp/.mount_x");
        let vars = [
            ("PYTHONHOME", "/tmp/.mount_x/usr/"),
            ("PYTHONDONTWRITEBYTECODE", "1"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib/:/opt/lib:"),
            ("PATH", "/tmp/.mount_x/usr/bin:/usr/bin:/bin"),
            ("HOME", "/home/ana"),
            ("OTHER", "/tmp/.mount_xy/a"),
        ];
        let got = host_env(vars.iter().map(|(k, v)| (k.into(), v.into())), app);
        let want: Vec<(OsString, Option<OsString>)> = vec![
            ("PYTHONHOME".into(), None),
            ("PYTHONDONTWRITEBYTECODE".into(), None),
            ("LD_LIBRARY_PATH".into(), Some("/opt/lib".into())),
            ("PATH".into(), Some("/usr/bin:/bin".into())),
        ];
        assert_eq!(got, want);
    }

    #[cfg(unix)]
    #[test]
    fn programs_are_found_when_started_from_finder() {
        let with = |p: &str| with_mac_paths(OsStr::new(p)).unwrap();
        assert_eq!(with("/usr/bin:/bin"), "/opt/homebrew/bin:/usr/local/bin:/Library/TeX/texbin:/usr/bin:/bin");
        assert_eq!(with("/a:/usr/local/bin"), "/opt/homebrew/bin:/Library/TeX/texbin:/a:/usr/local/bin");
    }

    #[test]
    fn resolved_windows_paths_become_ordinary_ones() {
        assert_eq!(without_verbatim(r"\\?\C:\Notes\a.doc").unwrap(), r"C:\Notes\a.doc");
        assert_eq!(without_verbatim(r"\\?\UNC\server\share\a").unwrap(), r"\\server\share\a");
        for same in [r"C:\a", "/home/a", r"\\?\Volume{1}\a"] {
            assert!(without_verbatim(same).is_none(), "{same}");
        }
    }

    /// With a path as the system itself writes it.
    #[test]
    fn a_resolved_folder_is_found_by_its_plain_path() {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let plain = plain_path(&dir);
        assert!(!plain.to_string_lossy().contains('?'), "{}", plain.display());
        assert_eq!(plain.canonicalize().unwrap(), dir);
    }
}
