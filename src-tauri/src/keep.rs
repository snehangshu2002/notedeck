//! Keeps what the user wrote *about* files (tags, favourites, companion notes, PDF highlights,
//! properties) attached to them when the file itself goes away and comes back, or moves:
//! - trashed in the app: set aside in the `trashed` table (mirrored in `meta.json`) and put
//!   back when the same file returns (`restore_returned`);
//! - moved to another library: `collect` there, `put` here;
//! - renamed or moved by another program: `find_moves` pairs the file that vanished with the
//!   one that appeared.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::db::{self, PdfAnnotation, PropRow};
use crate::meta_sync::{self, MetaPropValue};

type R<T> = Result<T, String>;

/// (path, mtime, size)
pub type Stamped = (String, i64, i64);

fn e(err: rusqlite::Error) -> String {
    err.to_string()
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct FileData {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favorite: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<PdfAnnotation>,
    /// Comments on a note, with the marks of deleted ones.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<crate::comments::Row>,
    /// Properties of non-Markdown files (Markdown keeps them in the file).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, MetaPropValue>,
}

/// Data of a trashed file, waiting for the file to come back.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Trashed {
    pub path: String,
    /// Modification time and size identify the file; a new file that only reuses the name
    /// doesn't get the old one's notes. Folders match by path.
    pub mtime: i64,
    pub size: i64,
    #[serde(default)]
    pub is_dir: bool,
    pub data: FileData,
}

/// Everything the user attached to `path` and, for a folder, to what is inside.
pub fn collect(conn: &Connection, path: &str) -> R<Vec<(String, FileData)>> {
    let prefix = format!("{path}/");
    let mut stmt = conn
        .prepare(
            "SELECT path FROM tags WHERE source = 'manual' UNION SELECT path FROM favorites
             UNION SELECT path FROM file_notes UNION SELECT path FROM pdf_annotations
             UNION SELECT path FROM note_props UNION SELECT path FROM note_comments",
        )
        .map_err(e)?;
    let paths: Vec<String> = stmt.query_map([], |r| r.get(0)).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
    let mut out = Vec::new();
    for p in paths.into_iter().filter(|p| p == path || p.starts_with(&prefix)) {
        let data = one(conn, &p)?;
        if data != FileData::default() {
            out.push((p, data));
        }
    }
    Ok(out)
}

fn one(conn: &Connection, path: &str) -> R<FileData> {
    let mut stmt = conn.prepare("SELECT tag FROM tags WHERE path = ?1 AND source = 'manual' ORDER BY tag").map_err(e)?;
    let tags = stmt.query_map(params![path], |r| r.get(0)).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
    let mut stmt = conn.prepare("SELECT added FROM favorites WHERE path = ?1").map_err(e)?;
    let favorite = stmt.query_map(params![path], |r| r.get(0)).map_err(e)?.next().transpose().map_err(e)?;
    let properties = if db::is_markdown(path) {
        BTreeMap::new()
    } else {
        let props = db::get_note_props(conn, path).map_err(e)?;
        props.into_iter().map(|p| (p.key, MetaPropValue { value: p.value, value_type: p.value_type })).collect()
    };
    Ok(FileData {
        tags,
        favorite,
        note: db::get_file_note(conn, path).map_err(e)?,
        annotations: db::get_pdf_annotations(conn, path).map_err(e)?,
        comments: crate::comments::of_path(conn, path)?,
        properties,
    })
}

/// Attach `data` to `path`, adding to what is already there.
pub fn put(conn: &mut Connection, path: &str, data: &FileData) -> R<()> {
    db::restore_manual_tags(conn, &BTreeMap::from([(path.to_string(), data.tags.clone())])).map_err(e)?;
    if let Some(added) = data.favorite {
        db::restore_favorites(conn, &BTreeMap::from([(path.to_string(), added)])).map_err(e)?;
    }
    if !data.note.trim().is_empty() {
        let have = db::get_file_note(conn, path).map_err(e)?;
        if have.trim().is_empty() {
            db::restore_file_note(conn, path, &data.note).map_err(e)?;
        } else if !have.contains(&data.note) {
            db::restore_file_note(conn, path, &format!("{have}\n\n{}", data.note)).map_err(e)?;
        }
    }
    for ann in &data.annotations {
        let mut ann = PdfAnnotation { path: path.to_string(), ..ann.clone() };
        // Ids are unique only within one library and one computer.
        if db::get_pdf_annotation_by_id(conn, &ann.id).map_err(e)?.is_some_and(|a| a.path != path) {
            ann.id = format!("ann-{}", uuid::Uuid::new_v4());
        }
        db::upsert_pdf_annotation(conn, &ann).map_err(e)?;
    }
    let moved: Vec<_> = data
        .comments
        .iter()
        .map(|c| match c.path == path {
            true => c.clone(),
            false => crate::comments::Row { path: path.to_string(), moved: crate::comments::now_ms().max(c.moved + 1), ..c.clone() },
        })
        .collect();
    crate::comments::absorb_rows(conn, &moved)?;
    let have: Vec<PropRow> = db::get_note_props(conn, path).map_err(e)?;
    for (key, p) in data.properties.iter().filter(|(k, _)| !have.iter().any(|h| h.key == **k)) {
        db::upsert_note_prop(conn, path, key, &p.value, &p.value_type).map_err(e)?;
    }
    Ok(())
}

/// Remove the data of `path` (and what is inside) from this library, after it was stored elsewhere.
pub fn remove(conn: &Connection, meta_root: &Path, path: &str, adjacent: bool) -> R<()> {
    // First what another computer added, which would else come back with the next write.
    crate::comments::absorb(meta_root, conn)?;
    db::remove_meta(conn, path).map_err(e)?;
    meta_sync::remove_sidecar(meta_root, path, adjacent);
    meta_sync::sync_meta_json(meta_root, conn)
}

// ------------------------------------------------------------------ trash

/// What to set aside when `path` is trashed. Call it before the file goes, for its stamp.
pub fn before_trash(conn: &Connection, path: &str, stamp: impl Fn(&str) -> Option<(i64, i64, bool)>) -> R<Vec<Trashed>> {
    let items = collect(conn, path)?.into_iter();
    Ok(items
        .map(|(path, data)| {
            let (mtime, size, is_dir) = stamp(&path).unwrap_or_default();
            Trashed { path, mtime, size, is_dir, data }
        })
        .collect())
}

/// The file is in the trash: set its data aside and remove it from view.
pub fn after_trash(conn: &mut Connection, meta_root: &Path, path: &str, items: &[Trashed], adjacent: bool) -> R<()> {
    add_trashed(conn, items)?; // first: from here on it is stored twice, never not at all
    remove(conn, meta_root, path, adjacent)
}

pub fn add_trashed(conn: &mut Connection, items: &[Trashed]) -> R<()> {
    let tx = conn.transaction().map_err(e)?;
    for t in items {
        let json = serde_json::to_string(t).map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT OR REPLACE INTO trashed(path, mtime, size, item) VALUES (?1, ?2, ?3, ?4)",
            params![t.path, t.mtime, t.size, json],
        )
        .map_err(e)?;
    }
    tx.commit().map_err(e)
}

pub fn all_trashed(conn: &Connection) -> R<Vec<Trashed>> {
    let mut stmt = conn.prepare("SELECT item FROM trashed ORDER BY path, mtime, size").map_err(e)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(e)?;
    Ok(rows.filter_map(|r| r.ok()).filter_map(|s| serde_json::from_str(&s).ok()).collect())
}

/// Put data back on files that returned from the trash. True if any did.
pub fn restore_returned(
    conn: &mut Connection,
    meta_root: &Path,
    adjacent: bool,
    stamp: impl Fn(&str) -> Option<(i64, i64, bool)>,
) -> R<bool> {
    let mut any = false;
    for t in all_trashed(conn)? {
        let same = stamp(&t.path).is_some_and(|(m, s, dir)| dir == t.is_dir && (dir || (m, s) == (t.mtime, t.size)));
        if !same {
            continue;
        }
        put(conn, &t.path, &t.data)?;
        conn.execute("DELETE FROM trashed WHERE path = ?1 AND mtime = ?2 AND size = ?3", params![t.path, t.mtime, t.size]).map_err(e)?;
        meta_sync::sync_file_sidecar(meta_root, conn, &t.path, adjacent)?;
        any = true;
    }
    if any {
        meta_sync::sync_meta_json(meta_root, conn)?;
    }
    Ok(any)
}

/// Stamp of a local file or folder for the functions above.
pub fn local_stamp(root: &Path, rel: &str) -> Option<(i64, i64, bool)> {
    let abs = crate::state::safe_join(root, rel).ok()?;
    let (m, s) = crate::library::stamp(&abs)?;
    Some((m, s, abs.is_dir()))
}

// ------------------------------------------------------------------ outside renames

/// Pair files that vanished with files that appeared: same time and size, first with the same
/// name (moved), then with the same extension (renamed). Only pairs with no other candidate on
/// either side count; a wrong guess would put notes on the wrong file.
pub fn find_moves(gone: &[Stamped], fresh: &[Stamped]) -> Vec<(String, String)> {
    fn name(p: &str) -> &str {
        p.rsplit('/').next().unwrap_or(p)
    }
    fn ext(p: &str) -> String {
        name(p).rsplit_once('.').map(|(_, x)| x.to_lowercase()).unwrap_or_default()
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for by_name in [true, false] {
        let key = |f: &Stamped| (f.1, f.2, if by_name { name(&f.0).to_string() } else { ext(&f.0) });
        let mut groups: HashMap<_, (Vec<&str>, Vec<&str>)> = HashMap::new();
        for f in gone.iter().filter(|f| !out.iter().any(|(o, _)| *o == f.0)) {
            groups.entry(key(f)).or_default().0.push(&f.0);
        }
        for f in fresh.iter().filter(|f| !out.iter().any(|(_, n)| *n == f.0)) {
            groups.entry(key(f)).or_default().1.push(&f.0);
        }
        let found: Vec<_> = groups
            .into_iter()
            // All empty files look alike.
            .filter(|((_, size, _), _)| *size > 0)
            .filter_map(|(_, (g, f))| match (&g[..], &f[..]) {
                ([g], [f]) => Some((g.to_string(), f.to_string())),
                _ => None,
            })
            .collect();
        out.extend(found);
    }
    out
}

/// Carry the data of files another program renamed or moved. True if there was any.
pub fn follow_moves(conn: &mut Connection, meta_root: &Path, adjacent: bool, gone: &[Stamped], fresh: &[Stamped]) -> R<bool> {
    let mut any = false;
    for (old, new) in find_moves(gone, fresh) {
        let data = one(conn, &old)?;
        // A path that already has data of its own is some other file's.
        if data == FileData::default() || one(conn, &new)? != FileData::default() {
            continue;
        }
        put(conn, &new, &data)?;
        meta_sync::sync_file_sidecar(meta_root, conn, &new, adjacent)?;
        remove(conn, meta_root, &old, adjacent)?;
        any = true;
    }
    Ok(any)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::temp_dir;
    use std::fs;

    fn annotate(conn: &mut Connection, root: &Path, path: &str) {
        db::set_tags(conn, path, &["exam".into()]).unwrap();
        db::toggle_favorite(conn, path).unwrap();
        db::save_file_note(conn, path, "Read chapter 3").unwrap();
        db::upsert_note_prop(conn, path, "status", "read", "string").unwrap();
        let ann = PdfAnnotation {
            id: "ann-1".into(),
            path: path.into(),
            page: 2,
            rect_json: "[]".into(),
            quote: "energy".into(),
            comment: "why?".into(),
            color: "yellow".into(),
            updated: 5,
        };
        db::upsert_pdf_annotation(conn, &ann).unwrap();
        meta_sync::sync_file_sidecar(root, conn, path, false).unwrap();
        meta_sync::sync_meta_json(root, conn).unwrap();
    }

    fn assert_annotated(conn: &Connection, path: &str) {
        let d = one(conn, path).unwrap();
        assert_eq!(d.tags, ["exam"]);
        assert!(d.favorite.is_some());
        assert_eq!(d.note, "Read chapter 3");
        assert_eq!(d.annotations[0].comment, "why?");
        assert_eq!(d.properties["status"].value, "read");
    }

    #[test]
    fn trashed_data_returns_with_the_file_but_not_with_a_namesake() {
        let root = temp_dir("keep-trash");
        let trash = temp_dir("keep-bin");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/a.pdf"), "original").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(5000);
        fs::File::options().write(true).open(root.join("sub/a.pdf")).unwrap().set_modified(old).unwrap();
        let mut conn = db::open(&root).unwrap();
        annotate(&mut conn, &root, "sub/a.pdf");

        // What `trash_entry` does for a folder, with a plain move standing in for the trash.
        let items = before_trash(&conn, "sub", |p| local_stamp(&root, p)).unwrap();
        fs::rename(root.join("sub"), trash.join("sub")).unwrap();
        after_trash(&mut conn, &root, "sub", &items, false).unwrap();
        assert_eq!(one(&conn, "sub/a.pdf").unwrap(), FileData::default());
        assert!(!restore_returned(&mut conn, &root, false, |p| local_stamp(&root, p)).unwrap());

        // A different file with the same name doesn't inherit anything.
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/a.pdf"), "another").unwrap();
        assert!(!restore_returned(&mut conn, &root, false, |p| local_stamp(&root, p)).unwrap());
        fs::remove_dir_all(root.join("sub")).unwrap();

        // The index is disposable: the set-aside data must survive losing it.
        drop(conn);
        for f in ["index.db", "index.db-wal", "index.db-shm"] {
            let _ = fs::remove_file(root.join(".notedeck").join(f));
        }
        let mut conn = db::open(&root).unwrap();
        fs::rename(trash.join("sub"), root.join("sub")).unwrap();
        assert!(restore_returned(&mut conn, &root, false, |p| local_stamp(&root, p)).unwrap());
        assert_annotated(&conn, "sub/a.pdf");
        assert!(meta_sync::sidecar_path(&root, "sub/a.pdf", false).unwrap().is_file());
        assert!(all_trashed(&conn).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
        fs::remove_dir_all(&trash).unwrap();
    }

    #[test]
    fn pairs_only_unmistakable_moves() {
        let f = |p: &str, m: i64, s: i64| (p.to_string(), m, s);
        // Renamed; moved with its folder, next to a twin of the same time and size.
        let moves = find_moves(
            &[f("a.pdf", 1, 10), f("old/x.md", 2, 20), f("old/y.md", 2, 20)],
            &[f("b.pdf", 1, 10), f("new/x.md", 2, 20), f("new/y.md", 2, 20)],
        );
        let mut moves: Vec<_> = moves.iter().map(|(a, b)| format!("{a}>{b}")).collect();
        moves.sort();
        assert_eq!(moves, ["a.pdf>b.pdf", "old/x.md>new/x.md", "old/y.md>new/y.md"]);
        // Two candidates, a different size, another type, empty files: no guess.
        assert!(find_moves(&[f("a.md", 1, 10)], &[f("b.md", 1, 10), f("c.md", 1, 10)]).is_empty());
        assert!(find_moves(&[f("a.md", 1, 10)], &[f("b.md", 1, 11)]).is_empty());
        assert!(find_moves(&[f("a.md", 1, 10)], &[f("b.pdf", 1, 10)]).is_empty());
        assert!(find_moves(&[f("a.md", 1, 0)], &[f("b.md", 1, 0)]).is_empty());
    }

    #[test]
    fn data_follows_an_outside_rename_and_a_move_to_another_library() {
        let root = temp_dir("keep-rename");
        fs::write(root.join("a.pdf"), "x").unwrap();
        fs::write(root.join("b.pdf"), "x").unwrap();
        let mut conn = db::open(&root).unwrap();
        annotate(&mut conn, &root, "a.pdf");
        // Properties of a file deleted outside stay too (the watcher only drops the index).
        db::remove_index(&conn, "a.pdf").unwrap();
        let (gone, fresh) = ([("a.pdf".to_string(), 1, 1)], [("b.pdf".to_string(), 1, 1)]);
        assert!(follow_moves(&mut conn, &root, false, &gone, &fresh).unwrap());
        assert_annotated(&conn, "b.pdf");
        assert_eq!(one(&conn, "a.pdf").unwrap(), FileData::default());

        // Into a library where another file already uses the highlight's id.
        let other = temp_dir("keep-other");
        fs::write(other.join("z.pdf"), "x").unwrap();
        fs::write(other.join("c.pdf"), "x").unwrap();
        let mut conn2 = db::open(&other).unwrap();
        annotate(&mut conn2, &other, "z.pdf");
        for (_, data) in collect(&conn, "b.pdf").unwrap() {
            put(&mut conn2, "c.pdf", &data).unwrap();
        }
        assert_annotated(&conn2, "c.pdf");
        assert_annotated(&conn2, "z.pdf");
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
        let _ = fs::remove_dir_all(&other); // Windows: the index is still open
    }
}
