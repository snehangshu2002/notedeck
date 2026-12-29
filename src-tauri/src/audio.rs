//! Offline voice/audio recordings saved into the note's `assets/` folder (or beside the note when
//! `images_beside_note` is enabled), never overwriting an existing file.

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::Local;
use serde::Serialize;

use crate::fsutil;
use crate::mdlinks;
use crate::state::{safe_join, AppState};

/// Maximum accepted recording size (50 MB).
pub const MAX_AUDIO_BYTES: u64 = 50 * 1024 * 1024;

/// Maximum base64 payload length accepted before decoding (~4/3 of `MAX_AUDIO_BYTES` plus prefix/padding).
const MAX_BASE64_LEN: usize = (MAX_AUDIO_BYTES as usize).div_ceil(3) * 4 + 256;

/// Allowed audio container extensions (lowercase, no leading dot).
pub const ALLOWED_EXTENSIONS: &[&str] = &["webm", "ogg", "wav", "m4a", "mp3"];

const MAX_TRIES: u32 = 1000;

/// Serializes candidate check + atomic write within this process so concurrent saves cannot
/// pick the same filename and overwrite one another.
static SAVE_LOCK: Mutex<()> = Mutex::new(());

/// Result returned after saving a recorded audio clip.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SavedAudio {
    /// Library-relative `/`-separated path to the saved audio file.
    pub rel_path: String,
    /// URL-encoded path relative to the active note's folder.
    pub link: String,
}

/// Normalize and strictly validate an audio file extension against `ALLOWED_EXTENSIONS`.
pub fn normalize_ext(ext: &str) -> Result<&'static str, String> {
    let cleaned = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    ALLOWED_EXTENSIONS
        .iter()
        .copied()
        .find(|allowed| *allowed == cleaned)
        .ok_or_else(|| {
            format!(
                "Unsupported audio format “{}”. Allowed: {}",
                ext.trim(),
                ALLOWED_EXTENSIONS.join(", ")
            )
        })
}

/// Decode a base64 audio payload (optionally prefixed with `data:<mime>;base64,`).
pub fn decode_base64_audio(data_b64: &str) -> Result<Vec<u8>, String> {
    let raw = data_b64.trim();
    if raw.is_empty() {
        return Err("Recording is empty".into());
    }
    if raw.len() > MAX_BASE64_LEN {
        return Err(too_large());
    }
    let payload = match raw.split_once(";base64,") {
        Some((prefix, rest)) if prefix.starts_with("data:") => rest,
        _ => raw,
    };
    let compact: Vec<u8> = payload
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if compact.is_empty() {
        return Err("Recording is empty".into());
    }
    if compact.len() > MAX_BASE64_LEN {
        return Err(too_large());
    }
    let bytes = BASE64_STANDARD
        .decode(&compact)
        .map_err(|_| "Recording data is not valid base64".to_string())?;
    if bytes.is_empty() {
        return Err("Recording is empty".into());
    }
    if bytes.len() as u64 > MAX_AUDIO_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

fn too_large() -> String {
    format!(
        "Recording is larger than {} MB, so it wasn't saved",
        MAX_AUDIO_BYTES / (1024 * 1024)
    )
}

fn validate_note_rel(note_path: &str) -> Result<String, String> {
    let trimmed = note_path.trim();
    if trimmed.is_empty() {
        return Err("No active note selected".into());
    }
    if trimmed.starts_with('/') || trimmed.contains('\\') || trimmed.chars().any(char::is_control) {
        return Err("Invalid note path".into());
    }
    if trimmed.split('/').any(|seg| seg.is_empty() || seg == "..") {
        return Err("Invalid note path".into());
    }
    Ok(trimmed.to_string())
}

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else if name.is_empty() {
        dir.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn candidate_name(stamp: &str, ext: &str, n: u32) -> String {
    if n == 1 {
        format!("recording-{stamp}.{ext}")
    } else {
        format!("recording-{stamp}-{n}.{ext}")
    }
}

/// Save recorded audio bytes into the active note's `assets/` folder (or beside the note when
/// `images_beside_note` is enabled) using a unique timestamped filename and atomic write.
pub fn save_recording(
    state: &AppState,
    root: u32,
    note_path: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<SavedAudio, String> {
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    save_recording_with_stamp(state, root, note_path, ext, bytes, &stamp)
}

/// Convenience helper for IPC commands receiving base64-encoded audio bytes.
pub fn save_recording_base64(
    state: &AppState,
    root: u32,
    note_path: &str,
    ext: &str,
    data_b64: &str,
) -> Result<SavedAudio, String> {
    let bytes = decode_base64_audio(data_b64)?;
    save_recording(state, root, note_path, ext, &bytes)
}

fn save_recording_with_stamp(
    state: &AppState,
    root: u32,
    note_path: &str,
    ext: &str,
    bytes: &[u8],
    stamp: &str,
) -> Result<SavedAudio, String> {
    let ext = normalize_ext(ext)?;
    if bytes.is_empty() {
        return Err("Recording is empty".into());
    }
    if bytes.len() as u64 > MAX_AUDIO_BYTES {
        return Err(too_large());
    }

    let note_rel = validate_note_rel(note_path)?;
    // Validate root is a local library and note_path resolves safely inside it (no .. or symlink escapes).
    let root_path = state.root_path(root)?;
    let _resolved_note = state.resolve(root, &note_rel)?;

    let beside = state
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .images_beside_note;
    let note_dir = note_rel.rsplit_once('/').map_or("", |(d, _)| d);
    let sub = if beside { "" } else { "assets" };
    let dir_rel = join_rel(note_dir, sub);

    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir_abs = safe_join(&root_path, &dir_rel)?;
    fs::create_dir_all(&dir_abs)
        .map_err(|e| format!("Cannot make the folder “{dir_rel}”: {e}"))?;
    // Re-check after creation in case a symlink appeared.
    let dir_abs = safe_join(&root_path, &dir_rel)?;

    let (file_name, rel_path, target) = pick_free_target(&root_path, &dir_rel, &dir_abs, stamp, ext)?;
    fsutil::atomic_write(&target, bytes)?;

    let link_rel = join_rel(sub, &file_name);
    let link = mdlinks::encode_path(&link_rel);
    Ok(SavedAudio { rel_path, link })
}

fn pick_free_target(
    root_path: &Path,
    dir_rel: &str,
    dir_abs: &Path,
    stamp: &str,
    ext: &str,
) -> Result<(String, String, std::path::PathBuf), String> {
    for n in 1..MAX_TRIES {
        let name = candidate_name(stamp, ext, n);
        let rel = join_rel(dir_rel, &name);
        let candidate = dir_abs.join(&name);
        if fs::symlink_metadata(&candidate).is_ok() {
            continue;
        }
        let safe_target = safe_join(root_path, &rel)?;
        return Ok((name, rel, safe_target));
    }
    Err("No free name for the recording".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;

    fn test_state(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, AppState) {
        let base = temp_dir(tag);
        let root = base.join("lib");
        let meta = base.join("app");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&meta).unwrap();
        let state = AppState::for_test(&meta, &[root.as_path()]);
        (base, root, state)
    }

    #[test]
    fn valid_save_in_assets_and_beside_note() {
        let (base, root, state) = test_state("audio-valid");
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/meeting.md"), "# Meeting").unwrap();

        let saved =
            save_recording_with_stamp(&state, 1, "notes/meeting.md", "webm", b"opus-data", "20261229-161500")
                .unwrap();
        assert_eq!(saved.rel_path, "notes/assets/recording-20261229-161500.webm");
        assert_eq!(saved.link, "assets/recording-20261229-161500.webm");
        assert_eq!(fs::read(root.join(&saved.rel_path)).unwrap(), b"opus-data");

        // Honoring images_beside_note = true stores directly beside the note.
        state.config.lock().unwrap().images_beside_note = true;
        let beside =
            save_recording_with_stamp(&state, 1, "notes/meeting.md", ".OGG", b"ogg-data", "20261229-161501")
                .unwrap();
        assert_eq!(beside.rel_path, "notes/recording-20261229-161501.ogg");
        assert_eq!(beside.link, "recording-20261229-161501.ogg");
        assert_eq!(fs::read(root.join(&beside.rel_path)).unwrap(), b"ogg-data");

        // Library root note with assets/ enabled.
        state.config.lock().unwrap().images_beside_note = false;
        fs::write(root.join("index.md"), "# Home").unwrap();
        let root_note =
            save_recording_with_stamp(&state, 1, "index.md", "m4a", b"m4a-data", "20261229-161502")
                .unwrap();
        assert_eq!(root_note.rel_path, "assets/recording-20261229-161502.m4a");
        assert_eq!(root_note.link, "assets/recording-20261229-161502.m4a");
        assert_eq!(fs::read(root.join(&root_note.rel_path)).unwrap(), b"m4a-data");

        // Spaces in folder names are URL-encoded in `link`.
        fs::create_dir_all(root.join("my notes")).unwrap();
        fs::write(root.join("my notes/a.md"), "x").unwrap();
        let spaced =
            save_recording_with_stamp(&state, 1, "my notes/a.md", "wav", b"wav-data", "20261229-161503")
                .unwrap();
        assert_eq!(spaced.rel_path, "my notes/assets/recording-20261229-161503.wav");
        assert_eq!(spaced.link, "assets/recording-20261229-161503.wav");

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn collision_naming_never_overwrites() {
        let (base, root, state) = test_state("audio-collision");
        fs::write(root.join("note.md"), "x").unwrap();

        let s1 = save_recording_with_stamp(&state, 1, "note.md", "webm", b"one", "20261229-120000").unwrap();
        let s2 = save_recording_with_stamp(&state, 1, "note.md", "webm", b"two", "20261229-120000").unwrap();
        let s3 = save_recording_with_stamp(&state, 1, "note.md", "webm", b"three", "20261229-120000").unwrap();

        assert_eq!(s1.rel_path, "assets/recording-20261229-120000.webm");
        assert_eq!(s2.rel_path, "assets/recording-20261229-120000-2.webm");
        assert_eq!(s3.rel_path, "assets/recording-20261229-120000-3.webm");
        assert_eq!(fs::read(root.join(&s1.rel_path)).unwrap(), b"one");
        assert_eq!(fs::read(root.join(&s2.rel_path)).unwrap(), b"two");
        assert_eq!(fs::read(root.join(&s3.rel_path)).unwrap(), b"three");

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn disallowed_extensions_are_rejected() {
        let (base, root, state) = test_state("audio-ext");
        fs::write(root.join("note.md"), "x").unwrap();

        for bad in ["", "exe", "svg", "html", "js", "flac", "webm.exe", "../webm", "wav/x", "mp3\\x"] {
            assert!(
                save_recording(&state, 1, "note.md", bad, b"data").is_err(),
                "expected rejection for ext {bad:?}"
            );
        }
        for good in ["webm", "ogg", "wav", "m4a", "mp3", ".WEBM", " Mp3 "] {
            assert!(normalize_ext(good).is_ok(), "expected allow for ext {good:?}");
        }
        assert!(!root.join("assets").exists());

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn empty_and_oversized_data_are_rejected() {
        let (base, root, state) = test_state("audio-size");
        fs::write(root.join("note.md"), "x").unwrap();

        assert!(save_recording(&state, 1, "note.md", "webm", b"")
            .unwrap_err()
            .contains("empty"));

        let big = vec![0u8; MAX_AUDIO_BYTES as usize + 1];
        assert!(save_recording(&state, 1, "note.md", "webm", &big)
            .unwrap_err()
            .contains("larger than"));
        assert!(!root.join("assets").exists());

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn path_traversal_and_invalid_note_paths_are_rejected() {
        let (base, root, state) = test_state("audio-traversal");
        for bad in [
            "",
            "../outside.md",
            "notes/../../outside.md",
            "/etc/passwd",
            "notes\\a.md",
            "notes//a.md",
            "notes/a.md\0.txt",
        ] {
            assert!(
                save_recording(&state, 1, bad, "webm", b"data").is_err(),
                "expected rejection for note path {bad:?}"
            );
        }
        assert!(!root.join("assets").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn base64_decode_handles_prefix_and_errors() {
        let encoded = BASE64_STANDARD.encode(b"hello audio");
        assert_eq!(decode_base64_audio(&encoded).unwrap(), b"hello audio");
        assert_eq!(
            decode_base64_audio(&format!("data:audio/webm;codecs=opus;base64,{encoded}")).unwrap(),
            b"hello audio"
        );
        assert!(decode_base64_audio("").is_err());
        assert!(decode_base64_audio("not!!!base64").is_err());
        assert!(decode_base64_audio("data:audio/webm;base64,   ").is_err());
    }

    #[test]
    fn concurrent_saves_all_succeed_without_overwriting() {
        let (base, root, state) = test_state("audio-race");
        fs::write(root.join("note.md"), "x").unwrap();
        let state = std::sync::Arc::new(state);

        let handles: Vec<_> = (0..6)
            .map(|i| {
                let st = state.clone();
                std::thread::spawn(move || {
                    save_recording_with_stamp(&st, 1, "note.md", "ogg", &[i], "20261229-090000")
                        .unwrap()
                        .rel_path
                })
            })
            .collect();
        let mut paths: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), 6);

        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_assets_escape_is_rejected() {
        let (base, root, state) = test_state("audio-symlink");
        let outside = temp_dir("audio-outside");
        fs::write(root.join("note.md"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("assets")).unwrap();

        assert!(save_recording(&state, 1, "note.md", "webm", b"data").is_err());
        assert!(fs::read_dir(&outside).unwrap().next().is_none());

        fs::remove_dir_all(&outside).unwrap();
        fs::remove_dir_all(&base).unwrap();
    }
}
