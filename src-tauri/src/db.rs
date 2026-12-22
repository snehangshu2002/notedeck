//! Per-library SQLite database stored at `<root>/.notedeck/index.db`.
//! Holds the full-text index, companion file notes, tags, favorites and recently opened files.
//! Paths are stored relative to the library root so the folder can be moved.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
pub use notedeck_types::{LinkTarget, PdfAnnotation};

pub const META_DIR: &str = ".notedeck";

#[allow(dead_code)] // Convenience wrapper used by unit tests and callers without Config.
pub fn open(root: &Path) -> rusqlite::Result<Connection> {
    open_with_sidecars(root, false)
}

pub fn open_with_sidecars(root: &Path, adjacent_sidecars: bool) -> rusqlite::Result<Connection> {
    let dir = root.join(META_DIR);
    let db_path = dir.join("index.db");
    let db_missing = !db_path.exists();
    let _ = std::fs::create_dir_all(&dir);
    let mut conn = Connection::open(&db_path)?;
    init_schema(&conn)?;
    if db_missing || is_meta_empty(&conn) {
        let _ = crate::meta_sync::restore_from_sidecars(root, &mut conn, adjacent_sidecars);
    }
    Ok(conn)
}

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA cache_size=-4000;
         PRAGMA temp_store=FILE;
         PRAGMA wal_autocheckpoint=500;
         CREATE TABLE IF NOT EXISTS files(
             id INTEGER PRIMARY KEY,
             path TEXT NOT NULL UNIQUE,
             mtime INTEGER NOT NULL,
             size INTEGER NOT NULL);
         CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(
             name, body, tokenize = 'unicode61 remove_diacritics 2');
         CREATE TABLE IF NOT EXISTS file_notes(
             path TEXT PRIMARY KEY,
             body TEXT NOT NULL,
             updated INTEGER NOT NULL);
         CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
             path UNINDEXED, name, body, tokenize = 'unicode61 remove_diacritics 2');
         CREATE TABLE IF NOT EXISTS tags(
             path TEXT NOT NULL,
             tag TEXT NOT NULL,
             source TEXT NOT NULL DEFAULT 'manual',
             PRIMARY KEY(path, tag));
         CREATE INDEX IF NOT EXISTS tags_tag ON tags(tag);
         CREATE TABLE IF NOT EXISTS favorites(path TEXT PRIMARY KEY, added INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS recent(path TEXT PRIMARY KEY, opened INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS links(
             src_path TEXT NOT NULL,
             dst_path TEXT,
             raw_target TEXT NOT NULL,
             fragment TEXT,
             kind TEXT NOT NULL);
         CREATE INDEX IF NOT EXISTS links_src ON links(src_path);
         CREATE INDEX IF NOT EXISTS links_dst ON links(dst_path);
         CREATE TABLE IF NOT EXISTS note_props(
             path TEXT NOT NULL,
             key TEXT NOT NULL,
             value TEXT NOT NULL,
             value_type TEXT NOT NULL,
             PRIMARY KEY(path, key));
         CREATE INDEX IF NOT EXISTS note_props_kv ON note_props(key, value);
         CREATE TABLE IF NOT EXISTS pdf_annotations(
             id TEXT PRIMARY KEY,
             path TEXT NOT NULL,
             page INTEGER NOT NULL,
             rect_json TEXT NOT NULL,
             quote TEXT NOT NULL,
             comment TEXT NOT NULL,
             color TEXT NOT NULL,
             updated INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS pdf_annotations_path ON pdf_annotations(path);
         CREATE TABLE IF NOT EXISTS file_meta(
             path TEXT PRIMARY KEY,
             ext TEXT NOT NULL,
             page_count INTEGER,
             sheet_names TEXT,
             slide_count INTEGER);
         CREATE TABLE IF NOT EXISTS trashed(
             path TEXT NOT NULL,
             mtime INTEGER NOT NULL,
             size INTEGER NOT NULL,
             item TEXT NOT NULL,
             PRIMARY KEY(path, mtime, size));",
    )?;
    crate::tasks::init_schema(conn)?;
    // Migrate pre-Phase-1 `tags` table that lacked the `source` column.
    let has_source: bool = {
        let mut stmt = conn.prepare("PRAGMA table_info(tags)")?;
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get(1))?
            .collect::<rusqlite::Result<_>>()?;
        cols.iter().any(|c| c == "source")
    };
    if !has_source {
        conn.execute(
            "ALTER TABLE tags ADD COLUMN source TEXT NOT NULL DEFAULT 'manual'",
            [],
        )?;
    }
    Ok(())
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn child_prefix(path: &str) -> (i64, String) {
    let prefix = format!("{path}/");
    let len = path.chars().count() as i64 + 1;
    (len, prefix)
}

fn file_name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

// ---------------------------------------------------------------- index

pub fn file_stamp(conn: &Connection, path: &str) -> Option<(i64, i64)> {
    conn.query_row(
        "SELECT mtime, size FROM files WHERE path = ?1",
        params![path],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .ok()
    .flatten()
}

pub fn upsert_file(
    conn: &Connection,
    path: &str,
    mtime: i64,
    size: i64,
    name: &str,
    body: &str,
) -> rusqlite::Result<()> {
    let existing: Option<i64> = conn
        .query_row("SELECT id FROM files WHERE path = ?1", params![path], |r| r.get(0))
        .optional()?;
    let id = match existing {
        Some(id) => {
            conn.execute(
                "UPDATE files SET mtime = ?2, size = ?3 WHERE id = ?1",
                params![id, mtime, size],
            )?;
            conn.execute("DELETE FROM fts WHERE rowid = ?1", params![id])?;
            id
        }
        None => {
            conn.execute(
                "INSERT INTO files(path, mtime, size) VALUES (?1, ?2, ?3)",
                params![path, mtime, size],
            )?;
            conn.last_insert_rowid()
        }
    };
    conn.execute(
        "INSERT INTO fts(rowid, name, body) VALUES (?1, ?2, ?3)",
        params![id, name, body],
    )?;
    Ok(())
}

/// Remove index entries for a file, or for everything under a folder.
/// Preserves manual user tags/favorites/notes/pdf_annotations, and the properties of
/// non-Markdown files (they are stored nowhere else).
pub fn remove_index(conn: &Connection, path: &str) -> rusqlite::Result<()> {
    let (prefix_len, prefix) = child_prefix(path);
    conn.execute(
        "DELETE FROM fts WHERE rowid IN
            (SELECT id FROM files WHERE path = ?1 OR substr(path, 1, ?2) = ?3)",
        params![path, prefix_len, prefix],
    )?;
    conn.execute(
        "DELETE FROM files WHERE path = ?1 OR substr(path, 1, ?2) = ?3",
        params![path, prefix_len, prefix],
    )?;
    conn.execute(
        "DELETE FROM links WHERE src_path = ?1 OR substr(src_path, 1, ?2) = ?3",
        params![path, prefix_len, prefix],
    )?;
    conn.execute(
        "UPDATE links SET dst_path = NULL WHERE dst_path = ?1 OR substr(dst_path, 1, ?2) = ?3",
        params![path, prefix_len, prefix],
    )?;
    conn.execute(
        "DELETE FROM note_props WHERE (path = ?1 OR substr(path, 1, ?2) = ?3)
           AND (lower(path) LIKE '%.md' OR lower(path) LIKE '%.markdown'
             OR lower(path) LIKE '%.mdown' OR lower(path) LIKE '%.mkd')",
        params![path, prefix_len, prefix],
    )?;
    conn.execute(
        "DELETE FROM file_meta WHERE path = ?1 OR substr(path, 1, ?2) = ?3",
        params![path, prefix_len, prefix],
    )?;
    conn.execute(
        "DELETE FROM tags WHERE source = 'inline' AND (path = ?1 OR substr(path, 1, ?2) = ?3)",
        params![path, prefix_len, prefix],
    )?;
    crate::tasks::forget(conn, path)?;
    Ok(())
}

pub fn all_indexed_paths(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT path FROM files")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    rows.collect()
}

/// Markdown files keep their properties in the file itself.
pub fn is_markdown(path: &str) -> bool {
    let ext = path.rsplit_once('.').map(|(_, x)| x.to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "md" | "markdown" | "mdown" | "mkd")
}

/// (path, mtime, size) of the indexed file `path`, or of every indexed file under that folder.
pub fn indexed_stamps(conn: &Connection, path: &str) -> rusqlite::Result<Vec<(String, i64, i64)>> {
    let (prefix_len, prefix) = child_prefix(path);
    let mut stmt = conn.prepare("SELECT path, mtime, size FROM files WHERE path = ?1 OR substr(path, 1, ?2) = ?3")?;
    let rows = stmt.query_map(params![path, prefix_len, prefix], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    rows.collect()
}

/// Remove everything the user attached to a file. Only for data that was stored elsewhere first (see `keep`).
pub fn remove_meta(conn: &Connection, path: &str) -> rusqlite::Result<()> {
    let (prefix_len, prefix) = child_prefix(path);
    for table in ["tags", "favorites", "recent", "file_notes", "notes_fts", "pdf_annotations", "note_props"] {
        conn.execute(
            &format!("DELETE FROM {table} WHERE path = ?1 OR substr(path, 1, ?2) = ?3"),
            params![path, prefix_len, prefix],
        )?;
    }
    Ok(())
}

/// Keep all metadata and index rows attached when a file or folder is renamed or moved.
/// Runs inside a single SQLite transaction, preserves `files.id`, and handles case-only renames safely.
pub fn rename_path(conn: &mut Connection, old: &str, new: &str) -> rusqlite::Result<()> {
    if old == new {
        return Ok(());
    }
    let case_only = old.eq_ignore_ascii_case(new);
    let (old_len, old_prefix) = child_prefix(old);
    let (new_len, new_prefix) = child_prefix(new);
    let new_name = file_name_of(new);

    let tx = conn.transaction()?;

    if !case_only {
        // Clear any stale entries at the destination before moving rows there.
        tx.execute(
            "DELETE FROM fts WHERE rowid IN
                (SELECT id FROM files WHERE path = ?1 OR substr(path, 1, ?2) = ?3)",
            params![new, new_len, new_prefix],
        )?;
        tx.execute(
            "DELETE FROM files WHERE path = ?1 OR substr(path, 1, ?2) = ?3",
            params![new, new_len, new_prefix],
        )?;
        tx.execute(
            "DELETE FROM links WHERE src_path = ?1 OR substr(src_path, 1, ?2) = ?3",
            params![new, new_len, new_prefix],
        )?;
        for table in [
            "favorites",
            "recent",
            "file_notes",
            "notes_fts",
            "tags",
            "note_props",
            "pdf_annotations",
            "file_meta",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE path = ?1 OR substr(path, 1, ?2) = ?3"),
                params![new, new_len, new_prefix],
            )?;
        }
    }

    // Update `files` using plain UPDATE so `files.id` (and thus `fts.rowid`) never changes.
    tx.execute(
        "UPDATE files SET path = ?2 WHERE path = ?1",
        params![old, new],
    )?;
    tx.execute(
        "UPDATE files SET path = ?1 || substr(path, ?2) WHERE substr(path, 1, ?2) = ?3",
        params![new, old_len, old_prefix],
    )?;

    // Update searchable file name for a directly renamed file.
    tx.execute(
        "UPDATE fts SET name = ?2 WHERE rowid = (SELECT id FROM files WHERE path = ?1)",
        params![new, new_name],
    )?;

    for table in ["favorites", "recent", "file_notes", "pdf_annotations", "file_meta"] {
        tx.execute(
            &format!("UPDATE {table} SET path = ?2 WHERE path = ?1"),
            params![old, new],
        )?;
        tx.execute(
            &format!("UPDATE {table} SET path = ?1 || substr(path, ?2) WHERE substr(path, 1, ?2) = ?3"),
            params![new, old_len, old_prefix],
        )?;
    }

    // Keep companion note FTS entries in sync.
    tx.execute(
        "UPDATE notes_fts SET path = ?2, name = ?3 WHERE path = ?1",
        params![old, new, new_name],
    )?;
    tx.execute(
        "UPDATE notes_fts SET path = ?1 || substr(path, ?2) WHERE substr(path, 1, ?2) = ?3",
        params![new, old_len, old_prefix],
    )?;

    // Update links (both source and resolved destination paths).
    tx.execute(
        "UPDATE links SET src_path = ?2 WHERE src_path = ?1",
        params![old, new],
    )?;
    tx.execute(
        "UPDATE links SET src_path = ?1 || substr(src_path, ?2) WHERE substr(src_path, 1, ?2) = ?3",
        params![new, old_len, old_prefix],
    )?;
    tx.execute(
        "UPDATE links SET dst_path = ?2 WHERE dst_path = ?1",
        params![old, new],
    )?;
    tx.execute(
        "UPDATE links SET dst_path = ?1 || substr(dst_path, ?2) WHERE substr(dst_path, 1, ?2) = ?3",
        params![new, old_len, old_prefix],
    )?;

    tx.execute(
        "UPDATE OR REPLACE tags SET path = ?2 WHERE path = ?1",
        params![old, new],
    )?;
    tx.execute(
        "UPDATE OR REPLACE tags SET path = ?1 || substr(path, ?2) WHERE substr(path, 1, ?2) = ?3",
        params![new, old_len, old_prefix],
    )?;

    tx.execute(
        "UPDATE OR REPLACE note_props SET path = ?2 WHERE path = ?1",
        params![old, new],
    )?;
    tx.execute(
        "UPDATE OR REPLACE note_props SET path = ?1 || substr(path, ?2) WHERE substr(path, 1, ?2) = ?3",
        params![new, old_len, old_prefix],
    )?;

    crate::tasks::renamed(&tx, old, new)?;

    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------- companion file notes

pub fn has_file_note(conn: &Connection, path: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM file_notes WHERE path = ?1",
        params![path],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

pub fn get_file_note(conn: &Connection, path: &str) -> rusqlite::Result<String> {
    let body = conn
        .query_row(
            "SELECT body FROM file_notes WHERE path = ?1",
            params![path],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    Ok(body.unwrap_or_default())
}

/// Save a companion note for `path`. Empty/whitespace-only bodies delete the note and its FTS entry.
/// Returns `true` if a non-empty note is stored.
pub fn save_file_note(conn: &mut Connection, path: &str, body: &str) -> rusqlite::Result<bool> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM notes_fts WHERE path = ?1", params![path])?;
    if body.trim().is_empty() {
        tx.execute("DELETE FROM file_notes WHERE path = ?1", params![path])?;
        tx.commit()?;
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO file_notes(path, body, updated) VALUES (?1, ?2, ?3)
         ON CONFLICT(path) DO UPDATE SET body = excluded.body, updated = excluded.updated",
        params![path, body, now()],
    )?;
    tx.execute(
        "INSERT INTO notes_fts(path, name, body) VALUES (?1, ?2, ?3)",
        params![path, file_name_of(path), body],
    )?;
    tx.commit()?;
    Ok(true)
}

// ---------------------------------------------------------------- search

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Hit {
    pub root: u32,
    pub path: String,
    pub name: String,
    /// HTML-escaped snippet with <mark> around matches.
    pub snippet: String,
    pub score: f64,
    /// "file" for indexed file content, "note" for companion file_notes / annotation content.
    pub source: &'static str,
    /// "file" | "note" | "annotation"
    pub match_kind: &'static str,
    pub page: Option<i64>,
    pub sheet: Option<String>,
    pub line: Option<i64>,
}

/// Parsed faceted search query supporting `ext:`, `tag:`, `folder:`, `in:note`, and `prop:key=value`.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct ParsedSearchQuery {
    pub exts: Vec<String>,
    pub tags: Vec<String>,
    pub folders: Vec<String>,
    pub in_note: bool,
    pub props: Vec<(String, String)>,
    pub terms: Vec<String>,
}

impl ParsedSearchQuery {
    pub fn has_facets(&self) -> bool {
        !self.exts.is_empty()
            || !self.tags.is_empty()
            || !self.folders.is_empty()
            || self.in_note
            || !self.props.is_empty()
    }
}

pub fn parse_search_query(raw: &str) -> ParsedSearchQuery {
    let mut parsed = ParsedSearchQuery::default();
    for tok in raw.split_whitespace() {
        let lower = tok.to_lowercase();
        if let Some(val) = lower.strip_prefix("ext:") {
            let ext = val.trim().trim_start_matches('.').to_string();
            if !ext.is_empty() {
                parsed.exts.push(ext);
                continue;
            }
        } else if let Some(val) = lower.strip_prefix("tag:") {
            let tag = val.trim().trim_start_matches('#').to_string();
            if !tag.is_empty() {
                parsed.tags.push(tag);
                continue;
            }
        } else if let Some(val) = lower.strip_prefix("folder:") {
            let folder = val.trim().trim_matches('/').to_string();
            if !folder.is_empty() {
                parsed.folders.push(folder);
                continue;
            }
        } else if lower == "in:note" || lower == "in:notes" || lower == "in:annotation" || lower == "in:annotations" {
            parsed.in_note = true;
            continue;
        } else if let Some(kv) = tok.get(5..).filter(|_| lower.starts_with("prop:")) {
            if let Some((k, v)) = kv.split_once('=') {
                let key = k.trim().to_lowercase();
                let val = v.trim().to_lowercase();
                if !key.is_empty() && !val.is_empty() {
                    parsed.props.push((key, val));
                    continue;
                }
            }
        }
        parsed.terms.push(tok.to_string());
    }
    parsed
}

fn path_matches_facets(
    path: &str,
    parsed: &ParsedSearchQuery,
    tags_by_path: &std::collections::HashMap<String, HashSet<String>>,
    props_by_path: &std::collections::HashMap<String, std::collections::HashMap<String, String>>,
) -> bool {
    if !parsed.exts.is_empty() {
        let ext = Path::new(path)
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !parsed.exts.iter().any(|wanted| wanted == &ext) {
            return false;
        }
    }
    if !parsed.folders.is_empty() {
        let path_l = path.to_lowercase();
        let ok = parsed
            .folders
            .iter()
            .all(|f| path_l == *f || path_l.starts_with(&format!("{f}/")));
        if !ok {
            return false;
        }
    }
    if !parsed.tags.is_empty() {
        let Some(file_tags) = tags_by_path.get(path) else {
            return false;
        };
        if !parsed.tags.iter().all(|t| file_tags.contains(t)) {
            return false;
        }
    }
    if !parsed.props.is_empty() {
        let Some(file_props) = props_by_path.get(path) else {
            return false;
        };
        if !parsed
            .props
            .iter()
            .all(|(k, v)| file_props.get(k).map(String::as_str) == Some(v.as_str()))
        {
            return false;
        }
    }
    true
}

fn highlight_terms(text: &str, terms: &[String]) -> String {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut orig_chars: Vec<char> = clean.chars().take(160).collect();
    let truncated = clean.chars().count() > 160;
    if truncated {
        orig_chars.push('…');
    }
    let mut marked = vec![false; orig_chars.len()];
    if !terms.is_empty() && !orig_chars.is_empty() {
        let mut lower_chars = Vec::with_capacity(orig_chars.len());
        let mut lower_to_orig = Vec::with_capacity(orig_chars.len());
        for (idx, ch) in orig_chars.iter().enumerate() {
            for lc in ch.to_lowercase() {
                lower_chars.push(lc);
                lower_to_orig.push(idx);
            }
        }
        for t in terms {
            let t_chars: Vec<char> = t.chars().flat_map(char::to_lowercase).collect();
            if t_chars.is_empty() || t_chars.len() > lower_chars.len() {
                continue;
            }
            for i in 0..=lower_chars.len() - t_chars.len() {
                if lower_chars[i..i + t_chars.len()] == t_chars[..] {
                    for &orig_idx in &lower_to_orig[i..i + t_chars.len()] {
                        marked[orig_idx] = true;
                    }
                }
            }
        }
    }

    let mut out = String::with_capacity(orig_chars.len() + 16);
    let mut in_mark = false;
    for (idx, ch) in orig_chars.into_iter().enumerate() {
        if marked[idx] && !in_mark {
            out.push_str("<mark>");
            in_mark = true;
        } else if !marked[idx] && in_mark {
            out.push_str("</mark>");
            in_mark = false;
        }
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    if in_mark {
        out.push_str("</mark>");
    }
    out
}

fn load_facet_maps(
    conn: &Connection,
    parsed: &ParsedSearchQuery,
) -> (
    std::collections::HashMap<String, HashSet<String>>,
    std::collections::HashMap<String, std::collections::HashMap<String, String>>,
) {
    let mut tags_by_path: std::collections::HashMap<String, HashSet<String>> = Default::default();
    if !parsed.tags.is_empty() {
        if let Ok(mut stmt) = conn.prepare("SELECT path, tag FROM tags") {
            if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                for (p, t) in rows.flatten() {
                    tags_by_path.entry(p).or_default().insert(t.to_lowercase());
                }
            }
        }
    }
    let mut props_by_path: std::collections::HashMap<String, std::collections::HashMap<String, String>> = Default::default();
    if !parsed.props.is_empty() {
        if let Ok(mut stmt) = conn.prepare("SELECT path, key, value FROM note_props") {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            }) {
                for (p, k, v) in rows.flatten() {
                    props_by_path
                        .entry(p)
                        .or_default()
                        .insert(k.to_lowercase(), v.to_lowercase());
                }
            }
        }
    }
    (tags_by_path, props_by_path)
}

fn fts_query(q: &str) -> Option<String> {
    let terms: Vec<String> = q
        .split_whitespace()
        .map(|t| t.replace('"', ""))
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\"*"))
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

pub fn search(conn: &Connection, root: u32, q: &str, limit: usize) -> rusqlite::Result<Vec<Hit>> {
    let parsed = parse_search_query(q);
    let fts_q = fts_query(&parsed.terms.join(" "));
    if fts_q.is_none() && !parsed.has_facets() {
        return Ok(vec![]);
    }

    let (tags_by_path, props_by_path) = load_facet_maps(conn, &parsed);
    let lower_terms: Vec<String> = parsed.terms.iter().map(|t| t.to_lowercase()).collect();
    let sql_limit = if parsed.has_facets() { (limit * 20).max(500) } else { limit } as i64;
    let mut hits = Vec::new();

    match fts_q {
        Some(query) => {
            if !parsed.in_note {
                let mut stmt = conn.prepare(
                    "SELECT f.path, snippet(fts, 1, char(1), char(2), '…', 24), bm25(fts, 8.0, 1.0)
                     FROM fts JOIN files f ON f.id = fts.rowid
                     WHERE fts MATCH ?1 ORDER BY 3 LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![query, sql_limit], |r| {
                    let path: String = r.get(0)?;
                    let snip: String = r.get(1)?;
                    let score: f64 = r.get(2)?;
                    Ok((path, snip, score))
                })?;
                for row in rows {
                    let (path, snip, score) = row?;
                    if !path_matches_facets(&path, &parsed, &tags_by_path, &props_by_path) {
                        continue;
                    }
                    let snippet = snippet_html(&snip, is_markdown(&path));
                    hits.push(Hit {
                        root,
                        name: file_name_of(&path).to_string(),
                        path,
                        snippet,
                        score,
                        source: "file",
                        match_kind: "file",
                        page: None,
                        sheet: None,
                        line: None,
                    });
                }
            }
            {
                let mut stmt = conn.prepare(
                    "SELECT path, snippet(notes_fts, 2, char(1), char(2), '…', 24), bm25(notes_fts, 0.0, 4.0, 1.5)
                     FROM notes_fts
                     WHERE notes_fts MATCH ?1 ORDER BY 3 LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![query, sql_limit], |r| {
                    let path: String = r.get(0)?;
                    let snip: String = r.get(1)?;
                    let score: f64 = r.get(2)?;
                    Ok((path, snip, score))
                })?;
                for row in rows {
                    let (path, snip, score) = row?;
                    if !path_matches_facets(&path, &parsed, &tags_by_path, &props_by_path) {
                        continue;
                    }
                    hits.push(Hit {
                        root,
                        name: file_name_of(&path).to_string(),
                        path,
                        snippet: snippet_html(&snip, true),
                        score,
                        source: "note",
                        match_kind: "note",
                        page: None,
                        sheet: None,
                        line: None,
                    });
                }
            }
            // Search PDF annotations (quote + comment) with direct page jump.
            {
                let mut stmt = conn.prepare(
                    "SELECT path, page, quote, comment, updated FROM pdf_annotations ORDER BY updated DESC",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })?;
                for row in rows {
                    let (path, page, quote, comment, _updated) = row?;
                    if !path_matches_facets(&path, &parsed, &tags_by_path, &props_by_path) {
                        continue;
                    }
                    let combined = format!("{quote} {comment}").to_lowercase();
                    if lower_terms.iter().all(|t| combined.contains(t.as_str())) {
                        let raw_snip = if !comment.trim().is_empty() && !quote.trim().is_empty() {
                            format!("{quote} — {comment}")
                        } else if !comment.trim().is_empty() {
                            comment
                        } else {
                            quote
                        };
                        hits.push(Hit {
                            root,
                            name: file_name_of(&path).to_string(),
                            path,
                            snippet: highlight_terms(&raw_snip, &parsed.terms),
                            score: -0.5,
                            source: "note",
                            match_kind: "annotation",
                            page: Some(page),
                            sheet: None,
                            line: None,
                        });
                    }
                }
            }
        }
        None => {
            // Facet-only query.
            if parsed.in_note {
                let mut stmt = conn.prepare("SELECT path, body FROM file_notes ORDER BY updated DESC")?;
                let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for row in rows {
                    let (path, body) = row?;
                    if !path_matches_facets(&path, &parsed, &tags_by_path, &props_by_path) {
                        continue;
                    }
                    hits.push(Hit {
                        root,
                        name: file_name_of(&path).to_string(),
                        path,
                        snippet: highlight_terms(&plain_markdown(&body), &[]),
                        score: 0.0,
                        source: "note",
                        match_kind: "note",
                        page: None,
                        sheet: None,
                        line: None,
                    });
                }
                let mut stmt = conn.prepare(
                    "SELECT path, page, quote, comment FROM pdf_annotations ORDER BY updated DESC",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                for row in rows {
                    let (path, page, quote, comment) = row?;
                    if !path_matches_facets(&path, &parsed, &tags_by_path, &props_by_path) {
                        continue;
                    }
                    let raw_snip = if !comment.trim().is_empty() && !quote.trim().is_empty() {
                        format!("{quote} — {comment}")
                    } else if !comment.trim().is_empty() {
                        comment
                    } else {
                        quote
                    };
                    hits.push(Hit {
                        root,
                        name: file_name_of(&path).to_string(),
                        path,
                        snippet: highlight_terms(&raw_snip, &[]),
                        score: 0.1,
                        source: "note",
                        match_kind: "annotation",
                        page: Some(page),
                        sheet: None,
                        line: None,
                    });
                }
            } else {
                let mut stmt = conn.prepare("SELECT path FROM files ORDER BY path")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                for row in rows {
                    let path = row?;
                    if !path_matches_facets(&path, &parsed, &tags_by_path, &props_by_path) {
                        continue;
                    }
                    let snip = escape_html(&path);
                    hits.push(Hit {
                        root,
                        name: file_name_of(&path).to_string(),
                        path,
                        snippet: snip,
                        score: 0.0,
                        source: "file",
                        match_kind: "file",
                        page: None,
                        sheet: None,
                        line: None,
                    });
                }
            }
        }
    }

    hits.sort_by(|a, b| a.score.partial_cmp(&b.score).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(limit);
    Ok(hits)
}

/// HTML for an FTS snippet whose matches are wrapped in U+0001 / U+0002.
fn snippet_html(snip: &str, markdown: bool) -> String {
    let text = if markdown { plain_markdown(snip) } else { snip.split_whitespace().collect::<Vec<_>>().join(" ") };
    escape_html(&text).replace('\u{1}', "<mark>").replace('\u{2}', "</mark>")
}

/// A piece of Markdown as one readable line: no front matter, no heading, list, emphasis or
/// link syntax. Front matter is kept as `key: value` pairs only when the match is inside it.
/// The match markers U+0001 / U+0002 stay where they are.
fn plain_markdown(src: &str) -> String {
    let is_rule = |l: &str| l.trim().trim_start_matches('…') == "---";
    let is_yaml = |l: &str| {
        let t = l.trim();
        t.is_empty()
            || t.starts_with("- ")
            || t.split_once(':').is_some_and(|(k, _)| !k.trim().is_empty() && !k.trim().contains(' ') && !k.contains("//"))
    };
    let lines: Vec<&str> = src.lines().collect();
    let opens = lines.first().is_some_and(|l| is_rule(l));
    // The snippet may start inside the front matter: then its first line can be a cut one.
    let body_at = lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, l)| is_rule(l))
        .map(|(i, _)| i)
        .filter(|&i| opens || lines[0].starts_with('…') && lines[1..i].iter().all(|l| is_yaml(l)));
    let (front, body) = match body_at {
        Some(i) => (&lines[usize::from(opens)..i], &lines[i + 1..]),
        None if opens => (&lines[1..], &lines[..0]),
        None => (&lines[..0], &lines[..]),
    };
    let mut out: Vec<String> = Vec::new();
    if front.iter().any(|l| l.contains('\u{1}')) || (body.is_empty() && !front.is_empty()) {
        let pairs: Vec<&str> = front.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
        out.push(pairs.join(" \u{b7} "));
    }
    let mut in_code = false;
    for line in body {
        let mut l = line.trim();
        if l.starts_with("```") || l.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        // A rule, a setext underline or a table's separator row.
        if l.is_empty() || (l.len() > 2 && l.chars().all(|c| matches!(c, '-' | '=' | '*' | '_' | '|' | ':' | ' '))) {
            continue;
        }
        let mut heading = false;
        if !in_code {
            l = l.trim_start_matches(['>', ' ']);
            let h = l.trim_start_matches('#');
            if h.len() < l.len() && h.starts_with(' ') {
                heading = true;
                l = h.trim();
            }
            for m in ["- ", "* ", "+ "] {
                l = l.strip_prefix(m).unwrap_or(l);
            }
            for m in ["[ ] ", "[x] ", "[X] "] {
                l = l.strip_prefix(m).unwrap_or(l);
            }
        }
        let text = plain_inline(l);
        if !text.is_empty() {
            out.push(if heading { format!("{text} \u{b7}") } else { text });
        }
    }
    out.join(" ").trim_end_matches(" \u{b7}").to_string()
}

/// Inline Markdown without its syntax: `[[target|label]]`, `[label](url)`, emphasis, code, tables.
fn plain_inline(l: &str) -> String {
    let c: Vec<char> = l.chars().collect();
    let find = |from: usize, pat: &[char]| (from..c.len()).find(|&i| c[i..].starts_with(pat));
    let mut out = String::with_capacity(l.len());
    let mut i = 0;
    while i < c.len() {
        let rest = &c[i..];
        if rest.starts_with(&['[', '[']) || rest.starts_with(&['!', '[', '[']) {
            let start = i + if c[i] == '!' { 3 } else { 2 };
            if let Some(end) = find(start, &[']', ']']) {
                let inner: String = c[start..end].iter().collect();
                out.push_str(inner.rsplit('|').next().unwrap_or(&inner));
                i = end + 2;
                continue;
            }
        }
        if c[i] == '[' || rest.starts_with(&['!', '[']) {
            let start = i + if c[i] == '!' { 2 } else { 1 };
            if let Some(mid) = find(start, &[']', '(']) {
                if let Some(end) = find(mid + 2, &[')']) {
                    out.extend(&c[start..mid]);
                    i = end + 1;
                    continue;
                }
            }
        }
        let doubled = c.get(i + 1) == Some(&c[i]);
        match c[i] {
            '`' => {}
            '*' if doubled => i += 1,
            '~' | '_' if doubled => i += 1,
            // One `*` next to a word is emphasis; between spaces it is a multiplication.
            '*' if c.get(i + 1).is_some_and(|n| !n.is_whitespace()) || (i > 0 && !c[i - 1].is_whitespace()) => {}
            '|' => out.push(' '),
            ch => out.push(ch),
        }
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' | '\r' | '\t' => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------- tags & favorites

pub fn get_tags(conn: &Connection, path: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT tag FROM tags WHERE path = ?1 ORDER BY tag")?;
    let rows = stmt.query_map(params![path], |r| r.get(0))?;
    rows.collect()
}

/// Replace manually assigned tags (`source = 'manual'`) for `path`.
/// Tags that are already present with `source = 'inline'` stay `inline` so they
/// aren't duplicated into `meta.json` when the user edits an unrelated manual tag.
pub fn set_tags(conn: &Connection, path: &str, tags: &[String]) -> rusqlite::Result<()> {
    let inline: HashSet<String> = {
        let mut stmt = conn.prepare(
            "SELECT tag FROM tags WHERE path = ?1 AND source = 'inline'",
        )?;
        let rows = stmt.query_map(params![path], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    conn.execute(
        "DELETE FROM tags WHERE path = ?1 AND source = 'manual'",
        params![path],
    )?;
    for t in tags {
        let t = t.trim().trim_start_matches('#').to_lowercase();
        if !t.is_empty() && !inline.contains(&t) {
            conn.execute(
                "INSERT OR REPLACE INTO tags(path, tag, source) VALUES (?1, ?2, 'manual')",
                params![path, t],
            )?;
        }
    }
    Ok(())
}

/// Replace inline/frontmatter-extracted tags (`source = 'inline'`) for `path`.
/// Never modifies or deletes `source = 'manual'` tags.
pub fn set_inline_tags(conn: &Connection, path: &str, tags: &[String]) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM tags WHERE path = ?1 AND source = 'inline'",
        params![path],
    )?;
    for t in tags {
        let t = t.trim().trim_start_matches('#').to_lowercase();
        if !t.is_empty() {
            conn.execute(
                "INSERT OR IGNORE INTO tags(path, tag, source) VALUES (?1, ?2, 'inline')",
                params![path, t],
            )?;
        }
    }
    Ok(())
}

/// All manual tags grouped by path with sorted tag lists (for `meta.json` mirroring).
pub fn all_manual_tags(conn: &Connection) -> rusqlite::Result<BTreeMap<String, Vec<String>>> {
    let mut stmt = conn.prepare(
        "SELECT path, tag FROM tags WHERE source = 'manual' ORDER BY path, tag",
    )?;
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (path, tag) = row?;
        out.entry(path).or_default().push(tag);
    }
    Ok(out)
}

pub fn tag_counts(conn: &Connection) -> rusqlite::Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare("SELECT tag, count(*) FROM tags GROUP BY tag ORDER BY tag")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

pub fn paths_with_tag(conn: &Connection, tag: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT path FROM tags WHERE tag = ?1 ORDER BY path")?;
    let rows = stmt.query_map(params![tag], |r| r.get(0))?;
    rows.collect()
}

pub fn is_favorite(conn: &Connection, path: &str) -> bool {
    conn.query_row("SELECT 1 FROM favorites WHERE path = ?1", params![path], |_| Ok(()))
        .optional()
        .ok()
        .flatten()
        .is_some()
}

pub fn toggle_favorite(conn: &Connection, path: &str) -> rusqlite::Result<bool> {
    if is_favorite(conn, path) {
        conn.execute("DELETE FROM favorites WHERE path = ?1", params![path])?;
        Ok(false)
    } else {
        conn.execute(
            "INSERT INTO favorites(path, added) VALUES (?1, ?2)",
            params![path, now()],
        )?;
        Ok(true)
    }
}

pub fn favorites(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT path FROM favorites ORDER BY added DESC")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    rows.collect()
}

/// All favorites as `path -> added_timestamp` sorted by path (for `meta.json` mirroring).
pub fn all_favorites(conn: &Connection) -> rusqlite::Result<BTreeMap<String, i64>> {
    let mut stmt = conn.prepare("SELECT path, added FROM favorites ORDER BY path")?;
    let mut out = BTreeMap::new();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (path, added) = row?;
        out.insert(path, added);
    }
    Ok(out)
}

pub fn touch_recent(conn: &Connection, path: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO recent(path, opened) VALUES (?1, ?2)
         ON CONFLICT(path) DO UPDATE SET opened = excluded.opened",
        params![path, now()],
    )?;
    conn.execute(
        "DELETE FROM recent WHERE path NOT IN (SELECT path FROM recent ORDER BY opened DESC LIMIT 30)",
        [],
    )?;
    Ok(())
}

pub fn recent(conn: &Connection) -> rusqlite::Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare("SELECT path, opened FROM recent ORDER BY opened DESC LIMIT 30")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

// ---------------------------------------------------------------- links

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LinkRow {
    pub src_path: String,
    pub dst_path: Option<String>,
    pub raw_target: String,
    pub fragment: Option<String>,
    /// 'wikilink' | 'embed' | 'tex_cite' | 'tex_input'
    pub kind: String,
}

pub fn replace_links(conn: &Connection, src_path: &str, links: &[LinkRow]) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM links WHERE src_path = ?1", params![src_path])?;
    let mut stmt = conn.prepare(
        "INSERT INTO links(src_path, dst_path, raw_target, fragment, kind)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for l in links {
        stmt.execute(params![src_path, l.dst_path, l.raw_target, l.fragment, l.kind])?;
    }
    Ok(())
}

#[allow(dead_code)] // Used by unit tests and upcoming Phase 2-4 backlink commands.
pub fn get_outgoing_links(conn: &Connection, src_path: &str) -> rusqlite::Result<Vec<LinkRow>> {
    let mut stmt = conn.prepare(
        "SELECT src_path, dst_path, raw_target, fragment, kind
         FROM links WHERE src_path = ?1 ORDER BY rowid",
    )?;
    let rows = stmt.query_map(params![src_path], |r| {
        Ok(LinkRow {
            src_path: r.get(0)?,
            dst_path: r.get(1)?,
            raw_target: r.get(2)?,
            fragment: r.get(3)?,
            kind: r.get(4)?,
        })
    })?;
    rows.collect()
}

#[allow(dead_code)] // Used by unit tests and upcoming Phase 2-4 backlink commands.
pub fn get_backlinks(conn: &Connection, dst_path: &str) -> rusqlite::Result<Vec<LinkRow>> {
    let mut stmt = conn.prepare(
        "SELECT src_path, dst_path, raw_target, fragment, kind
         FROM links WHERE dst_path = ?1 ORDER BY src_path",
    )?;
    let rows = stmt.query_map(params![dst_path], |r| {
        Ok(LinkRow {
            src_path: r.get(0)?,
            dst_path: r.get(1)?,
            raw_target: r.get(2)?,
            fragment: r.get(3)?,
            kind: r.get(4)?,
        })
    })?;
    rows.collect()
}

/// Read all resolvable links (`rowid, src_path, raw_target, kind, dst_path`).
pub fn all_resolvable_links(conn: &Connection) -> rusqlite::Result<Vec<(i64, String, String, String, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT rowid, src_path, raw_target, kind, dst_path
         FROM links WHERE kind IN ('wikilink', 'embed', 'tex_input')",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })?;
    rows.collect()
}

pub fn update_link_destinations(
    conn: &mut Connection,
    updates: &[(i64, Option<String>)],
) -> rusqlite::Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare("UPDATE links SET dst_path = ?2 WHERE rowid = ?1")?;
        for (rowid, dst) in updates {
            stmt.execute(params![rowid, dst])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn is_preferred_link_ext(ext: &str) -> bool {
    matches!(
        ext,
        "md" | "pdf" | "tex" | "xlsx" | "xlsm" | "ods" | "csv" | "html" | "htm" | "docx" | "pptx"
    )
}

/// Return indexed files matching `query` for `[[wikilink]]` autocomplete.
/// Prioritizes common note/document extensions and ranks exact > prefix > name substring > path/title substring.
pub fn list_link_targets(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> rusqlite::Result<Vec<LinkTarget>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let q = query.trim().to_lowercase();
    let mut stmt = conn.prepare(
        "SELECT f.path, p.value
         FROM files f
         LEFT JOIN note_props p ON p.path = f.path AND lower(p.key) = 'title'
         ORDER BY f.path",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;

    let mut ranked: Vec<((u8, u8, usize, String), LinkTarget)> = Vec::new();
    for row in rows {
        let (path, prop_title) = row?;
        let name = file_name_of(&path).to_string();
        let p = Path::new(&path);
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.clone());
        let title = prop_title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| stem.clone());

        let name_l = name.to_lowercase();
        let stem_l = stem.to_lowercase();
        let path_l = path.to_lowercase();
        let title_l = title.to_lowercase();

        let match_rank: u8 = if q.is_empty() {
            0
        } else if name_l == q || stem_l == q || title_l == q {
            0
        } else if name_l.starts_with(&q) || stem_l.starts_with(&q) || title_l.starts_with(&q) {
            1
        } else if name_l.contains(&q) || stem_l.contains(&q) {
            2
        } else if path_l.contains(&q) || title_l.contains(&q) {
            3
        } else {
            continue;
        };

        let ext_rank = if is_preferred_link_ext(&ext) { 0u8 } else { 1u8 };
        let kind = crate::library::kind_of(p).to_string();
        let key = (match_rank, ext_rank, name.chars().count(), path_l);
        ranked.push((
            key,
            LinkTarget {
                path,
                name,
                title,
                ext,
                kind,
            },
        ));
    }

    ranked.sort_by(|a, b| a.0.cmp(&b.0));
    ranked.truncate(limit);
    Ok(ranked.into_iter().map(|(_, t)| t).collect())
}

// ---------------------------------------------------------------- note_props

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PropRow {
    pub key: String,
    pub value: String,
    /// 'string' | 'number' | 'bool' | 'list' | 'date' | 'null' | 'object'
    pub value_type: String,
}

pub fn replace_note_props(conn: &Connection, path: &str, props: &[PropRow]) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM note_props WHERE path = ?1", params![path])?;
    let mut stmt = conn.prepare(
        "INSERT INTO note_props(path, key, value, value_type) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for p in props {
        stmt.execute(params![path, p.key, p.value, p.value_type])?;
    }
    Ok(())
}

#[allow(dead_code)] // Used by unit tests and upcoming Phase 4 property commands.
pub fn upsert_note_prop(
    conn: &Connection,
    path: &str,
    key: &str,
    value: &str,
    value_type: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO note_props(path, key, value, value_type) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(path, key) DO UPDATE SET value = excluded.value, value_type = excluded.value_type",
        params![path, key, value, value_type],
    )?;
    Ok(())
}

#[allow(dead_code)] // Used by unit tests and upcoming Phase 4 property commands.
pub fn get_note_props(conn: &Connection, path: &str) -> rusqlite::Result<Vec<PropRow>> {
    let mut stmt = conn.prepare(
        "SELECT key, value, value_type FROM note_props WHERE path = ?1 ORDER BY key",
    )?;
    let rows = stmt.query_map(params![path], |r| {
        Ok(PropRow {
            key: r.get(0)?,
            value: r.get(1)?,
            value_type: r.get(2)?,
        })
    })?;
    rows.collect()
}

#[allow(dead_code)] // Used by upcoming Phase 4 database/filter commands.
pub fn paths_with_prop(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT path FROM note_props WHERE key = ?1 AND value = ?2 ORDER BY path",
    )?;
    let rows = stmt.query_map(params![key, value], |r| r.get(0))?;
    rows.collect()
}

// ---------------------------------------------------------------- pdf_annotations

/// The colour goes into a style attribute, and the database may have come with a shared library.
fn annot_color(r: &rusqlite::Row) -> rusqlite::Result<String> {
    Ok(crate::embeds::sanitize_annot_color(&r.get::<_, String>(6)?))
}

pub fn get_pdf_annotation_by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<PdfAnnotation>> {
    conn.query_row(
        "SELECT id, path, page, rect_json, quote, comment, color, updated
         FROM pdf_annotations WHERE id = ?1",
        params![id],
        |r| {
            Ok(PdfAnnotation {
                id: r.get(0)?,
                path: r.get(1)?,
                page: r.get(2)?,
                rect_json: r.get(3)?,
                quote: r.get(4)?,
                comment: r.get(5)?,
                color: annot_color(r)?,
                updated: r.get(7)?,
            })
        },
    )
    .optional()
}

pub fn get_pdf_annotations(conn: &Connection, path: &str) -> rusqlite::Result<Vec<PdfAnnotation>> {
    let mut stmt = conn.prepare(
        "SELECT id, path, page, rect_json, quote, comment, color, updated
         FROM pdf_annotations WHERE path = ?1 ORDER BY page, id",
    )?;
    let rows = stmt.query_map(params![path], |r| {
        Ok(PdfAnnotation {
            id: r.get(0)?,
            path: r.get(1)?,
            page: r.get(2)?,
            rect_json: r.get(3)?,
            quote: r.get(4)?,
            comment: r.get(5)?,
            color: annot_color(r)?,
            updated: r.get(7)?,
        })
    })?;
    rows.collect()
}

pub fn upsert_pdf_annotation(conn: &Connection, ann: &PdfAnnotation) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO pdf_annotations(id, path, page, rect_json, quote, comment, color, updated)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
             path = excluded.path,
             page = excluded.page,
             rect_json = excluded.rect_json,
             quote = excluded.quote,
             comment = excluded.comment,
             color = excluded.color,
             updated = excluded.updated",
        params![
            ann.id,
            ann.path,
            ann.page,
            ann.rect_json,
            ann.quote,
            ann.comment,
            ann.color,
            ann.updated
        ],
    )?;
    Ok(())
}

pub fn delete_pdf_annotation(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM pdf_annotations WHERE id = ?1", params![id])?;
    Ok(())
}

pub fn replace_pdf_annotations(
    conn: &mut Connection,
    path: &str,
    anns: &[PdfAnnotation],
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM pdf_annotations WHERE path = ?1", params![path])?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO pdf_annotations(id, path, page, rect_json, quote, comment, color, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for ann in anns {
            stmt.execute(params![
                ann.id,
                path,
                ann.page,
                ann.rect_json,
                ann.quote,
                ann.comment,
                ann.color,
                ann.updated
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------- file_meta

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FileMeta {
    pub path: String,
    pub ext: String,
    pub page_count: Option<i64>,
    /// JSON array of sheet names for spreadsheet files.
    pub sheet_names: Option<String>,
    pub slide_count: Option<i64>,
}

pub fn has_file_meta(conn: &Connection, path: &str) -> bool {
    conn.query_row("SELECT 1 FROM file_meta WHERE path = ?1", params![path], |_| Ok(()))
        .optional()
        .ok()
        .flatten()
        .is_some()
}

pub fn upsert_file_meta(conn: &Connection, meta: &FileMeta) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO file_meta(path, ext, page_count, sheet_names, slide_count)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(path) DO UPDATE SET
             ext = excluded.ext,
             page_count = excluded.page_count,
             sheet_names = excluded.sheet_names,
             slide_count = excluded.slide_count",
        params![
            meta.path,
            meta.ext,
            meta.page_count,
            meta.sheet_names,
            meta.slide_count
        ],
    )?;
    Ok(())
}

#[allow(dead_code)] // Used by unit tests and upcoming file info/property commands.
pub fn get_file_meta(conn: &Connection, path: &str) -> rusqlite::Result<Option<FileMeta>> {
    conn.query_row(
        "SELECT path, ext, page_count, sheet_names, slide_count FROM file_meta WHERE path = ?1",
        params![path],
        |r| {
            Ok(FileMeta {
                path: r.get(0)?,
                ext: r.get(1)?,
                page_count: r.get(2)?,
                sheet_names: r.get(3)?,
                slide_count: r.get(4)?,
            })
        },
    )
    .optional()
}

// ---------------------------------------------------------------- sidecar restore helpers

pub fn is_meta_empty(conn: &Connection) -> bool {
    let count = |sql: &str| -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0)
    };
    count("SELECT count(*) FROM tags WHERE source = 'manual'") == 0
        && count("SELECT count(*) FROM favorites") == 0
        && count("SELECT count(*) FROM file_notes") == 0
        && count("SELECT count(*) FROM pdf_annotations") == 0
}

pub fn restore_manual_tags(
    conn: &mut Connection,
    tags_by_path: &BTreeMap<String, Vec<String>>,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    for (path, tags) in tags_by_path {
        for t in tags {
            let t = t.trim().trim_start_matches('#').to_lowercase();
            if !t.is_empty() {
                tx.execute(
                    "INSERT OR REPLACE INTO tags(path, tag, source) VALUES (?1, ?2, 'manual')",
                    params![path, t],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn restore_favorites(
    conn: &mut Connection,
    favs: &BTreeMap<String, i64>,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    for (path, added) in favs {
        tx.execute(
            "INSERT OR REPLACE INTO favorites(path, added) VALUES (?1, ?2)",
            params![path, added],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn restore_file_note(conn: &mut Connection, path: &str, body: &str) -> rusqlite::Result<()> {
    save_file_note(conn, path, body)?;
    Ok(())
}

/// Non-markdown custom properties stored in `meta.json` (ready for Phase 4).
pub fn all_non_md_props(
    conn: &Connection,
) -> rusqlite::Result<BTreeMap<String, BTreeMap<String, PropRow>>> {
    let mut stmt = conn.prepare(
        "SELECT path, key, value, value_type FROM note_props
         WHERE lower(path) NOT LIKE '%.md'
           AND lower(path) NOT LIKE '%.markdown'
           AND lower(path) NOT LIKE '%.mdown'
           AND lower(path) NOT LIKE '%.mkd'
         ORDER BY path, key",
    )?;
    let mut out: BTreeMap<String, BTreeMap<String, PropRow>> = BTreeMap::new();
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            PropRow {
                key: r.get(1)?,
                value: r.get(2)?,
                value_type: r.get(3)?,
            },
        ))
    })?;
    for row in rows {
        let (path, prop) = row?;
        out.entry(path).or_default().insert(prop.key.clone(), prop);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        conn
    }

    #[test]
    fn annotation_colours_are_only_colours() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        let add = |id: &str, color: &str| {
            let ann = PdfAnnotation { id: id.into(), path: "a.pdf".into(), page: 1, rect_json: "[]".into(), quote: String::new(), comment: String::new(), color: color.into(), updated: 0 };
            upsert_pdf_annotation(&conn, &ann).unwrap();
        };
        add("1", "green");
        add("2", "red;position:fixed;inset:0");
        let got: Vec<String> = get_pdf_annotations(&conn, "a.pdf").unwrap().into_iter().map(|a| a.color).collect();
        assert_eq!(got, ["green", "yellow"]);
        assert_eq!(get_pdf_annotation_by_id(&conn, "2").unwrap().unwrap().color, "yellow");
    }

    #[test]
    fn rename_preserves_file_id_and_updates_all_tables() {
        let mut conn = mem_db();
        upsert_file(&conn, "dir/Alpha.md", 10, 20, "Alpha.md", "hello quantum world").unwrap();
        let orig_id: i64 = conn
            .query_row("SELECT id FROM files WHERE path = 'dir/Alpha.md'", [], |r| r.get(0))
            .unwrap();
        set_tags(&conn, "dir/Alpha.md", &["work".into(), "physics".into()]).unwrap();
        assert!(toggle_favorite(&conn, "dir/Alpha.md").unwrap());
        touch_recent(&conn, "dir/Alpha.md").unwrap();
        assert!(save_file_note(&mut conn, "dir/Alpha.md", "companion remark zeppelin").unwrap());

        rename_path(&mut conn, "dir/Alpha.md", "dir/Beta.md").unwrap();

        let new_id: i64 = conn
            .query_row("SELECT id FROM files WHERE path = 'dir/Beta.md'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(orig_id, new_id);

        let fts_name: String = conn
            .query_row("SELECT name FROM fts WHERE rowid = ?1", params![new_id], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_name, "Beta.md");
        assert_eq!(get_tags(&conn, "dir/Beta.md").unwrap(), vec!["physics", "work"]);
        assert!(is_favorite(&conn, "dir/Beta.md"));
        assert!(!is_favorite(&conn, "dir/Alpha.md"));
        assert_eq!(recent(&conn).unwrap()[0].0, "dir/Beta.md");
        assert_eq!(get_file_note(&conn, "dir/Beta.md").unwrap(), "companion remark zeppelin");
        assert!(has_file_note(&conn, "dir/Beta.md"));
        assert!(!has_file_note(&conn, "dir/Alpha.md"));

        // Both file name and companion note should be searchable under the new path.
        let name_hits = search(&conn, 1, "Beta", 10).unwrap();
        assert!(name_hits.iter().any(|h| h.path == "dir/Beta.md" && h.source == "file"));
        let note_hits = search(&conn, 1, "zeppelin", 10).unwrap();
        assert!(note_hits.iter().any(|h| h.path == "dir/Beta.md" && h.source == "note"));
    }

    #[test]
    fn rename_case_only_preserves_data_and_id() {
        let mut conn = mem_db();
        upsert_file(&conn, "Notes/ReadMe.md", 1, 2, "ReadMe.md", "case test body").unwrap();
        let orig_id: i64 = conn
            .query_row("SELECT id FROM files WHERE path = 'Notes/ReadMe.md'", [], |r| r.get(0))
            .unwrap();
        save_file_note(&mut conn, "Notes/ReadMe.md", "secret note marker").unwrap();
        toggle_favorite(&conn, "Notes/ReadMe.md").unwrap();

        rename_path(&mut conn, "Notes/ReadMe.md", "Notes/readme.md").unwrap();

        let new_id: i64 = conn
            .query_row("SELECT id FROM files WHERE path = 'Notes/readme.md'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(orig_id, new_id);
        let fts_name: String = conn
            .query_row("SELECT name FROM fts WHERE rowid = ?1", params![new_id], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_name, "readme.md");
        assert!(is_favorite(&conn, "Notes/readme.md"));
        assert_eq!(get_file_note(&conn, "Notes/readme.md").unwrap(), "secret note marker");
    }

    #[test]
    fn rename_folder_case_only_and_prefix_safety() {
        let mut conn = mem_db();
        upsert_file(&conn, "Docs/a.md", 1, 2, "a.md", "alpha").unwrap();
        upsert_file(&conn, "Docs2/b.md", 1, 2, "b.md", "beta").unwrap();
        save_file_note(&mut conn, "Docs/a.md", "note on a").unwrap();
        save_file_note(&mut conn, "Docs2/b.md", "note on b").unwrap();

        rename_path(&mut conn, "Docs", "docs").unwrap();

        let paths = all_indexed_paths(&conn).unwrap();
        assert!(paths.contains(&"docs/a.md".to_string()));
        assert!(paths.contains(&"Docs2/b.md".to_string()));
        assert_eq!(get_file_note(&conn, "docs/a.md").unwrap(), "note on a");
        assert_eq!(get_file_note(&conn, "Docs2/b.md").unwrap(), "note on b");
    }

    #[test]
    fn file_notes_crud_fts_and_remove_meta() {
        let mut conn = mem_db();
        assert!(!has_file_note(&conn, "paper.pdf"));
        assert_eq!(get_file_note(&conn, "paper.pdf").unwrap(), "");

        assert!(save_file_note(&mut conn, "paper.pdf", "Key insight: eigenvalues <lambda>").unwrap());
        assert!(has_file_note(&conn, "paper.pdf"));
        assert_eq!(get_file_note(&conn, "paper.pdf").unwrap(), "Key insight: eigenvalues <lambda>");

        let hits = search(&conn, 7, "eigenvalues", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].root, 7);
        assert_eq!(hits[0].path, "paper.pdf");
        assert_eq!(hits[0].source, "note");
        assert!(hits[0].snippet.contains("<mark>eigenvalues</mark>"));
        assert!(hits[0].snippet.contains("&lt;lambda&gt;"));

        // Updating replaces old FTS entry.
        assert!(save_file_note(&mut conn, "paper.pdf", "Updated eigenvector note").unwrap());
        assert!(search(&conn, 7, "eigenvalues", 10).unwrap().is_empty());
        assert_eq!(search(&conn, 7, "eigenvector", 10).unwrap().len(), 1);

        // remove_meta cleans up note + FTS entry.
        remove_meta(&conn, "paper.pdf").unwrap();
        assert!(!has_file_note(&conn, "paper.pdf"));
        assert!(search(&conn, 7, "eigenvector", 10).unwrap().is_empty());

        // Whitespace-only save deletes existing note.
        assert!(save_file_note(&mut conn, "doc.md", "temporary").unwrap());
        assert!(!save_file_note(&mut conn, "doc.md", "   \n  ").unwrap());
        assert!(!has_file_note(&conn, "doc.md"));
        assert!(search(&conn, 1, "temporary", 10).unwrap().is_empty());
    }

    #[test]
    fn rename_updates_extended_tables_prefixes_and_clears_stale_dest_tags() {
        let mut conn = mem_db();
        upsert_file(&conn, "Docs/a.md", 1, 2, "a.md", "alpha").unwrap();
        upsert_file(&conn, "Docs/sub/paper.pdf", 1, 2, "paper.pdf", "pdf").unwrap();
        upsert_file(&conn, "Docs2/keep.md", 1, 2, "keep.md", "keep").unwrap();

        set_tags(&conn, "Docs/a.md", &["source-tag".into()]).unwrap();
        // Stale manual tag left at destination path after an external delete.
        set_tags(&conn, "Moved/a.md", &["stale-dest-tag".into()]).unwrap();

        replace_links(
            &conn,
            "Docs/a.md",
            &[LinkRow {
                src_path: "Docs/a.md".into(),
                dst_path: Some("Docs/sub/paper.pdf".into()),
                raw_target: "sub/paper.pdf".into(),
                fragment: None,
                kind: "wikilink".into(),
            }],
        )
        .unwrap();
        replace_links(
            &conn,
            "Docs2/keep.md",
            &[LinkRow {
                src_path: "Docs2/keep.md".into(),
                dst_path: Some("Docs/a.md".into()),
                raw_target: "a".into(),
                fragment: None,
                kind: "wikilink".into(),
            }],
        )
        .unwrap();
        replace_note_props(
            &conn,
            "Docs/a.md",
            &[PropRow {
                key: "status".into(),
                value: "active".into(),
                value_type: "string".into(),
            }],
        )
        .unwrap();
        upsert_pdf_annotation(
            &conn,
            &PdfAnnotation {
                id: "ann-rename".into(),
                path: "Docs/sub/paper.pdf".into(),
                page: 2,
                rect_json: "[]".into(),
                quote: "q".into(),
                comment: "c".into(),
                color: "yellow".into(),
                updated: 100,
            },
        )
        .unwrap();
        upsert_file_meta(
            &conn,
            &FileMeta {
                path: "Docs/sub/paper.pdf".into(),
                ext: "pdf".into(),
                page_count: Some(5),
                sheet_names: None,
                slide_count: None,
            },
        )
        .unwrap();

        rename_path(&mut conn, "Docs", "Moved").unwrap();

        assert_eq!(get_tags(&conn, "Moved/a.md").unwrap(), vec!["source-tag"]);
        let out = get_outgoing_links(&conn, "Moved/a.md").unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].dst_path.as_deref(), Some("Moved/sub/paper.pdf"));
        let keep_out = get_outgoing_links(&conn, "Docs2/keep.md").unwrap();
        assert_eq!(keep_out[0].dst_path.as_deref(), Some("Moved/a.md"));
        assert_eq!(get_note_props(&conn, "Moved/a.md").unwrap()[0].value, "active");
        assert_eq!(get_pdf_annotations(&conn, "Moved/sub/paper.pdf").unwrap().len(), 1);
        assert_eq!(
            get_file_meta(&conn, "Moved/sub/paper.pdf").unwrap().unwrap().page_count,
            Some(5)
        );
        assert!(get_outgoing_links(&conn, "Docs/a.md").unwrap().is_empty());
        assert!(get_file_meta(&conn, "Docs/sub/paper.pdf").unwrap().is_none());
    }

    #[test]
    fn init_schema_migrates_legacy_tags_table_to_manual_source() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE tags(path TEXT NOT NULL, tag TEXT NOT NULL, PRIMARY KEY(path, tag));
             INSERT INTO tags(path, tag) VALUES ('old.md', 'legacy');",
        )
        .unwrap();

        init_schema(&conn).unwrap();

        let manual = all_manual_tags(&conn).unwrap();
        assert_eq!(manual.get("old.md"), Some(&vec!["legacy".to_string()]));
        assert_eq!(get_tags(&conn, "old.md").unwrap(), vec!["legacy"]);
    }

    #[test]
    fn remove_index_cleans_indexed_tables_and_preserves_manual_tags() {
        let conn = mem_db();
        upsert_file(&conn, "a.md", 1, 2, "a.md", "alpha").unwrap();
        upsert_file(&conn, "b.md", 1, 2, "b.md", "beta").unwrap();
        set_tags(&conn, "a.md", &["manual-tag".into()]).unwrap();
        set_inline_tags(&conn, "a.md", &["inline-tag".into()]).unwrap();
        replace_links(
            &conn,
            "a.md",
            &[LinkRow {
                src_path: "a.md".into(),
                dst_path: Some("b.md".into()),
                raw_target: "b".into(),
                fragment: None,
                kind: "wikilink".into(),
            }],
        )
        .unwrap();
        replace_links(
            &conn,
            "b.md",
            &[LinkRow {
                src_path: "b.md".into(),
                dst_path: Some("a.md".into()),
                raw_target: "a".into(),
                fragment: None,
                kind: "wikilink".into(),
            }],
        )
        .unwrap();
        upsert_note_prop(&conn, "a.md", "k", "v", "string").unwrap();
        upsert_file_meta(
            &conn,
            &FileMeta {
                path: "a.md".into(),
                ext: "md".into(),
                page_count: None,
                sheet_names: None,
                slide_count: None,
            },
        )
        .unwrap();

        remove_index(&conn, "a.md").unwrap();

        assert!(get_outgoing_links(&conn, "a.md").unwrap().is_empty());
        assert_eq!(get_outgoing_links(&conn, "b.md").unwrap()[0].dst_path, None);
        assert!(get_note_props(&conn, "a.md").unwrap().is_empty());
        assert!(get_file_meta(&conn, "a.md").unwrap().is_none());
        assert_eq!(get_tags(&conn, "a.md").unwrap(), vec!["manual-tag"]);
    }

    #[test]
    fn list_link_targets_ranks_prioritizes_and_limits() {
        let conn = mem_db();
        upsert_file(&conn, "docs/alpha.md", 1, 1, "alpha.md", "").unwrap();
        upsert_file(&conn, "docs/alpha-guide.pdf", 1, 1, "alpha-guide.pdf", "").unwrap();
        upsert_file(&conn, "misc/alpha.bin", 1, 1, "alpha.bin", "").unwrap();
        upsert_file(&conn, "sub/my-alpha.tex", 1, 1, "my-alpha.tex", "").unwrap();
        upsert_file(&conn, "alpha-dir/notes.md", 1, 1, "notes.md", "").unwrap();
        upsert_file(&conn, "sheets/budget.xlsx", 1, 1, "budget.xlsx", "").unwrap();
        upsert_file(&conn, "slides/kickoff.pptx", 1, 1, "kickoff.pptx", "").unwrap();
        upsert_file(&conn, "other/readme.txt", 1, 1, "readme.txt", "").unwrap();
        upsert_note_prop(&conn, "alpha-dir/notes.md", "title", "Custom Alpha Title", "string").unwrap();

        // Empty query puts preferred extensions ahead of non-preferred (.bin, .txt).
        let all = list_link_targets(&conn, "", 50).unwrap();
        assert_eq!(all.len(), 8);
        assert!(is_preferred_link_ext(&all[0].ext));
        assert!(!is_preferred_link_ext(&all.last().unwrap().ext));

        // Exact > prefix > name substring > path/title substring, preferred ext beats other ext on ties.
        let hits = list_link_targets(&conn, "alpha", 50).unwrap();
        let paths: Vec<&str> = hits.iter().map(|t| t.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "docs/alpha.md",
                "misc/alpha.bin",
                "docs/alpha-guide.pdf",
                "sub/my-alpha.tex",
                "alpha-dir/notes.md",
            ]
        );
        assert_eq!(hits[4].title, "Custom Alpha Title");
        assert_eq!(hits[0].kind, "markdown");
        assert_eq!(hits[2].kind, "pdf");

        // Extension/path matching works.
        let sheet_hits = list_link_targets(&conn, ".xlsx", 50).unwrap();
        assert_eq!(sheet_hits.len(), 1);
        assert_eq!(sheet_hits[0].path, "sheets/budget.xlsx");

        // Limit is respected.
        let limited = list_link_targets(&conn, "", 2).unwrap();
        assert_eq!(limited.len(), 2);
        assert!(list_link_targets(&conn, "", 0).unwrap().is_empty());
    }

    #[test]
    fn faceted_search_supports_ext_tag_folder_prop_in_note_and_annotations() {
        let mut conn = mem_db();
        upsert_file(&conn, "papers/quantum.pdf", 1, 10, "quantum.pdf", "eigenvalues in hilbert space").unwrap();
        upsert_file(&conn, "notes/quantum.md", 1, 10, "quantum.md", "eigenvalues overview").unwrap();
        upsert_file(&conn, "papers/ml.md", 1, 10, "ml.md", "transformers attention").unwrap();
        upsert_file(&conn, "papers/old.pdf", 1, 10, "old.pdf", "legacy matrix").unwrap();

        set_tags(&conn, "papers/quantum.pdf", &["physics".into()]).unwrap();
        set_tags(&conn, "notes/quantum.md", &["physics".into()]).unwrap();
        set_tags(&conn, "papers/ml.md", &["ml".into()]).unwrap();

        upsert_note_prop(&conn, "papers/quantum.pdf", "status", "reading", "string").unwrap();
        upsert_note_prop(&conn, "papers/ml.md", "status", "todo", "string").unwrap();

        save_file_note(&mut conn, "papers/quantum.pdf", "Companion remark about spectrum").unwrap();
        upsert_pdf_annotation(
            &conn,
            &PdfAnnotation {
                id: "ann-s1".into(),
                path: "papers/quantum.pdf".into(),
                page: 7,
                rect_json: "[]".into(),
                quote: "spectral theorem".into(),
                comment: "Check spectrum proof".into(),
                color: "yellow".into(),
                updated: 100,
            },
        )
        .unwrap();

        // Facet-only: ext:pdf
        let pdfs = search(&conn, 1, "ext:pdf", 20).unwrap();
        assert_eq!(pdfs.len(), 2);
        assert!(pdfs.iter().all(|h| h.path.ends_with(".pdf")));

        // Facet-only: tag:physics + folder:papers
        let tf = search(&conn, 1, "tag:physics folder:papers/", 20).unwrap();
        assert_eq!(tf.len(), 1);
        assert_eq!(tf[0].path, "papers/quantum.pdf");

        // Facet-only: prop:status=todo
        let prop_hits = search(&conn, 1, "prop:status=todo", 20).unwrap();
        assert_eq!(prop_hits.len(), 1);
        assert_eq!(prop_hits[0].path, "papers/ml.md");

        // Combined facet + FTS text
        let combo = search(&conn, 1, "ext:md eigenvalues", 20).unwrap();
        assert_eq!(combo.len(), 1);
        assert_eq!(combo[0].path, "notes/quantum.md");
        assert_eq!(combo[0].match_kind, "file");

        // in:note searches BOTH companion notes AND PDF annotations (with page jump)
        let in_note = search(&conn, 1, "in:note spectrum", 20).unwrap();
        assert!(in_note.iter().any(|h| h.path == "papers/quantum.pdf" && h.match_kind == "note"));
        assert!(in_note.iter().any(|h| {
            h.path == "papers/quantum.pdf" && h.match_kind == "annotation" && h.page == Some(7)
        }));

        // Facet-only in:note
        let all_notes = search(&conn, 1, "in:note ext:pdf", 20).unwrap();
        assert_eq!(all_notes.len(), 2); // 1 companion note + 1 annotation
        assert!(all_notes.iter().any(|h| h.match_kind == "annotation" && h.page == Some(7)));

        // Multi-term highlighting must never match inside injected <mark> tags or corrupt HTML.
        let snip = highlight_terms(
            "Spectral theorem <mark> & proof",
            &["theorem".into(), "mark".into(), "a".into()],
        );
        assert_eq!(
            snip,
            "Spectr<mark>a</mark>l <mark>theorem</mark> &lt;<mark>mark</mark>&gt; &amp; proof"
        );
    }

    #[test]
    fn markdown_snippets_are_readable() {
        let full = "---\nstatus: todo\npriority: 2\ntags: [work]\n---\n# \u{1}Grant\u{2} proposal\n\nSee [[Welcome|the start]] and **bold** `code`.\n- [ ] First\n- [x] Second";
        assert_eq!(plain_markdown(full), "\u{1}Grant\u{2} proposal \u{b7} See the start and bold code. First Second");
        // Cut off inside the front matter.
        assert_eq!(plain_markdown("…do\npriority: 2\n---\n# Plan\nText \u{1}here\u{2}…"), "Plan \u{b7} Text \u{1}here\u{2}…");
        // A match in the front matter keeps it, as pairs.
        assert_eq!(plain_markdown("---\nstatus: \u{1}todo\u{2}\nowner: me\n---\nBody"), "status: \u{1}todo\u{2} \u{b7} owner: me Body");
        // Ordinary text keeps its rules, stars, dollars and underscores.
        assert_eq!(plain_markdown("Alpha beta\n---\nsnake_case 2 * 3 and $x_1$ [see](a.md)"), "Alpha beta snake_case 2 * 3 and $x_1$ see");
        assert_eq!(snippet_html("a <b>\n\u{1}c\u{2}", false), "a &lt;b&gt; <mark>c</mark>");
    }
}
