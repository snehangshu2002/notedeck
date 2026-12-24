//! Managed Python environment (`<cache>/jupyter/env`) powered by `uv`.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Emitter};

pub use notedeck_types::{NbEnvStatus, NbSetupEvent};

use crate::latex::find_program;
use crate::notebook::{has_ipykernel, venv_python_path};

/// Shared managed state for an active `uv` setup task.
#[derive(Clone, Default)]
pub struct PyEnvState {
    inner: Arc<PyEnvInner>,
}

#[derive(Default)]
struct PyEnvInner {
    running: AtomicBool,
    cancelled: AtomicBool,
    active_child: Mutex<Option<Child>>,
}

impl PyEnvState {
    pub fn is_running(&self) -> bool {
        self.inner.running.load(Ordering::SeqCst)
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    fn try_begin(&self) -> bool {
        let was_running = self
            .inner
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err();
        if was_running {
            return false;
        }
        self.inner.cancelled.store(false, Ordering::SeqCst);
        true
    }

    fn finish(&self) {
        self.inner.active_child.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.inner.running.store(false, Ordering::SeqCst);
    }

    fn set_child(&self, child: Child) {
        *self.inner.active_child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
    }

    fn take_child(&self) -> Option<Child> {
        self.inner.active_child.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Directory of NoteDeck's managed Jupyter Python environment.
pub fn env_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("jupyter").join("env")
}

/// Locate `uv` on PATH or in standard user install locations.
pub fn find_uv() -> Option<PathBuf> {
    if let Some(p) = find_program("uv") {
        return Some(p);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let userprofile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    find_uv_in_dirs(home.as_deref(), userprofile.as_deref(), cfg!(windows))
}

/// Pure testable helper that checks `~/.local/bin`, `~/.cargo/bin`, and `%USERPROFILE%\.local\bin`.
pub fn find_uv_in_dirs(
    home: Option<&Path>,
    userprofile: Option<&Path>,
    is_windows: bool,
) -> Option<PathBuf> {
    let exe = if is_windows { "uv.exe" } else { "uv" };
    let mut candidates = Vec::new();
    if let Some(h) = home {
        candidates.push(h.join(".local").join("bin").join(exe));
        candidates.push(h.join(".cargo").join("bin").join(exe));
    }
    if let Some(up) = userprofile {
        candidates.push(up.join(".local").join("bin").join(exe));
        candidates.push(up.join(".cargo").join("bin").join(exe));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Report status of `uv` and NoteDeck's managed Python environment.
pub fn status(cache_dir: &Path) -> NbEnvStatus {
    status_with_running(cache_dir, false)
}

/// Same as `status`, including whether setup is currently running.
pub fn status_with_running(cache_dir: &Path, running: bool) -> NbEnvStatus {
    let uv_path = find_uv().map(|p| p.to_string_lossy().into_owned());
    let dir = env_dir(cache_dir);
    let py = venv_python_path(&dir);
    let env_ready = py.is_file() && has_ipykernel(&py);
    NbEnvStatus {
        uv_path,
        env_path: dir.to_string_lossy().into_owned(),
        env_ready,
        env_python: env_ready.then(|| py.to_string_lossy().into_owned()),
        running,
    }
}

fn emit_setup(app: &AppHandle, line: impl Into<String>, done: bool, ok: bool, error: Option<String>) {
    let _ = app.emit(
        "nb-setup",
        NbSetupEvent {
            line: line.into(),
            done,
            ok,
            error,
        },
    );
}

/// True when `python` starts. The base interpreter a venv links to can be gone.
fn python_runs(python: &Path) -> bool {
    crate::proc::command(python)
        .args(["-c", ""])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Make room for a new environment: `uv venv` refuses to write over an existing folder. A working
/// one is kept (packages the user added stay) and gives false; what is left of a broken or half
/// made one is deleted and gives true. `dir` must be NoteDeck's own `env_dir`.
fn clear_broken_env(dir: &Path) -> Result<bool, String> {
    if python_runs(&venv_python_path(dir)) {
        return Ok(false);
    }
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("Cannot remove the broken environment at {}: {e}", dir.display()))
        }
        _ => Ok(true),
    }
}

/// Create `<cache>/jupyter/env` via `uv venv --seed` (replacing a broken one, keeping a working
/// one) and install `ipykernel`, streaming output lines as `nb-setup` events. Cancellable via [`cancel`].
pub fn setup(state: &PyEnvState, app: AppHandle, cache_dir: PathBuf) -> Result<(), String> {
    let uv = find_uv().ok_or_else(|| {
        "uv was not found. Install uv from https://docs.astral.sh/uv/ and try again.".to_string()
    })?;
    if !state.try_begin() {
        return Err("Python environment setup is already running.".into());
    }

    let state = state.clone();
    std::thread::spawn(move || {
        let dir = env_dir(&cache_dir);
        let res = (|| -> Result<(), String> {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create cache directory: {e}"))?;
            }

            let dir_str = dir.to_string_lossy().into_owned();
            let existed = dir.exists();
            if clear_broken_env(&dir)? {
                if existed {
                    emit_setup(&app, "The existing environment does not work; replacing it.", false, false, None);
                }
                emit_setup(&app, format!("Creating environment at {dir_str}..."), false, false, None);
                run_uv_streaming(
                    &state,
                    &app,
                    &uv,
                    &["venv", &dir_str, "--seed"],
                )?;
            }

            if state.is_cancelled() {
                return Err("Setup cancelled.".into());
            }

            let py = venv_python_path(&dir);
            let py_str = py.to_string_lossy().into_owned();
            emit_setup(&app, "Installing ipykernel...", false, false, None);
            run_uv_streaming(
                &state,
                &app,
                &uv,
                &["pip", "install", "--python", &py_str, "ipykernel"],
            )?;

            if state.is_cancelled() {
                return Err("Setup cancelled.".into());
            }

            Ok(())
        })();

        state.finish();
        match res {
            Ok(()) => emit_setup(&app, "Environment ready.", true, true, None),
            Err(err) => emit_setup(&app, err.clone(), true, false, Some(err)),
        }
    });

    Ok(())
}

fn run_uv_streaming(
    state: &PyEnvState,
    app: &AppHandle,
    uv: &Path,
    args: &[&str],
) -> Result<(), String> {
    if state.is_cancelled() {
        return Err("Setup cancelled.".into());
    }

    let mut child = crate::proc::command(uv)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to run uv: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    state.set_child(child);

    let app_out = app.clone();
    let out_handle = std::thread::spawn(move || {
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if !line.is_empty() {
                    emit_setup(&app_out, line, false, false, None);
                }
            }
        }
    });

    let app_err = app.clone();
    let err_handle = std::thread::spawn(move || {
        if let Some(err) = stderr {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if !line.is_empty() {
                    emit_setup(&app_err, line, false, false, None);
                }
            }
        }
    });

    let status = loop {
        if state.is_cancelled() {
            if let Some(mut c) = state.take_child() {
                let _ = c.kill();
                let _ = c.wait();
            }
            let _ = out_handle.join();
            let _ = err_handle.join();
            return Err("Setup cancelled.".into());
        }
        let poll = {
            let mut guard = state.inner.active_child.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                Some(c) => c.try_wait().map_err(|e| format!("Failed waiting for uv: {e}"))?,
                None => return Err("Setup cancelled.".into()),
            }
        };
        if let Some(s) = poll {
            state.take_child();
            break s;
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    };

    let _ = out_handle.join();
    let _ = err_handle.join();

    if status.success() {
        Ok(())
    } else {
        Err(format!("uv exited with status {status}"))
    }
}

/// Cancel an active managed environment setup and kill the running `uv` process if any.
pub fn cancel(state: &PyEnvState) {
    state.inner.cancelled.store(true, Ordering::SeqCst);
    if let Some(mut child) = state.take_child() {
        let _ = child.kill();
    }
}

/// Strictly validate a PEP 508-like package specifier before passing it to `uv pip install`.
/// Rejects empty strings, flags starting with `-`, path separators, whitespace/control chars,
/// and shell metacharacters.
pub fn validate_package(pkg: &str) -> Result<(), String> {
    let trimmed = pkg.trim();
    if trimmed.is_empty() {
        return Err("Package name cannot be empty.".into());
    }
    if trimmed.starts_with('-') {
        return Err(format!("Package name cannot start with '-': {trimmed}"));
    }
    if trimmed.len() > 200 {
        return Err(format!("Package specifier is too long: {trimmed}"));
    }
    // Disallow paths, slashes, whitespace, quotes, and shell metacharacters.
    let bad_char = trimmed.chars().find(|c| {
        !(c.is_ascii_alphanumeric()
            || matches!(
                c,
                '-' | '_' | '.' | '[' | ']' | ',' | '=' | '<' | '>' | '!' | '~' | '+' | '*'
            ))
    });
    if let Some(ch) = bad_char {
        return Err(format!("Invalid character '{ch}' in package name: {trimmed}"));
    }
    if !trimmed.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("Package name must start with a letter or digit: {trimmed}"));
    }
    Ok(())
}

/// Install Python packages into `target_python` using `uv pip install --python <target>`.
pub fn install(packages: Vec<String>, target_python: PathBuf) -> Result<(), String> {
    if packages.is_empty() {
        return Err("No packages specified.".into());
    }
    for pkg in &packages {
        validate_package(pkg)?;
    }
    let uv = find_uv().ok_or_else(|| {
        "uv was not found. Install uv from https://docs.astral.sh/uv/ and try again.".to_string()
    })?;
    if !target_python.is_file() {
        return Err(format!(
            "Target Python executable not found: {}",
            target_python.display()
        ));
    }

    let mut cmd = crate::proc::command(uv);
    cmd.args(["pip", "install", "--python"]);
    cmd.arg(&target_python);
    cmd.arg("--");
    for pkg in &packages {
        cmd.arg(pkg.trim());
    }
    let output = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Failed to run uv pip install: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        Err(format!("uv pip install failed: {detail}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-pyenv-test-{tag}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validate_package_accepts_valid_pep508_names() {
        for pkg in [
            "numpy",
            "pandas>=2.0",
            "foo[extra]",
            "scikit-learn==1.5.1",
            "torch>=2.1,<3.0",
            "requests!=2.28.0",
            "mypy~=1.10",
            "pkg.name[a,b]>=1.0+cpu",
        ] {
            assert!(validate_package(pkg).is_ok(), "should accept {pkg}");
        }
    }

    #[test]
    fn validate_package_rejects_flags_paths_empty_and_metachars() {
        for bad in [
            "",
            "   ",
            "-e",
            "--index-url=https://evil",
            "-r",
            "../localpkg",
            "/tmp/evil.whl",
            "foo/bar",
            "foo\\bar",
            "numpy; rm -rf /",
            "numpy && id",
            "numpy$(whoami)",
            "numpy`id`",
            "numpy | cat",
            "numpy\nfoo",
            "numpy pandas",
            ".hidden",
        ] {
            assert!(validate_package(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn find_uv_in_dirs_checks_local_and_cargo_bin() {
        let home = temp_dir("uv-home");
        let bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let uv_path = bin.join("uv");
        std::fs::write(&uv_path, "#!/bin/sh\n").unwrap();

        assert_eq!(find_uv_in_dirs(Some(&home), None, false), Some(uv_path));
        assert_eq!(find_uv_in_dirs(Some(&home), None, true), None);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn only_broken_environments_are_cleared() {
        use std::os::unix::fs::symlink;
        let root = temp_dir("clear");
        let env = |name: &str, target: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            symlink(target, dir.join("bin/python")).unwrap();
            dir
        };
        assert_eq!(clear_broken_env(&root.join("missing")), Ok(true));
        let working = env("working", "/usr/bin/true");
        assert_eq!(clear_broken_env(&working), Ok(false));
        assert!(working.exists());
        // A dead link (the interpreter was removed) and an interpreter that fails to start.
        for target in ["/nonexistent/python3", "/usr/bin/false"] {
            let broken = env("broken", target);
            assert_eq!(clear_broken_env(&broken), Ok(true));
            assert!(!broken.exists());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn env_dir_is_under_cache_jupyter_env() {
        assert_eq!(
            env_dir(Path::new("/tmp/cache")),
            PathBuf::from("/tmp/cache").join("jupyter").join("env")
        );
    }
}
