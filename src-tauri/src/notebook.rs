//! Jupyter notebook (`.ipynb`) loading, saving, text extraction, and venv discovery.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use nbformat::{parse_notebook, serialize_notebook, upgrade_legacy_notebook, upgrade_v3_notebook, Notebook};
use serde_json::Value;

/// Information about a Python virtual environment discovered near a notebook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VenvInfo {
    pub env_dir: PathBuf,
    pub python: PathBuf,
    pub label: String,
    /// As far as its files show: see `venv_has_ipykernel`.
    pub has_ipykernel: bool,
}

/// Candidate venv directory names checked when walking up from a notebook folder.
const VENV_DIR_NAMES: &[&str] = &[".venv", "venv", "env"];

/// Parse an `.ipynb` file, upgrading v3 / v4.0-4.4 and repairing v4.5 quirks to v4.5 JSON.
#[cfg(test)]
pub fn load(abs: &Path) -> Result<Value, String> {
    let raw = fs::read_to_string(abs).map_err(|e| format!("Failed to read notebook: {e}"))?;
    load_str(&raw)
}

/// Parse notebook JSON text and upgrade/repair to a v4.5 `serde_json::Value`.
pub fn load_str(raw: &str) -> Result<Value, String> {
    let parsed = parse_notebook(raw).map_err(|e| format!("Failed to parse notebook: {e}"))?;
    let v4 = match parsed {
        Notebook::V4(nb) => nb,
        Notebook::V4QuirksMode(quirks) => quirks.repair(),
        Notebook::Legacy(nb) => {
            upgrade_legacy_notebook(nb).map_err(|e| format!("Failed to upgrade notebook: {e}"))?
        }
        Notebook::V3(nb) => {
            upgrade_v3_notebook(nb).map_err(|e| format!("Failed to upgrade v3 notebook: {e}"))?
        }
        _ => return Err("Unsupported notebook format version".into()),
    };
    serde_json::to_value(&v4).map_err(|e| format!("Failed to serialize notebook JSON: {e}"))
}

/// Validate a notebook JSON value with `nbformat`, serialize in Jupyter style
/// (1-space indent, sorted keys, trailing newline).
pub fn to_text(val: &Value) -> Result<String, String> {
    let raw = serde_json::to_string(val).map_err(|e| format!("Invalid notebook JSON: {e}"))?;
    let parsed = parse_notebook(&raw).map_err(|e| format!("Notebook validation failed: {e}"))?;
    let v4 = match parsed {
        Notebook::V4(nb) => nb,
        Notebook::V4QuirksMode(quirks) => quirks.repair(),
        Notebook::Legacy(nb) => {
            upgrade_legacy_notebook(nb).map_err(|e| format!("Failed to upgrade notebook: {e}"))?
        }
        Notebook::V3(nb) => {
            upgrade_v3_notebook(nb).map_err(|e| format!("Failed to upgrade v3 notebook: {e}"))?
        }
        _ => return Err("Unsupported notebook format version".into()),
    };
    serialize_notebook(&Notebook::V4(v4)).map_err(|e| format!("Failed to serialize notebook: {e}"))
}

/// Extract searchable plain text from a notebook: markdown & code cell sources,
/// plus `text/plain` and `stream` outputs. Never includes base64 image data.
pub fn extract_text(abs: &Path) -> String {
    let Ok(raw) = fs::read_to_string(abs) else {
        return String::new();
    };
    extract_text_str(&raw)
}

/// Extract searchable plain text from notebook JSON text.
pub fn extract_text_str(raw: &str) -> String {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    collect_cells_text(&val, &mut parts);
    parts.join("\n")
}

fn collect_cells_text(val: &Value, out: &mut Vec<String>) {
    if let Some(cells) = val.get("cells").and_then(Value::as_array) {
        for cell in cells {
            collect_one_cell_text(cell, out);
        }
    }
    // Also handle v3 worksheets if called on an un-upgraded notebook file.
    if let Some(worksheets) = val.get("worksheets").and_then(Value::as_array) {
        for ws in worksheets {
            if let Some(cells) = ws.get("cells").and_then(Value::as_array) {
                for cell in cells {
                    collect_one_cell_text(cell, out);
                }
            }
        }
    }
}

fn collect_one_cell_text(cell: &Value, out: &mut Vec<String>) {
    let cell_type = cell.get("cell_type").and_then(Value::as_str).unwrap_or("");
    if matches!(cell_type, "markdown" | "code" | "heading") {
        if let Some(src) = cell.get("source").or_else(|| cell.get("input")) {
            let s = value_to_multiline(src);
            if !s.is_empty() {
                out.push(s);
            }
        }
    }
    if cell_type == "code" {
        if let Some(outputs) = cell.get("outputs").and_then(Value::as_array) {
            for output in outputs {
                let ot = output.get("output_type").and_then(Value::as_str).unwrap_or("");
                match ot {
                    "stream" => {
                        if let Some(text) = output.get("text") {
                            let s = value_to_multiline(text);
                            if !s.is_empty() {
                                out.push(s);
                            }
                        }
                    }
                    "execute_result" | "display_data" => {
                        // Only extract text/plain; never base64 image/* or HTML blobs.
                        if let Some(plain) = output
                            .get("data")
                            .and_then(|d| d.get("text/plain"))
                        {
                            let s = value_to_multiline(plain);
                            if !s.is_empty() {
                                out.push(s);
                            }
                        }
                    }
                    "pyout" => {
                        if let Some(plain) = output.get("text") {
                            let s = value_to_multiline(plain);
                            if !s.is_empty() {
                                out.push(s);
                            }
                        }
                    }
                    "error" => {
                        if let Some(ename) = output.get("ename").and_then(Value::as_str) {
                            if !ename.is_empty() {
                                out.push(ename.to_string());
                            }
                        }
                        if let Some(evalue) = output.get("evalue").and_then(Value::as_str) {
                            if !evalue.is_empty() {
                                out.push(evalue.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

pub(crate) fn value_to_multiline(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(arr) => {
            let mut s = String::new();
            for item in arr {
                if let Some(line) = item.as_str() {
                    s.push_str(line);
                }
            }
            s
        }
        _ => String::new(),
    }
}

/// Return the expected Python interpreter path inside a virtualenv directory.
pub fn venv_python_path(env_dir: &Path) -> PathBuf {
    venv_python_path_for(env_dir, cfg!(windows))
}

/// Pure testable helper that computes the venv Python path for Unix or Windows layouts.
pub fn venv_python_path_for(env_dir: &Path, is_windows: bool) -> PathBuf {
    if is_windows {
        env_dir.join("Scripts").join("python.exe")
    } else {
        env_dir.join("bin").join("python")
    }
}

/// Whether a venv of the library seems to have ipykernel, from its files alone. Its Python may
/// come with a shared or downloaded folder, so it must not run just because a notebook was
/// opened; `has_ipykernel` asks it when the user runs a cell.
fn venv_has_ipykernel(env_dir: &Path) -> bool {
    let cfg = fs::read_to_string(env_dir.join("pyvenv.cfg")).unwrap_or_default();
    let system_packages = cfg.lines().filter_map(|l| l.split_once('=')).any(|(k, v)| {
        k.trim().eq_ignore_ascii_case("include-system-site-packages") && v.trim().eq_ignore_ascii_case("true")
    });
    // Where those are is only known to the Python itself.
    if system_packages || env_dir.join("Lib/site-packages/ipykernel").is_dir() {
        return true;
    }
    let Ok(versions) = fs::read_dir(env_dir.join("lib")) else { return false };
    versions.flatten().any(|v| v.path().join("site-packages/ipykernel").is_dir())
}

/// Walk upward from `notebook_dir` up to and including `library_root`, looking for
/// `.venv`, `venv`, or `env` containing `pyvenv.cfg` and a Python executable.
pub fn find_venv(notebook_dir: &Path, library_root: &Path) -> Option<VenvInfo> {
    let root = library_root.canonicalize().unwrap_or_else(|_| library_root.to_path_buf());
    let mut cur = notebook_dir.canonicalize().unwrap_or_else(|_| notebook_dir.to_path_buf());

    if !cur.starts_with(&root) {
        return None;
    }

    loop {
        for name in VENV_DIR_NAMES {
            let candidate = cur.join(name);
            if candidate.join("pyvenv.cfg").is_file() {
                let python = venv_python_path(&candidate);
                if python.is_file() {
                    let rel_dir = cur
                        .strip_prefix(&root)
                        .ok()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| p.join(name))
                        .unwrap_or_else(|| PathBuf::from(name));
                    let label = rel_dir.to_string_lossy().replace('\\', "/");
                    let has_ipykernel = venv_has_ipykernel(&candidate);
                    return Some(VenvInfo {
                        env_dir: candidate,
                        python,
                        label,
                        has_ipykernel,
                    });
                }
            }
        }
        if cur == root {
            break;
        }
        cur = cur.parent()?.to_path_buf();
    }
    None
}

/// Check whether `python` can `import ipykernel`, by running it. Only a yes is cached: ipykernel can be installed
/// at any time without changing the executable. The key is the path as given, because the Pythons
/// of different venvs are links to the same base interpreter.
pub fn has_ipykernel(python: &Path) -> bool {
    static CACHE: OnceLock<Mutex<HashSet<(PathBuf, u64)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashSet::new()));

    let mtime = fs::metadata(python)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = (python.to_path_buf(), mtime);

    if cache.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
        return true;
    }

    // Not in the app's own current folder: Python would import an `ipykernel.py` lying there.
    let folder = python.parent().filter(|p| p.is_dir()).unwrap_or(Path::new("/"));
    let ok = Command::new(python)
        .current_dir(folder)
        .args(["-c", "import ipykernel"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if ok {
        cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-nb-test-{tag}-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn ipykernel_is_not_looked_for_in_the_current_folder() {
        use std::os::unix::fs::PermissionsExt;
        let bin = temp_dir("cwd").canonicalize().unwrap();
        let python = bin.join("python");
        fs::write(&python, "#!/bin/sh\ntest \"$(pwd -P)\" = \"$(dirname \"$0\")\"\n").unwrap();
        fs::set_permissions(&python, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(has_ipykernel(&python));
        let _ = fs::remove_dir_all(&bin);
    }

    #[cfg(unix)]
    #[test]
    fn has_ipykernel_sees_a_later_install_and_tells_venvs_apart() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = temp_dir("ipykernel");
        // Succeeds only when a file called `ok` is next to the path it was started as.
        let base = dir.join("base");
        fs::write(&base, "#!/bin/sh\ntest -e \"$(dirname \"$0\")/ok\"\n").unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        let python = |name: &str| {
            fs::create_dir_all(dir.join(name)).unwrap();
            symlink(&base, dir.join(name).join("python")).unwrap();
            dir.join(name).join("python")
        };
        let (a, b) = (python("a"), python("b"));
        assert!(!has_ipykernel(&a));
        fs::write(dir.join("a/ok"), "").unwrap();
        assert!(has_ipykernel(&a), "an install after the first check is noticed");
        assert!(!has_ipykernel(&b), "another venv on the same interpreter is checked by itself");
        let _ = fs::remove_dir_all(&dir);
    }

    fn v4_notebook_json() -> &'static str {
        r##"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "md-1",
   "metadata": {},
   "source": ["# Hello\n", "World"]
  },
  {
   "cell_type": "code",
   "execution_count": 1,
   "id": "code-1",
   "metadata": {"custom_cell_key": "keep-me"},
   "outputs": [
    {
     "name": "stdout",
     "output_type": "stream",
     "text": ["hi stdout\n"]
    },
    {
     "data": {
      "image/png": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
      "text/plain": ["<Figure size 640x480>"]
     },
     "metadata": {},
     "output_type": "display_data"
    }
   ],
   "source": ["print('hi stdout')"]
  }
 ],
 "metadata": {
  "kernelspec": {
   "display_name": "Python 3",
   "language": "python",
   "name": "python3"
  },
  "language_info": {
   "name": "python",
   "version": "3.11"
  },
  "notedeck_preserve_test": {"nested": [1, 2, 3]}
 },
 "nbformat": 4,
 "nbformat_minor": 5
}
"##
    }

    fn v3_notebook_json() -> &'static str {
        r#"{
 "metadata": {
  "name": "legacy-v3"
 },
 "nbformat": 3,
 "nbformat_minor": 0,
 "worksheets": [
  {
   "cells": [
    {
     "cell_type": "heading",
     "level": 1,
     "metadata": {},
     "source": ["Old Title"]
    },
    {
     "cell_type": "code",
     "collapsed": false,
     "input": ["x = 1 + 1\n", "x"],
     "language": "python",
     "metadata": {},
     "outputs": [
      {
       "output_type": "stream",
       "stream": "stdout",
       "text": ["2\n"]
      }
     ],
     "prompt_number": 1
    }
   ],
   "metadata": {}
  }
 ]
}"#
    }

    #[test]
    fn load_v4_v3_and_broken_notebooks() {
        let v4 = load_str(v4_notebook_json()).expect("v4 should load");
        assert_eq!(v4["nbformat"], 4);
        assert_eq!(v4["nbformat_minor"], 5);
        assert_eq!(v4["cells"].as_array().unwrap().len(), 2);

        let v3 = load_str(v3_notebook_json()).expect("v3 should upgrade to v4");
        assert_eq!(v3["nbformat"], 4);
        assert_eq!(v3["nbformat_minor"], 5);
        assert_eq!(v3["cells"].as_array().unwrap().len(), 2);

        assert!(load_str("not json at all").is_err());
        assert!(load_str(r#"{"nbformat": 99, "nbformat_minor": 0}"#).is_err());
        assert!(load_str(r#"{"nbformat": 4, "nbformat_minor": 5}"#).is_err());
    }

    #[test]
    fn save_then_load_preserves_unknown_metadata_and_format() {
        let dir = temp_dir("save-load");
        let path = dir.join("roundtrip.ipynb");
        let loaded = load_str(v4_notebook_json()).unwrap();
        fs::write(&path, to_text(&loaded).expect("save should succeed")).unwrap();

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.ends_with('\n'), "Jupyter style requires trailing newline");
        assert!(raw.contains("\n \"cells\":"), "Jupyter style uses 1-space indent");

        let reloaded = load(&path).expect("reload should succeed");
        assert_eq!(
            reloaded["metadata"]["notedeck_preserve_test"]["nested"],
            serde_json::json!([1, 2, 3])
        );
        assert_eq!(
            reloaded["cells"][1]["metadata"]["custom_cell_key"],
            serde_json::json!("keep-me")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_text_skips_base64_images() {
        let text = extract_text_str(v4_notebook_json());
        assert!(text.contains("# Hello"));
        assert!(text.contains("print('hi stdout')"));
        assert!(text.contains("hi stdout"));
        assert!(text.contains("<Figure size 640x480>"));
        assert!(!text.contains("iVBORw0KGgo"));
    }

    #[test]
    fn find_venv_walks_up_to_library_root() {
        let root = temp_dir("venv");
        let sub = root.join("course").join("week1");
        fs::create_dir_all(&sub).unwrap();

        let venv = root.join("course").join(".venv");
        let py = venv_python_path(&venv);
        fs::create_dir_all(py.parent().unwrap()).unwrap();
        fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        fs::write(&py, "#!/bin/sh\nexit 1\n").unwrap();

        let info = find_venv(&sub, &root).expect("should find venv in parent dir");
        assert_eq!(info.env_dir, venv.canonicalize().unwrap());
        assert_eq!(info.python, py.canonicalize().unwrap());
        assert_eq!(info.label, "course/.venv");
        assert!(!info.has_ipykernel);

        // Notebook outside library root must not escape.
        let outside = temp_dir("venv-outside");
        assert!(find_venv(&outside, &root).is_none());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn windows_venv_python_path_helper() {
        let base = Path::new("/proj/.venv");
        assert_eq!(
            venv_python_path_for(base, true),
            PathBuf::from("/proj/.venv").join("Scripts").join("python.exe")
        );
        assert_eq!(
            venv_python_path_for(base, false),
            PathBuf::from("/proj/.venv").join("bin").join("python")
        );
    }

    #[test]
    fn note_template_ipynb_parses_with_nbformat() {
        let (ext, content) = crate::library::note_template("ipynb", "My Experiment");
        assert_eq!(ext, "ipynb");
        let val = load_str(&content).expect("ipynb template should parse with nbformat");
        assert_eq!(val["nbformat"], 4);
        assert_eq!(val["nbformat_minor"], 5);
        assert_eq!(val["cells"].as_array().unwrap().len(), 1);
        assert_eq!(val["cells"][0]["cell_type"], "code");
        assert_eq!(val["metadata"]["kernelspec"]["name"], "python3");
    }
}
