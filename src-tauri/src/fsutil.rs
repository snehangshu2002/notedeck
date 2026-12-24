//! Safe file writing. Everything that replaces a user's file goes through here, so a crash
//! never leaves half a file, and a save never erases a change it has not seen.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use notedeck_types::{DiffLine, CONFLICT_PREFIX};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
/// Held from the version check to the rename, so two saves in this process (an editor's and a
/// captured line's) can't both pass the check.
static PUBLISH: Mutex<()> = Mutex::new(());

/// Fingerprint of a file's bytes (FNV-1a 64 and the length). It is fixed, not per build,
/// because co-editing peers on other computers compare the versions they saved.
pub fn version(bytes: &[u8]) -> String {
    format!("{:016x}-{:x}", fnv1a(bytes), bytes.len())
}

/// FNV-1a. What it gives is stored and compared between computers: it must never change.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// `Err` when `current` (what is stored now) is neither the version the caller started from
/// nor already the text being saved. The error carries the stored version.
pub fn check_version(current: &[u8], new: &[u8], expected: Option<&str>) -> Result<(), String> {
    let Some(expected) = expected else { return Ok(()) };
    let now = version(current);
    if now == expected || current == new {
        return Ok(());
    }
    Err(format!("{CONFLICT_PREFIX}{now}"))
}

/// The file's bytes, or `None` when it doesn't exist.
pub fn read_opt(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Decode text that is about to be edited and written back. Lossy decoding would damage it.
pub fn utf8(bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| "This file isn't UTF-8 text, so NoteDeck won't change it".to_string())
}

fn write_temp(target: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let parent = target.parent().ok_or(ErrorKind::InvalidInput)?;
    // A hidden, short name: not listed or indexed, and valid however long the file's name is.
    let tmp = parent.join(format!(".nd-{}-{}.tmp", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
    let res = (|| {
        let mut f = fs::File::options().write(true).create_new(true).open(&tmp)?;
        f.write_all(bytes)?;
        if let Ok(m) = fs::metadata(target) {
            fs::set_permissions(&tmp, m.permissions())?;
        }
        f.sync_all()
    })();
    match res {
        Ok(()) => Ok(tmp),
        Err(e) => {
            // The name is ours unless creating it failed because it was taken.
            if e.kind() != ErrorKind::AlreadyExists {
                let _ = fs::remove_file(&tmp);
            }
            Err(e)
        }
    }
}

/// Where the folder (but not the file) is read-only there is no room for a temporary file.
fn write_in_place(target: &Path, bytes: &[u8], check: impl Fn() -> Result<(), String>) -> Result<String, String> {
    check()?;
    fs::write(target, bytes).map_err(|e| e.to_string())?;
    Ok(version(bytes))
}

/// Replace `target` in one step (temporary file next to it, then rename). With `expected`, only
/// if the file still has that version; a missing file is created. Returns the new version.
pub fn save(target: &Path, bytes: &[u8], expected: Option<&str>) -> Result<String, String> {
    let check = || match read_opt(target)? {
        Some(cur) if expected.is_some() => check_version(&cur, bytes, expected),
        _ => Ok(()),
    };
    let parent = target.parent().ok_or("Invalid path")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let existing = fs::metadata(target).ok().filter(|m| m.is_file());
    if existing.as_ref().is_some_and(|m| m.permissions().readonly()) {
        return Err("The file is read-only".into()); // a rename would replace it anyway
    }
    let tmp = match write_temp(target, bytes) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::PermissionDenied && existing.is_some() => return write_in_place(target, bytes, check),
        Err(e) => return Err(e.to_string()),
    };
    // Checked last, so the time between the check and the rename is as short as possible.
    let _one = PUBLISH.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = check() {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        if e.kind() == ErrorKind::PermissionDenied && existing.is_some() {
            return write_in_place(target, bytes, check);
        }
        return Err(e.to_string());
    }
    #[cfg(unix)]
    if let Ok(d) = fs::File::open(parent) {
        let _ = d.sync_all(); // make the rename itself survive a power cut
    }
    Ok(version(bytes))
}

/// Move to the system's trash.
pub fn trash(path: &Path) -> Result<(), trash::Error> {
    // By default macOS is asked through Finder, by AppleScript: that needs a permission, and
    // nothing can be deleted when it is refused.
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut context = trash::TrashContext::default();
        context.set_delete_method(DeleteMethod::NsFileManager);
        context.delete(path)
    }
    #[cfg(not(target_os = "macos"))]
    trash::delete(path)
}

pub fn atomic_write(target: &Path, bytes: &[u8]) -> Result<(), String> {
    save(target, bytes, None).map(|_| ())
}

const DIFF_CONTEXT: usize = 3;
/// Above this many cell comparisons the changed part is shown as one removed and one added block.
const DIFF_MAX_CELLS: usize = 4_000_000;

/// Line diff from `old` to `new`, with a few unchanged lines around each change.
pub fn diff_lines(old: &str, new: &str) -> Vec<DiffLine> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (ma, mb) = (&a[start..a.len() - end], &b[start..b.len() - end]);

    let mut all: Vec<(char, &str)> = a[..start].iter().map(|l| (' ', *l)).collect();
    if ma.len().saturating_mul(mb.len()) > DIFF_MAX_CELLS {
        all.extend(ma.iter().map(|l| ('-', *l)));
        all.extend(mb.iter().map(|l| ('+', *l)));
    } else {
        // Longest common subsequence, filled from the end so it can be walked forwards.
        let w = mb.len() + 1;
        let mut t = vec![0u32; (ma.len() + 1) * w];
        for i in (0..ma.len()).rev() {
            for j in (0..mb.len()).rev() {
                t[i * w + j] = if ma[i] == mb[j] { t[(i + 1) * w + j + 1] + 1 } else { t[(i + 1) * w + j].max(t[i * w + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < ma.len() || j < mb.len() {
            if i < ma.len() && j < mb.len() && ma[i] == mb[j] {
                all.push((' ', ma[i]));
                i += 1;
                j += 1;
            } else if j == mb.len() || (i < ma.len() && t[(i + 1) * w + j] >= t[i * w + j + 1]) {
                all.push(('-', ma[i]));
                i += 1;
            } else {
                all.push(('+', mb[j]));
                j += 1;
            }
        }
    }
    all.extend(a[a.len() - end..].iter().map(|l| (' ', *l)));

    let mut keep = vec![false; all.len()];
    for (i, (tag, _)) in all.iter().enumerate() {
        if *tag != ' ' {
            let last = (i + DIFF_CONTEXT).min(all.len() - 1);
            keep[i.saturating_sub(DIFF_CONTEXT)..=last].fill(true);
        }
    }
    let mut out = Vec::new();
    let mut skipped = false;
    for (k, (tag, text)) in keep.into_iter().zip(all) {
        if k {
            if skipped {
                out.push(DiffLine { tag: '~', text: String::new() });
            }
            out.push(DiffLine { tag, text: text.to_string() });
        }
        skipped = !k;
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn of_two_saves_from_one_version_only_one_wins() {
        let dir = temp_dir("save-race");
        let f = dir.join("note.md");
        for _ in 0..20 {
            fs::write(&f, "base").unwrap();
            let base = version(b"base");
            let threads: Vec<_> = (0..4)
                .map(|i| {
                    let (f, base) = (f.clone(), base.clone());
                    std::thread::spawn(move || save(&f, format!("base {i}").as_bytes(), Some(&base)))
                })
                .collect();
            let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
            assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{results:?}");
            assert!(results.iter().filter_map(|r| r.as_ref().err()).all(|e| e.starts_with(CONFLICT_PREFIX)));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_save_never_erases_an_outside_change() {
        let dir = temp_dir("conflict");
        let f = dir.join("note.md");
        fs::write(&f, "one").unwrap();
        let v1 = version(b"one");

        // Unchanged since it was read: saved, and the returned version allows the next save.
        let v2 = save(&f, b"two", Some(&v1)).unwrap();
        // Syncthing or another editor replaces it.
        fs::write(&f, "outside").unwrap();
        let err = save(&f, b"three", Some(&v2)).unwrap_err();
        assert_eq!(err, format!("{CONFLICT_PREFIX}{}", version(b"outside")));
        assert_eq!(fs::read_to_string(&f).unwrap(), "outside");
        // Accepting that version (the user chose "Keep mine") lets the save through.
        let seen = err.strip_prefix(CONFLICT_PREFIX).unwrap();
        save(&f, b"three", Some(seen)).unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "three");
        // Both sides ended up with the same text: nothing to ask about.
        save(&f, b"three", Some(&v1)).unwrap();
        // Deleted outside: the text in the editor is the only copy left, so it is written.
        fs::remove_file(&f).unwrap();
        save(&f, b"four", Some(&v1)).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary files left");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_save_leaves_the_old_file_and_permissions_survive() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("atomic");
        let f = dir.join("run.sh");
        fs::write(&f, "old").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o750)).unwrap();
        // Another open handle keeps seeing the complete old file: it was replaced, not truncated.
        let mut open = fs::File::open(&f).unwrap();
        atomic_write(&f, b"new").unwrap();
        let mut seen = String::new();
        std::io::Read::read_to_string(&mut open, &mut seen).unwrap();
        assert_eq!(seen, "old");
        assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o750);

        // A folder in the way makes the rename fail: error, and no temporary file left behind.
        fs::create_dir_all(dir.join("taken/x")).unwrap();
        assert!(atomic_write(&dir.join("taken"), b"x").is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn diff_shows_changes_with_context() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh";
        let new = "a\nb\nc\nd\ne\nF\ng\nh\ni";
        let got: Vec<String> = diff_lines(old, new).iter().map(|l| format!("{}{}", l.tag, l.text)).collect();
        assert_eq!(got, ["~", " c", " d", " e", "-f", "+F", " g", " h", "+i"]);
        assert!(diff_lines("same", "same").is_empty());
        assert_eq!(diff_lines("", "x").len(), 1);
    }
}
