//! Pictures pasted or dropped into a note: stored beside the note or in its `assets` folder,
//! never over another file, and reused when the same picture is already there.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use notedeck_types::ImageImport;
use tauri::ipc::{InvokeBody, Request};
use tauri::State;

use crate::mdlinks;
use crate::remote::{self, RemoteLib};
use crate::sftp::SftpError;
use crate::state::{safe_join, AppState, Loc};

pub const MAX_IMAGE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_TRIES: u32 = 1000;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// The kind of picture in `bytes`, as its usual extension. Only kinds the app can show.
fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.len() > 12 && &bytes[4..8] == b"ftyp" && matches!(&bytes[8..12], b"avif" | b"avis") {
        return Some("avif");
    }
    if bytes.starts_with(b"BM") && bytes.len() > 26 {
        return Some("bmp");
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    let head = head.trim_start_matches('\u{feff}').trim_start();
    (head.starts_with('<') && head.contains("<svg")).then_some("svg")
}

/// `name` as a safe file name whose extension says what is in it.
fn clean_name(name: &str, kind: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let base: String = base.chars().filter(|c| !c.is_control()).collect();
    let base = base.trim().trim_start_matches(['.', '~', '$']);
    let (stem, ext) = base.rsplit_once('.').unwrap_or((base, ""));
    let lower = ext.to_ascii_lowercase();
    let same = lower == kind || (kind == "jpg" && lower == "jpeg");
    // Keeps file names within what file systems allow, with room for " (999)".
    let mut stem = stem.trim();
    while stem.len() > 180 {
        let mut chars = stem.chars();
        chars.next_back();
        stem = chars.as_str();
    }
    let stem = if stem.is_empty() { "image" } else { stem };
    format!("{stem}.{}", if same { ext } else { kind })
}

/// `name`, then `name (2).ext`, `name (3).ext`, …
fn candidate(name: &str, n: u32) -> String {
    if n == 1 {
        return name.to_string();
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, "png"));
    format!("{stem} ({n}).{ext}")
}

fn is_image_name(name: &str) -> bool {
    !name.starts_with('.') && crate::library::kind_of(Path::new(name)) == "image"
}

/// A file in `dir` that already holds exactly `bytes`, preferring the one called `name`.
fn same_local(dir: &Path, name: &str, bytes: &[u8]) -> Option<String> {
    let holds = |p: &Path| {
        fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
            && fs::read(p).is_ok_and(|b| b == bytes)
    };
    if holds(&dir.join(name)) {
        return Some(name.to_string());
    }
    let mut names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| is_image_name(n))
        .collect();
    names.sort();
    names.into_iter().find(|n| holds(&dir.join(n)))
}

/// Make `target` with `bytes`, complete or not at all; `AlreadyExists` when the name is taken.
fn create_new(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        let written = f.write_all(bytes).and_then(|_| f.sync_all());
        if written.is_err() {
            drop(f);
            let _ = fs::remove_file(path); // ours: create_new made it
        }
        written
    }
    let tmp: PathBuf = target.with_file_name(format!(".nd-{}-{}.img.tmp", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
    write(&tmp, bytes)?;
    // A hard link never replaces a file, unlike a rename.
    let linked = fs::hard_link(&tmp, target);
    let _ = fs::remove_file(&tmp);
    match linked {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => write(target, bytes), // no hard links (FAT, some shares)
        r => r,
    }
}

fn store_local(root: &Path, dir: &str, name: &str, bytes: &[u8]) -> Result<String, String> {
    let path = safe_join(root, dir)?;
    fs::create_dir_all(&path).map_err(|e| format!("Cannot make the folder “{dir}”: {e}"))?;
    // Again, now that the folder exists: a link may have appeared.
    let path = safe_join(root, dir)?;
    if let Some(found) = same_local(&path, name, bytes) {
        return Ok(found);
    }
    for n in 1..MAX_TRIES {
        let name = candidate(name, n);
        match create_new(&path.join(&name), bytes) {
            Ok(()) => return Ok(name),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                // Made by someone else since the scan.
                if fs::read(path.join(&name)).is_ok_and(|b| b == bytes) {
                    return Ok(name);
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("No free name for the picture".into())
}

fn store_remote(lib: &RemoteLib, dir: &str, name: &str, bytes: &[u8]) -> Result<String, String> {
    let join = |n: &str| if dir.is_empty() { n.to_string() } else { format!("{dir}/{n}") };
    remote::rel_parts(dir)?;
    if !dir.is_empty() {
        lib.mkdir(dir)?;
    }
    let sftp = lib.sftp()?;
    let listing = sftp.read_dir(&lib.abs(dir)?).map_err(String::from)?;
    for entry in &listing {
        if is_image_name(&entry.name)
            && entry.attrs.size == Some(bytes.len() as u64)
            && lib.read(&join(&entry.name)).is_ok_and(|b| b == bytes)
        {
            return Ok(entry.name.clone());
        }
    }
    // Written under a hidden name first; the rename of plain SFTP never replaces a file.
    let tmp = join(&format!(".nd-{}-{}.img.tmp", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
    if let Err(e) = lib.create(&tmp, bytes) {
        let _ = lib.remove_file(&tmp);
        return Err(e);
    }
    let from = lib.abs(&tmp)?;
    let mut failed = "No free name for the picture".to_string();
    for n in 1..MAX_TRIES {
        let name = candidate(name, n);
        let to = lib.abs(&join(&name))?;
        match sftp.stat(&to) {
            Err(SftpError::NotFound) => {}
            Ok(_) => continue,
            Err(e) => {
                failed = e.into();
                break;
            }
        }
        match sftp.rename(&from, &to) {
            Ok(()) => return Ok(name),
            Err(_) if sftp.stat(&to).is_ok() => {} // taken just now
            Err(e) => {
                failed = e.into();
                break;
            }
        }
    }
    let _ = lib.remove_file(&tmp);
    Err(failed)
}

/// Store a picture for the note `note` (for a companion note: the file it belongs to) and
/// return the Markdown link destination, relative to the note's folder.
pub fn store(loc: &Loc, note: &str, name: &str, bytes: &[u8], beside: bool) -> Result<String, String> {
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(too_large(name));
    }
    let kind = sniff(bytes).ok_or_else(|| format!("“{name}” is not a picture NoteDeck can show"))?;
    let name = clean_name(name, kind);
    let note_dir = note.rsplit_once('/').map_or("", |(d, _)| d);
    let sub = if beside { "" } else { "assets" };
    let dir = [note_dir, sub].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("/");
    let stored = match loc {
        Loc::Local(root) => store_local(root, &dir, &name, bytes)?,
        Loc::Remote(lib) => store_remote(lib, &dir, &name, bytes)?,
        Loc::One(..) => return Err(crate::state::ONLY_THIS_FILE.into()),
    };
    let rel = if sub.is_empty() { stored } else { format!("{sub}/{stored}") };
    Ok(mdlinks::encode_path(&rel))
}

fn too_large(name: &str) -> String {
    format!("“{name}” is larger than {} MB, so it wasn't added", MAX_IMAGE_BYTES / (1024 * 1024))
}

/// Read a dropped file, refusing folders and huge files before reading them.
fn read_source(path: &Path) -> Result<Vec<u8>, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let meta = fs::metadata(path).map_err(|e| format!("Cannot read “{name}”: {e}"))?;
    if !meta.is_file() {
        return Err(format!("“{name}” is not a file"));
    }
    if meta.len() > MAX_IMAGE_BYTES {
        return Err(too_large(&name));
    }
    fs::read(path).map_err(|e| format!("Cannot read “{name}”: {e}"))
}

/// Store several dropped files; one bad file does not stop the others.
fn store_files(loc: &Loc, note: &str, paths: &[String], beside: bool) -> ImageImport {
    let mut out = ImageImport::default();
    for p in paths {
        let path = Path::new(p);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match read_source(path).and_then(|bytes| store(loc, note, &name, &bytes, beside)) {
            Ok(link) => out.links.push(link),
            Err(e) => out.errors.push(e),
        }
    }
    out
}

fn beside_note(state: &AppState) -> bool {
    state.config.lock().unwrap_or_else(|e| e.into_inner()).images_beside_note
}

fn header(request: &Request<'_>, key: &str) -> Result<String, String> {
    let value = request.headers().get(key).and_then(|v| v.to_str().ok()).ok_or_else(|| format!("missing {key}"))?;
    Ok(percent_encoding::percent_decode_str(value).decode_utf8_lossy().into_owned())
}

/// A pasted picture. Raw body; headers `root`, `note` and `name`. Returns the link destination.
#[tauri::command]
pub async fn add_image(state: State<'_, AppState>, request: Request<'_>) -> Result<String, String> {
    let InvokeBody::Raw(data) = request.body() else {
        return Err("expected raw bytes".into());
    };
    let root: u32 = header(&request, "root")?.parse().map_err(|_| "bad root")?;
    let (note, name) = (header(&request, "note")?, header(&request, "name")?);
    let loc = state.loc(root)?;
    let beside = beside_note(&state);
    let data = data.to_vec();
    crate::commands::blocking(move || store(&loc, &note, &name, &data, beside)).await
}

/// Picture files dropped from the file manager (`paths` are absolute).
#[tauri::command]
pub async fn add_image_files(state: State<'_, AppState>, root: u32, note: String, paths: Vec<String>) -> Result<ImageImport, String> {
    let loc = state.loc(root)?;
    let beside = beside_note(&state);
    crate::commands::blocking(move || Ok(store_files(&loc, &note, &paths, beside))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;

    fn png(extra: u8) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        b.push(extra);
        b
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn same_name_never_overwrites_and_same_picture_is_reused() {
        let root = temp_dir("images-names");
        let loc = Loc::Local(root.clone());
        assert_eq!(store(&loc, "n/a.md", "p.png", &png(1), false).unwrap(), "assets/p.png");
        assert_eq!(store(&loc, "n/a.md", "p.png", &png(2), false).unwrap(), "assets/p%20%282%29.png");
        // The same bytes again, under any name.
        assert_eq!(store(&loc, "n/a.md", "p.png", &png(1), false).unwrap(), "assets/p.png");
        assert_eq!(store(&loc, "n/a.md", "other.png", &png(2), false).unwrap(), "assets/p%20%282%29.png");
        assert_eq!(files(&root.join("n/assets")), ["p (2).png", "p.png"]);
        assert_eq!(fs::read(root.join("n/assets/p.png")).unwrap(), png(1));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn beside_the_note_and_at_the_library_root() {
        let root = temp_dir("images-beside");
        fs::write(root.join("p.png"), b"not mine").unwrap();
        let loc = Loc::Local(root.clone());
        assert_eq!(store(&loc, "a.md", "p.png", &png(1), true).unwrap(), "p%20%282%29.png");
        assert_eq!(fs::read(root.join("p.png")).unwrap(), b"not mine");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn create_new_leaves_an_existing_file_and_no_temporary_one() {
        let dir = temp_dir("images-create");
        fs::write(dir.join("a.png"), b"old").unwrap();
        assert_eq!(create_new(&dir.join("a.png"), b"new").unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(dir.join("a.png")).unwrap(), b"old");
        assert_eq!(files(&dir), ["a.png"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pictures_added_at_once_all_survive() {
        let root = temp_dir("images-race");
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let loc = Loc::Local(root.clone());
                std::thread::spawn(move || store(&loc, "a.md", "same.png", &png(i), false).unwrap())
            })
            .collect();
        let mut links: Vec<String> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        links.sort();
        links.dedup();
        assert_eq!(links.len(), 8);
        assert_eq!(files(&root.join("assets")).len(), 8);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_pictures_of_a_sensible_size_are_accepted() {
        let root = temp_dir("images-refuse");
        let loc = Loc::Local(root.clone());
        assert!(store(&loc, "a.md", "x.png", b"#!/bin/sh", false).unwrap_err().contains("not a picture"));
        assert!(store(&loc, "a.md", "x.png", b"", false).is_err());
        let mut big = png(0);
        big.resize(MAX_IMAGE_BYTES as usize + 1, 0);
        assert!(store(&loc, "a.md", "x.png", &big, false).unwrap_err().contains("larger than"));
        assert!(store(&loc, "../a.md", "x.png", &png(0), false).is_err());
        assert!(!root.join("assets").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_assets_link_out_of_the_library_is_refused() {
        let root = temp_dir("images-escape");
        let outside = temp_dir("images-outside");
        std::os::unix::fs::symlink(&outside, root.join("assets")).unwrap();
        assert!(store(&Loc::Local(root.clone()), "a.md", "x.png", &png(0), false).is_err());
        assert!(files(&outside).is_empty());
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn names_and_types() {
        assert_eq!(clean_name("My shot.PNG", "png"), "My shot.PNG");
        assert_eq!(clean_name("photo.jpeg", "jpg"), "photo.jpeg");
        assert_eq!(clean_name("wrong.gif", "png"), "wrong.png");
        assert_eq!(clean_name("../../.hidden", "png"), "hidden.png");
        assert_eq!(clean_name("..", "png"), "image.png");
        assert_eq!(clean_name("", "svg"), "image.svg");
        assert!(clean_name(&"é".repeat(400), "png").len() <= 184);
        assert_eq!(sniff(b"<?xml version=\"1.0\"?>\n<svg xmlns=\"x\"/>"), Some("svg"));
        assert_eq!(sniff(b"<html></html>"), None);
        assert_eq!(sniff(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpg"));
    }

    #[test]
    fn a_bad_dropped_file_does_not_stop_the_others() {
        let src = temp_dir("images-drop-src");
        let root = temp_dir("images-drop-lib");
        fs::write(src.join("one shot.png"), png(1)).unwrap();
        fs::write(src.join("fake.png"), b"text").unwrap();
        fs::write(src.join("two.png"), png(2)).unwrap();
        let paths: Vec<String> = ["one shot.png", "fake.png", "missing.png", "two.png"]
            .iter()
            .map(|n| src.join(n).to_string_lossy().into_owned())
            .collect();
        let got = store_files(&Loc::Local(root.clone()), "a.md", &paths, false);
        assert_eq!(got.links, ["assets/one%20shot.png", "assets/two.png"]);
        assert_eq!(got.errors.len(), 2);
        fs::remove_dir_all(&src).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }
}
