//! Disposable-index sidecar mirroring.
//!
//! Mirrors user metadata so deleting `<root>/.notedeck/index.db` loses zero user data:
//! - Manual tags, favorites, and non-markdown custom properties -> `<root>/.notedeck/meta.json`
//!   (sorted keys, pretty JSON for clean Git / Syncthing merges).
//! - Companion notes (`file_notes`) and PDF highlights (`pdf_annotations`) -> readable Markdown
//!   sidecar `<root>/.notedeck/sidecars/<relpath>.notes.md`, or `<root>/<relpath>.notes.md`
//!   when `Config::adjacent_sidecars` is enabled.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::db::{self, PdfAnnotation, PropRow, META_DIR};
use crate::fsutil::atomic_write;
use crate::library::is_hidden;
use crate::state::{safe_join, to_rel};

pub const META_JSON_NAME: &str = "meta.json";
pub const SIDECARS_DIR_NAME: &str = "sidecars";
const SIDECAR_SUFFIX: &str = ".notes.md";
const HEADER_PREFIX: &str = "<!-- notedeck-sidecar: v1 path=";
const HEADER_SUFFIX: &str = " -->";
const ANN_START: &str = "<!-- notedeck-pdf-annotations:start -->";
const ANN_END: &str = "<!-- notedeck-pdf-annotations:end -->";
const ANN_HEADING: &str = "## PDF Annotations";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MetaPropValue {
    pub value: String,
    pub value_type: String,
}

/// Top-level fields are declared in alphabetical order so pretty JSON is fully sorted.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MetaJson {
    /// Comments on notes and the marks of deleted ones (`comments`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<crate::comments::Row>,
    #[serde(default)]
    pub favorites: BTreeMap<String, i64>,
    #[serde(default)]
    pub properties: BTreeMap<String, BTreeMap<String, MetaPropValue>>,
    #[serde(default)]
    pub tags: BTreeMap<String, Vec<String>>,
    /// Data of files in the system trash, kept in case they come back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trashed: Vec<crate::keep::Trashed>,
    #[serde(default = "default_version")]
    pub version: u32,
    /// What a newer NoteDeck wrote and this one does not know: kept when the file is rewritten.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn default_version() -> u32 {
    1
}

impl Default for MetaJson {
    fn default() -> Self {
        Self {
            comments: Vec::new(),
            extra: BTreeMap::new(),
            favorites: BTreeMap::new(),
            properties: BTreeMap::new(),
            tags: BTreeMap::new(),
            trashed: Vec::new(),
            version: default_version(),
        }
    }
}

/// Validate a library-relative path string (no `..`, no leading/trailing slashes, no root prefix).
pub(crate) fn validate_rel(rel: &str) -> Result<String, String> {
    let trimmed = rel.trim_matches('/');
    if trimmed.is_empty() {
        return Err("Empty path".into());
    }
    let mut parts = Vec::new();
    for c in Path::new(trimmed).components() {
        match c {
            Component::Normal(p) => parts.push(p.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => return Err("Invalid relative path".into()),
        }
    }
    if parts.is_empty() {
        return Err("Empty path".into());
    }
    Ok(parts.join("/"))
}

pub fn meta_json_path(root: &Path) -> PathBuf {
    root.join(META_DIR).join(META_JSON_NAME)
}

pub fn sidecars_root(root: &Path) -> PathBuf {
    root.join(META_DIR).join(SIDECARS_DIR_NAME)
}

/// Resolve the `.notes.md` sidecar path for `rel`, ensuring it stays confined inside `root`
/// (and inside `.notedeck/sidecars/` when `adjacent` is false).
pub fn sidecar_path(root: &Path, rel: &str, adjacent: bool) -> Result<PathBuf, String> {
    let clean = validate_rel(rel)?;
    // Verify the source path itself does not escape root (e.g. via symlinks).
    let _ = safe_join(root, &clean)?;
    let sidecar_rel = if adjacent {
        format!("{clean}{SIDECAR_SUFFIX}")
    } else {
        format!("{META_DIR}/{SIDECARS_DIR_NAME}/{clean}{SIDECAR_SUFFIX}")
    };
    safe_join(root, &sidecar_rel)
}

/// Returns `true` if `path` is a NoteDeck-managed adjacent `.notes.md` sidecar file
/// (starts with our explicit marker header), so ordinary user notes named `*.notes.md`
/// are never hidden or skipped.
pub fn is_adjacent_sidecar(path: &Path) -> bool {
    let name = match path.file_name().and_then(|n| n.to_str()) {
        Some(n) => n,
        None => return false,
    };
    if !name.ends_with(SIDECAR_SUFFIX) {
        return false;
    }
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    use std::io::Read;
    let mut buf = [0u8; 64];
    let n = f.read(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]);
    head.trim_start_matches('\u{feff}').starts_with(HEADER_PREFIX)
}

// ---------------------------------------------------------------- meta.json

/// Rebuild and write `<root>/.notedeck/meta.json` from the current DB state.
pub fn sync_meta_json(root: &Path, conn: &Connection) -> Result<(), String> {
    // Comments another computer wrote into the file are not to be written over.
    crate::comments::absorb(root, conn)?;
    let target = safe_join(root, &format!("{META_DIR}/{META_JSON_NAME}"))?;
    let extra = fs::read(&target).ok().and_then(|b| serde_json::from_slice::<MetaJson>(&b).ok()).map(|m| m.extra).unwrap_or_default();
    let tags = db::all_manual_tags(conn).map_err(|e| e.to_string())?;
    let favorites = db::all_favorites(conn).map_err(|e| e.to_string())?;
    let raw_props = db::all_non_md_props(conn).map_err(|e| e.to_string())?;
    let properties = raw_props
        .into_iter()
        .map(|(path, map)| {
            let converted = map
                .into_iter()
                .map(|(k, p)| {
                    (
                        k,
                        MetaPropValue {
                            value: p.value,
                            value_type: p.value_type,
                        },
                    )
                })
                .collect();
            (path, converted)
        })
        .collect();

    let payload = MetaJson {
        comments: crate::comments::all(conn)?,
        extra,
        favorites,
        properties,
        tags,
        trashed: crate::keep::all_trashed(conn)?,
        version: default_version(),
    };
    let json = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    atomic_write(&target, json.as_bytes())?;
    crate::comments::seen(conn, json.as_bytes())
}

// ---------------------------------------------------------------- .notes.md sidecars

pub fn format_sidecar_md(rel: &str, note_body: &str, annotations: &[PdfAnnotation]) -> String {
    let encoded_path = serde_json::to_string(rel).unwrap_or_else(|_| "\"\"".into());
    let mut out = String::new();
    out.push_str(HEADER_PREFIX);
    out.push_str(&encoded_path);
    out.push_str(HEADER_SUFFIX);
    out.push_str("\n\n");

    let has_note = !note_body.trim().is_empty();
    if has_note {
        out.push_str(note_body);
        if !note_body.ends_with('\n') {
            out.push('\n');
        }
    }

    // A note that quotes a highlights block gets an empty block of its own after it, because the
    // reader takes the last one.
    if !annotations.is_empty() || find_ann_block(note_body).is_some() {
        if has_note {
            out.push('\n');
        }
        out.push_str(ANN_START);
        out.push('\n');
        out.push_str(ANN_HEADING);
        out.push_str("\n\n");
        let mut sorted: Vec<PdfAnnotation> = annotations.to_vec();
        sorted.sort_by(|a, b| a.page.cmp(&b.page).then_with(|| a.id.cmp(&b.id)));
        for ann in &sorted {
            let quote_one_line = ann.quote.replace(['\r', '\n'], " ");
            out.push_str(&format!(
                "- **p. {}** `{}`: \"{}\"\n",
                ann.page, ann.color, quote_one_line
            ));
            if !ann.comment.trim().is_empty() {
                for line in ann.comment.lines() {
                    out.push_str(&format!("  - {line}\n"));
                }
            }
        }
        let json = serde_json::to_string_pretty(&sorted).unwrap_or_else(|_| "[]".into());
        // Backticks occur only inside strings here. Older versions end the block at the first ```.
        let json = json.replace('`', "\\u0060");
        out.push_str("\n```json\n");
        out.push_str(&json);
        out.push_str("\n```\n");
        out.push_str(ANN_END);
        out.push('\n');
    }

    out
}

pub struct ParsedSidecar {
    pub path: String,
    pub note_body: String,
    pub annotations: Vec<PdfAnnotation>,
    /// There is a highlights block, but it is cut or unreadable.
    pub damaged: bool,
}

/// The lines of `text` without their line ends, each with the byte offset where it starts.
fn line_ranges(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut at = 0;
    text.split_inclusive('\n').map(move |raw| {
        let start = at;
        at += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        (start, line.strip_suffix('\r').unwrap_or(line))
    })
}

/// Where the last highlights block starts: the marker and the heading, each on a line of its own.
/// Quotes and comments never match, because they are written with a prefix or inside JSON strings.
fn find_ann_block(text: &str) -> Option<usize> {
    let mut found = None;
    let mut marker = None;
    for (start, line) in line_ranges(text) {
        if line == ANN_HEADING && marker.is_some() {
            found = marker;
        }
        marker = (line == ANN_START).then_some(start);
    }
    found
}

/// The highlights in a block, or `None` if its JSON is missing, cut or broken.
fn read_ann_block(block: &str) -> Option<Vec<PdfAnnotation>> {
    let (start, fence) = line_ranges(block).filter(|(_, line)| *line == "```json").last()?;
    // The JSON itself says where it ends: files of older versions can have ``` in its strings.
    serde_json::Deserializer::from_str(&block[start + fence.len()..])
        .into_iter::<Vec<PdfAnnotation>>()
        .next()?
        .ok()
}

pub fn parse_sidecar_md(content: &str, fallback_path: &str) -> Option<ParsedSidecar> {
    let text = content.strip_prefix('\u{feff}').unwrap_or(content);
    let (first_line, rest) = match text.split_once('\n') {
        Some((l, r)) => (l.trim_end_matches('\r'), r),
        None => (text.trim_end_matches('\r'), ""),
    };
    let encoded = first_line
        .strip_prefix(HEADER_PREFIX)?
        .strip_suffix(HEADER_SUFFIX)?;
    let path = serde_json::from_str::<String>(encoded)
        .ok()
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| fallback_path.to_string());

    // Strip the single blank separator line written after the header.
    let body_section = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .unwrap_or(rest);

    let mut annotations: Vec<PdfAnnotation> = Vec::new();
    let mut note_part = body_section;

    let mut damaged = false;
    if let Some(start) = find_ann_block(body_section) {
        match read_ann_block(&body_section[start..]) {
            Some(parsed) => annotations = parsed,
            None => damaged = true,
        }
        for ann in &mut annotations {
            ann.path = path.clone();
        }
        note_part = body_section[..start].trim_end_matches(['\r', '\n']);
    }

    // Drop the single trailing newline we added when serializing if present.
    let note_body = note_part
        .strip_suffix("\r\n")
        .or_else(|| note_part.strip_suffix('\n'))
        .unwrap_or(note_part)
        .to_string();

    let note_body = if note_body.trim().is_empty() {
        String::new()
    } else {
        note_body
    };

    Some(ParsedSidecar {
        path,
        note_body,
        annotations,
        damaged,
    })
}

fn prune_empty_parents(mut dir: &Path, stop_at: &Path) {
    while dir != stop_at && dir.starts_with(stop_at) {
        if fs::remove_dir(dir).is_err() {
            break;
        }
        match dir.parent() {
            Some(p) => dir = p,
            None => break,
        }
    }
}

/// Mirror `file_notes` and `pdf_annotations` for `rel` to its `.notes.md` sidecar.
/// Deletes the sidecar if both note body and annotations are empty.
pub fn sync_file_sidecar(
    root: &Path,
    conn: &Connection,
    rel: &str,
    adjacent: bool,
) -> Result<(), String> {
    let note_body = db::get_file_note(conn, rel).map_err(|e| e.to_string())?;
    let annotations = db::get_pdf_annotations(conn, rel).map_err(|e| e.to_string())?;
    let target = sidecar_path(root, rel, adjacent)?;

    if note_body.trim().is_empty() && annotations.is_empty() {
        if target.exists() {
            let _ = fs::remove_file(&target);
            if !adjacent {
                if let Some(parent) = target.parent() {
                    let base = sidecars_root(root).canonicalize().unwrap_or_else(|_| sidecars_root(root));
                    prune_empty_parents(parent, &base);
                }
            }
        }
        return Ok(());
    }

    let md = format_sidecar_md(rel, &note_body, &annotations);
    atomic_write(&target, md.as_bytes())
}

/// Remove the `.notes.md` sidecar (file or folder subtree) of an entry that was trashed or moved.
pub fn remove_sidecar(root: &Path, rel: &str, adjacent: bool) {
    let Ok(clean) = validate_rel(rel) else { return };
    for is_adj in if adjacent { vec![true, false] } else { vec![false] } {
        let base_rel = if is_adj {
            clean.clone()
        } else {
            format!("{META_DIR}/{SIDECARS_DIR_NAME}/{clean}")
        };
        if let Ok(file_sc) = safe_join(root, &format!("{base_rel}{SIDECAR_SUFFIX}")) {
            if file_sc.is_file() && (!is_adj || is_adjacent_sidecar(&file_sc)) {
                let _ = fs::remove_file(&file_sc);
                if !is_adj {
                    if let Some(parent) = file_sc.parent() {
                        let stop = sidecars_root(root).canonicalize().unwrap_or_else(|_| sidecars_root(root));
                        prune_empty_parents(parent, &stop);
                    }
                }
            }
        }
        if !is_adj {
            if let Ok(dir_sc) = safe_join(root, &base_rel) {
                if dir_sc.is_dir() {
                    let _ = fs::remove_dir_all(&dir_sc);
                    if let Some(parent) = dir_sc.parent() {
                        let stop = sidecars_root(root).canonicalize().unwrap_or_else(|_| sidecars_root(root));
                        prune_empty_parents(parent, &stop);
                    }
                }
            }
        }
    }
}

/// Rewrite sidecar file(s) and `meta.json` after a rename or move of `old_rel` -> `new_rel`.
pub fn sync_after_rename(
    root: &Path,
    conn: &Connection,
    old_rel: &str,
    new_rel: &str,
    adjacent: bool,
) -> Result<(), String> {
    if old_rel != new_rel {
        let (prefix_len, prefix) = (new_rel.chars().count() as i64 + 1, format!("{new_rel}/"));
        let mut affected: Vec<String> = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT path FROM file_notes WHERE path = ?1 OR substr(path, 1, ?2) = ?3
                     UNION
                     SELECT path FROM pdf_annotations WHERE path = ?1 OR substr(path, 1, ?2) = ?3",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params![new_rel, prefix_len, prefix], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            for r in rows {
                if let Ok(p) = r {
                    affected.push(p);
                }
            }
        }
        remove_sidecar(root, old_rel, adjacent);
        for p in affected {
            let _ = sync_file_sidecar(root, conn, &p, adjacent);
        }
    }
    sync_meta_json(root, conn)
}

// ---------------------------------------------------------------- restore

fn restore_sidecar_file(conn: &mut Connection, path: &Path, fallback_rel: &str) -> bool {
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };
    let Some(parsed) = parse_sidecar_md(&content, fallback_rel) else {
        return false;
    };
    let mut restored_any = false;
    // A damaged sidecar only fills gaps. Its highlights are left out, so they replace nothing.
    let keep_note = parsed.damaged
        && db::get_file_note(conn, &parsed.path).map_or(true, |n| !n.trim().is_empty());
    if !parsed.note_body.trim().is_empty() && !keep_note {
        if db::restore_file_note(conn, &parsed.path, &parsed.note_body).is_ok() {
            restored_any = true;
        }
    }
    if !parsed.annotations.is_empty() {
        if db::replace_pdf_annotations(conn, &parsed.path, &parsed.annotations).is_ok() {
            restored_any = true;
        }
    }
    restored_any
}

/// Restore manual tags, favorites, non-md custom properties, companion notes, and PDF annotations
/// from `<root>/.notedeck/meta.json` and `.notes.md` sidecars.
pub fn restore_from_sidecars(
    root: &Path,
    conn: &mut Connection,
    adjacent_sidecars: bool,
) -> Result<usize, String> {
    let mut restored = 0usize;

    // 1. meta.json (tags, favorites, non-md custom properties)
    let meta_path = meta_json_path(root);
    if meta_path.is_file() {
        if let Ok(text) = fs::read_to_string(&meta_path) {
            if let Ok(meta) = serde_json::from_str::<MetaJson>(&text) {
                if !meta.tags.is_empty() {
                    db::restore_manual_tags(conn, &meta.tags).map_err(|e| e.to_string())?;
                    restored += meta.tags.len();
                }
                if !meta.favorites.is_empty() {
                    db::restore_favorites(conn, &meta.favorites).map_err(|e| e.to_string())?;
                    restored += meta.favorites.len();
                }
                crate::keep::add_trashed(conn, &meta.trashed)?;
                crate::comments::absorb_rows(conn, &meta.comments)?;
                crate::comments::seen(conn, text.as_bytes())?;
                restored += meta.comments.len();
                for (path, props) in meta.properties {
                    let prop_rows: Vec<PropRow> = props
                        .into_iter()
                        .map(|(key, pv)| PropRow {
                            key,
                            value: pv.value,
                            value_type: pv.value_type,
                        })
                        .collect();
                    if !prop_rows.is_empty() {
                        db::replace_note_props(conn, &path, &prop_rows).map_err(|e| e.to_string())?;
                        restored += prop_rows.len();
                    }
                }
            }
        }
    }

    // 2. Central sidecars under <root>/.notedeck/sidecars/**/*.notes.md
    let sc_root = sidecars_root(root);
    if sc_root.is_dir() {
        for entry in WalkDir::new(&sc_root).follow_links(false).into_iter().filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(sc_rel) = to_rel(&sc_root, entry.path()) else { continue };
            let Some(target_rel) = sc_rel.strip_suffix(SIDECAR_SUFFIX) else { continue };
            if restore_sidecar_file(conn, entry.path(), target_rel) {
                restored += 1;
            }
        }
    }

    // 3. Adjacent sidecars next to files (only when enabled, and only files bearing our marker header).
    if adjacent_sidecars {
        let walker = WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !is_hidden(&e.file_name().to_string_lossy()));
        for entry in walker.filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(sc_rel) = to_rel(root, entry.path()) else { continue };
            let Some(target_rel) = sc_rel.strip_suffix(SIDECAR_SUFFIX) else { continue };
            if !is_adjacent_sidecar(entry.path()) {
                continue;
            }
            if restore_sidecar_file(conn, entry.path(), target_rel) {
                restored += 1;
            }
        }
    }

    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-meta-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn meta_json_is_sorted_pretty_and_restores_after_index_db_deletion() {
        let root = temp_dir("recover");
        fs::create_dir_all(root.join("papers")).unwrap();
        fs::write(root.join("papers/attn.pdf"), b"%PDF-1.4\n").unwrap();
        fs::write(root.join("zeta.md"), "# Zeta").unwrap();
        fs::write(root.join("alpha.md"), "# Alpha").unwrap();

        {
            let mut conn = db::open(&root).unwrap();
            db::set_tags(&conn, "zeta.md", &["z-tag".into(), "a-tag".into()]).unwrap();
            db::set_tags(&conn, "alpha.md", &["research".into()]).unwrap();
            // Inline tag should NOT be mirrored into meta.json.
            db::set_inline_tags(&conn, "alpha.md", &["inline-only".into()]).unwrap();
            db::toggle_favorite(&conn, "zeta.md").unwrap();
            db::toggle_favorite(&conn, "alpha.md").unwrap();
            db::save_file_note(&mut conn, "papers/attn.pdf", "Key insight:\nTransformers scale well.").unwrap();
            db::upsert_note_prop(&conn, "papers/attn.pdf", "status", "read", "string").unwrap();

            let ann = PdfAnnotation {
                id: "ann-1".into(),
                path: "papers/attn.pdf".into(),
                page: 3,
                rect_json: "[[0.1,0.2,0.8,0.25]]".into(),
                quote: "Attention is all you need".into(),
                comment: "Core claim\nRevisit section 3.2".into(),
                color: "yellow".into(),
                updated: 1_700_000_123,
            };
            db::upsert_pdf_annotation(&conn, &ann).unwrap();

            sync_meta_json(&root, &conn).unwrap();
            sync_file_sidecar(&root, &conn, "papers/attn.pdf", false).unwrap();
        }

        // Verify meta.json formatting and sorted keys.
        let raw_meta = fs::read_to_string(meta_json_path(&root)).unwrap();
        assert!(raw_meta.contains('\n'), "meta.json should be pretty-printed");
        let idx_alpha = raw_meta.find("\"alpha.md\"").unwrap();
        let idx_zeta = raw_meta.find("\"zeta.md\"").unwrap();
        assert!(idx_alpha < idx_zeta, "keys should be sorted");
        assert!(!raw_meta.contains("inline-only"), "inline tags must not pollute meta.json");

        // Verify sidecar exists inside .notedeck/sidecars/ and is readable Markdown.
        let sc_file = sidecar_path(&root, "papers/attn.pdf", false).unwrap();
        let sc_text = fs::read_to_string(&sc_file).unwrap();
        assert!(sc_text.contains("Transformers scale well."));
        assert!(sc_text.contains("## PDF Annotations"));
        assert!(sc_text.contains("Attention is all you need"));

        // Delete index.db (and WAL/SHM if present) completely!
        let meta_dir = root.join(META_DIR);
        for name in ["index.db", "index.db-wal", "index.db-shm"] {
            let _ = fs::remove_file(meta_dir.join(name));
        }
        assert!(!meta_dir.join("index.db").exists());

        // Reopen DB -> everything must automatically restore from sidecars.
        let conn = db::open(&root).unwrap();
        assert_eq!(db::get_tags(&conn, "zeta.md").unwrap(), vec!["a-tag", "z-tag"]);
        assert_eq!(db::get_tags(&conn, "alpha.md").unwrap(), vec!["research"]);
        assert!(db::is_favorite(&conn, "alpha.md"));
        assert!(db::is_favorite(&conn, "zeta.md"));
        assert_eq!(
            db::get_file_note(&conn, "papers/attn.pdf").unwrap(),
            "Key insight:\nTransformers scale well."
        );
        // FTS for companion notes must also be populated after restore.
        let hits = db::search(&conn, 1, "Transformers", 10).unwrap();
        assert!(hits.iter().any(|h| h.path == "papers/attn.pdf" && h.source == "note"));

        let anns = db::get_pdf_annotations(&conn, "papers/attn.pdf").unwrap();
        assert_eq!(anns.len(), 1);
        assert_eq!(anns[0].id, "ann-1");
        assert_eq!(anns[0].page, 3);
        assert_eq!(anns[0].quote, "Attention is all you need");
        assert_eq!(anns[0].comment, "Core claim\nRevisit section 3.2");
        assert_eq!(anns[0].color, "yellow");
        assert_eq!(anns[0].updated, 1_700_000_123);

        let props = db::get_note_props(&conn, "papers/attn.pdf").unwrap();
        assert_eq!(props.len(), 1);
        assert_eq!(props[0].key, "status");
        assert_eq!(props[0].value, "read");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn adjacent_sidecar_round_trips_and_distinguishes_normal_notes_md() {
        let root = temp_dir("adjacent");
        fs::write(root.join("report.pdf"), b"%PDF-1.4\n").unwrap();
        fs::write(root.join("ordinary.notes.md"), "# Regular note\nNot a sidecar.").unwrap();

        assert!(!is_adjacent_sidecar(&root.join("ordinary.notes.md")));

        {
            let mut conn = db::open_with_sidecars(&root, true).unwrap();
            db::save_file_note(&mut conn, "report.pdf", "Check table 2").unwrap();
            sync_file_sidecar(&root, &conn, "report.pdf", true).unwrap();
        }

        let adj = root.join("report.pdf.notes.md");
        assert!(adj.is_file());
        assert!(is_adjacent_sidecar(&adj));

        // Delete index.db and reopen with adjacent_sidecars = true.
        let _ = fs::remove_file(root.join(META_DIR).join("index.db"));
        let conn = db::open_with_sidecars(&root, true).unwrap();
        assert_eq!(db::get_file_note(&conn, "report.pdf").unwrap(), "Check table 2");
        assert_eq!(db::get_file_note(&conn, "ordinary").unwrap(), "");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sidecar_path_rejects_traversal() {
        let root = temp_dir("safety");
        assert!(sidecar_path(&root, "../escape.md", false).is_err());
        assert!(sidecar_path(&root, "../escape.md", true).is_err());
        assert!(sidecar_path(&root, "", false).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    fn ann(id: &str, quote: &str, comment: &str) -> PdfAnnotation {
        PdfAnnotation {
            id: id.into(),
            path: "a.pdf".into(),
            page: 1,
            rect_json: "[[0.1,0.2,0.8,0.25]]".into(),
            quote: quote.into(),
            comment: comment.into(),
            color: "yellow".into(),
            updated: 5,
        }
    }

    /// Texts that look like the parts of a sidecar.
    fn tricky_annotations() -> Vec<PdfAnnotation> {
        vec![
            ann("1", "use ```rust fn main() {}``` here", "See:\n```json\n[]\n```\ndone"),
            ann("2", ANN_START, &format!("{ANN_START}\n{ANN_HEADING}\n```json\n[]\n```\n{ANN_END}")),
            ann("3", ANN_END, "```"),
        ]
    }

    /// The JSON as versions up to 0.3 wrote it, with plain backticks.
    fn as_old_version(md: &str) -> String {
        md.replace("\\u0060", "`")
    }

    #[test]
    fn highlights_with_code_fences_survive_losing_the_index() {
        let root = temp_dir("fences");
        fs::write(root.join("a.pdf"), b"%PDF-1.4\n").unwrap();
        let anns = tricky_annotations();
        let note = "Before\n```json\n[1]\n```\nAfter";
        {
            let mut conn = db::open(&root).unwrap();
            db::save_file_note(&mut conn, "a.pdf", note).unwrap();
            db::replace_pdf_annotations(&mut conn, "a.pdf", &anns).unwrap();
            sync_file_sidecar(&root, &conn, "a.pdf", false).unwrap();
        }
        for name in ["index.db", "index.db-wal", "index.db-shm"] {
            let _ = fs::remove_file(root.join(META_DIR).join(name));
        }
        let conn = db::open(&root).unwrap();
        assert_eq!(db::get_pdf_annotations(&conn, "a.pdf").unwrap(), anns);
        assert_eq!(db::get_file_note(&conn, "a.pdf").unwrap(), note);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn json_in_a_sidecar_has_no_backticks() {
        let md = format_sidecar_md("a.pdf", "", &tricky_annotations());
        let json = md.rsplit_once("\n```json\n").unwrap().1;
        let json = json.split_once("\n```\n").unwrap().0;
        assert!(!json.contains('`'), "older versions end the block at the first fence");
        assert_eq!(serde_json::from_str::<Vec<PdfAnnotation>>(json).unwrap(), tricky_annotations());
    }

    #[test]
    fn old_sidecars_with_plain_backticks_load() {
        let anns = tricky_annotations();
        let old = as_old_version(&format_sidecar_md("a.pdf", "Note", &anns));
        assert!(!old.contains("\\u0060"));
        for text in [old.clone(), old.replace('\n', "\r\n")] {
            let parsed = parse_sidecar_md(&text, "a.pdf").unwrap();
            assert_eq!(parsed.annotations, anns);
            assert_eq!(parsed.note_body, "Note");
        }
    }

    #[test]
    fn a_note_about_sidecars_stays_a_note() {
        let pasted = format_sidecar_md("b.pdf", "Inner", &[ann("9", "q", "c")]);
        let notes = [
            format!("Look:\n{pasted}\nEnd"),
            format!("The line\n{ANN_START}\nstarts a block"),
            format!("Only `{ANN_END}` and `{ANN_START}`"),
        ];
        for note in &notes {
            for anns in [vec![], tricky_annotations()] {
                let parsed = parse_sidecar_md(&format_sidecar_md("a.pdf", note, &anns), "a.pdf").unwrap();
                assert_eq!(&parsed.note_body, note);
                assert_eq!(parsed.annotations, anns);
            }
        }
    }

    #[test]
    fn a_cut_sidecar_does_not_replace_good_data() {
        let root = temp_dir("cut");
        let good = vec![ann("1", "good", "kept"), ann("2", "good too", "")];
        let full = format_sidecar_md("a.pdf", "Older note", &good);
        let file = root.join("a.pdf.notes.md");
        let json_at = full.find("```json").unwrap();
        // Cut in the readable list, at the start of the JSON and inside it.
        for cut in [json_at - 5, json_at + 8, json_at + 60, full.rfind(']').unwrap()] {
            for tail in ["", "\n```\n<!-- notedeck-pdf-annotations:end -->\n"] {
                fs::write(&file, format!("{}{tail}", &full[..cut])).unwrap();

                let mut conn = Connection::open_in_memory().unwrap();
                db::init_schema(&conn).unwrap();
                db::save_file_note(&mut conn, "a.pdf", "Good note").unwrap();
                db::replace_pdf_annotations(&mut conn, "a.pdf", &good).unwrap();
                restore_sidecar_file(&mut conn, &file, "a.pdf");
                assert_eq!(db::get_pdf_annotations(&conn, "a.pdf").unwrap(), good, "cut at {cut}");
                assert_eq!(db::get_file_note(&conn, "a.pdf").unwrap(), "Good note", "cut at {cut}");

                // With nothing to lose, the note is still used, without the cut block.
                let mut empty = Connection::open_in_memory().unwrap();
                db::init_schema(&empty).unwrap();
                restore_sidecar_file(&mut empty, &file, "a.pdf");
                assert_eq!(db::get_file_note(&empty, "a.pdf").unwrap(), "Older note", "cut at {cut}");
                assert!(db::get_pdf_annotations(&empty, "a.pdf").unwrap().is_empty());
            }
        }
        let _ = fs::remove_dir_all(&root);
    }
}
