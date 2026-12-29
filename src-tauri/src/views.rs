//! Folder-as-a-Database queries and lossless property updates (YAML frontmatter for `.md`,
//! `meta.json` mirrored custom properties for non-`.md` files).

use crate::history::Keeper;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use notedeck_types::{FolderViewResult, FolderViewRow, RelationLink, RelationNote};
use rusqlite::{params, Connection};

use crate::db;
use crate::fsutil;
use crate::indexer;
use crate::library;
use crate::links;
use crate::meta_sync;
use crate::state::safe_join;


fn ext_lower(path: &str) -> String {
    Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn stem_of(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name)
}

fn file_name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn cmp_opt_str_or_num(a: Option<&str>, b: Option<&str>, desc: bool) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater, // missing values always sort last
        (Some(_), None) => Ordering::Less,
        (Some(sa), Some(sb)) => {
            let ord = match (sa.parse::<f64>(), sb.parse::<f64>()) {
                (Ok(na), Ok(nb)) => na.partial_cmp(&nb).unwrap_or(Ordering::Equal),
                _ => sa.to_lowercase().cmp(&sb.to_lowercase()),
            };
            if desc { ord.reverse() } else { ord }
        }
    }
}

/// Query SQLite for all indexed files inside `folder_path` with metadata, tags, favorites,
/// companion-note flags, and YAML/custom properties.
pub fn query_folder_view(
    conn: &Connection,
    folder_path: &str,
    include_subfolders: bool,
    filter_ext: Option<&str>,
    filter_tag: Option<&str>,
    sort_by: Option<&str>,
    sort_dir: Option<&str>,
) -> Result<FolderViewResult, String> {
    let folder = folder_path.trim_matches('/').to_string();
    let files: Vec<(String, i64, i64)> = if folder.is_empty() {
        let sql = if include_subfolders {
            "SELECT path, mtime, size FROM files ORDER BY path"
        } else {
            "SELECT path, mtime, size FROM files WHERE instr(path, '/') = 0 ORDER BY path"
        };
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?
    } else {
        let prefix = format!("{folder}/");
        let prefix_len = folder.chars().count() as i64 + 1;
        let sql = if include_subfolders {
            "SELECT path, mtime, size FROM files
             WHERE substr(path, 1, ?1) = ?2
             ORDER BY path"
        } else {
            "SELECT path, mtime, size FROM files
             WHERE substr(path, 1, ?1) = ?2
               AND instr(substr(path, ?1 + 1), '/') = 0
             ORDER BY path"
        };
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![prefix_len, prefix], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?
    };

    if files.is_empty() {
        return Ok(FolderViewResult {
            folder,
            rows: Vec::new(),
            prop_keys: Vec::new(),
            all_tags: Vec::new(),
            all_exts: Vec::new(),
        });
    }

    let path_set: HashSet<String> = files.iter().map(|(p, _, _)| p.clone()).collect();

    // Load favorites and companion notes flags.
    let mut favs: HashSet<String> = HashSet::new();
    if let Ok(mut stmt) = conn.prepare("SELECT path FROM favorites") {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            for p in rows.flatten() {
                if path_set.contains(&p) {
                    favs.insert(p);
                }
            }
        }
    }
    let mut has_notes: HashSet<String> = HashSet::new();
    if let Ok(mut stmt) = conn.prepare("SELECT path FROM file_notes") {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            for p in rows.flatten() {
                if path_set.contains(&p) {
                    has_notes.insert(p);
                }
            }
        }
    }

    // Load tags per path.
    let mut tags_map: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT path, tag FROM tags ORDER BY tag") {
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (p, t) in rows.flatten() {
                if path_set.contains(&p) {
                    tags_map.entry(p).or_default().push(t);
                }
            }
        }
    }

    // Load note_props per path.
    let mut props_map: HashMap<String, BTreeMap<String, String>> = HashMap::new();
    let mut prop_types_map: HashMap<String, BTreeMap<String, String>> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT path, key, value, value_type FROM note_props ORDER BY key") {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        }) {
            for (p, k, v, vt) in rows.flatten() {
                if path_set.contains(&p) {
                    props_map.entry(p.clone()).or_default().insert(k.clone(), v);
                    prop_types_map.entry(p).or_default().insert(k, vt);
                }
            }
        }
    }

    // Load file_meta per path.
    let mut meta_map: HashMap<String, (Option<i64>, Option<Vec<String>>, Option<i64>)> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT path, page_count, sheet_names, slide_count FROM file_meta") {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        }) {
            for (p, pc, sn_json, sc) in rows.flatten() {
                if path_set.contains(&p) {
                    let sn = sn_json.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok());
                    meta_map.insert(p, (pc, sn, sc));
                }
            }
        }
    }

    let mut all_exts_set: BTreeSet<String> = BTreeSet::new();
    let mut all_tags_set: BTreeSet<String> = BTreeSet::new();
    let mut prop_keys_set: BTreeSet<String> = BTreeSet::new();

    let ext_filter = filter_ext
        .map(|s| s.trim().trim_start_matches('.').to_lowercase())
        .filter(|s| !s.is_empty());
    let tag_filter = filter_tag
        .map(|s| s.trim().trim_start_matches('#').to_lowercase())
        .filter(|s| !s.is_empty());

    let mut rows = Vec::new();
    for (path, modified, size) in files {
        let name = file_name_of(&path).to_string();
        let ext = ext_lower(&path);
        let kind = library::kind_of(Path::new(&path)).to_string();
        let tags = tags_map.remove(&path).unwrap_or_default();
        let props = props_map.remove(&path).unwrap_or_default();
        let prop_types = prop_types_map.remove(&path).unwrap_or_default();

        if !ext.is_empty() {
            all_exts_set.insert(ext.clone());
        }
        for t in &tags {
            all_tags_set.insert(t.clone());
        }
        for k in props.keys() {
            prop_keys_set.insert(k.clone());
        }

        if let Some(ref ef) = ext_filter {
            if ext != *ef {
                continue;
            }
        }
        if let Some(ref tf) = tag_filter {
            if !tags.iter().any(|t| t == tf) {
                continue;
            }
        }

        let title = props
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case("title") && !v.trim().is_empty())
            .map(|(_, v)| v.trim().to_string())
            .unwrap_or_else(|| stem_of(&path).to_string());
        let (page_count, sheet_names, slide_count) = meta_map.remove(&path).unwrap_or((None, None, None));

        rows.push(FolderViewRow {
            favorite: favs.contains(&path),
            has_note: has_notes.contains(&path),
            path,
            name,
            title,
            ext,
            kind,
            modified,
            size,
            tags,
            props,
            prop_types,
            page_count,
            sheet_names,
            slide_count,
        });
    }

    let desc = sort_dir
        .map(|d| d.eq_ignore_ascii_case("desc"))
        .unwrap_or(false);
    let key = sort_by.unwrap_or("name").trim();

    rows.sort_by(|a, b| {
        let ord = match key {
            "name" | "" => {
                let o = a.name.to_lowercase().cmp(&b.name.to_lowercase());
                if desc { o.reverse() } else { o }
            }
            "title" => {
                let o = a.title.to_lowercase().cmp(&b.title.to_lowercase());
                if desc { o.reverse() } else { o }
            }
            "ext" => {
                let o = a.ext.cmp(&b.ext);
                if desc { o.reverse() } else { o }
            }
            "kind" => {
                let o = a.kind.cmp(&b.kind);
                if desc { o.reverse() } else { o }
            }
            "modified" => {
                let o = a.modified.cmp(&b.modified);
                if desc { o.reverse() } else { o }
            }
            "size" => {
                let o = a.size.cmp(&b.size);
                if desc { o.reverse() } else { o }
            }
            "tags" => {
                let ta = a.tags.first().map(String::as_str);
                let tb = b.tags.first().map(String::as_str);
                cmp_opt_str_or_num(ta, tb, desc)
            }
            prop => {
                let va = a.props.get(prop).map(String::as_str).filter(|s| !s.trim().is_empty());
                let vb = b.props.get(prop).map(String::as_str).filter(|s| !s.trim().is_empty());
                cmp_opt_str_or_num(va, vb, desc)
            }
        };
        ord.then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });

    Ok(FolderViewResult {
        folder,
        rows,
        prop_keys: prop_keys_set.into_iter().collect(),
        all_tags: all_tags_set.into_iter().collect(),
        all_exts: all_exts_set.into_iter().collect(),
    })
}

// ---------------------------------------------------------------- Relations

/// The most links resolved in one call.
const MAX_RELATIONS: usize = 50_000;

/// The files that `[[links]]` in properties point to, with their properties, in the order
/// asked. `None` for a link that leads nowhere.
pub fn resolve_relations(conn: &Connection, asked: &[RelationLink]) -> Result<Vec<Option<RelationNote>>, String> {
    if asked.len() > MAX_RELATIONS {
        return Err("Too many links in this folder to follow".into());
    }
    let pairs: Vec<(&str, &str)> = asked.iter().map(|l| (l.from.as_str(), l.target.as_str())).collect();
    // A file linked from many rows is read once.
    let mut notes: HashMap<String, RelationNote> = HashMap::new();
    links::resolve_links(conn, &pairs)
        .into_iter()
        .map(|found| {
            let Some(found) = found else { return Ok(None) };
            if let Some(note) = notes.get(&found.path) {
                return Ok(Some(note.clone()));
            }
            let mut note = RelationNote { path: found.path.clone(), ..Default::default() };
            for p in db::get_note_props(conn, &found.path).map_err(|e| e.to_string())? {
                note.prop_types.insert(p.key.clone(), p.value_type);
                note.props.insert(p.key, p.value);
            }
            note.title = note
                .props
                .iter()
                .find(|(k, v)| k.eq_ignore_ascii_case("title") && !v.trim().is_empty())
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_else(|| stem_of(&found.path).to_string());
            notes.insert(found.path, note.clone());
            Ok(Some(note))
        })
        .collect()
}

// ---------------------------------------------------------------- Property updates

pub(crate) fn validate_prop_key(key: &str) -> Result<&str, String> {
    let k = key.trim();
    if k.is_empty() {
        return Err("Property key cannot be empty".into());
    }
    if k.len() > 128 {
        return Err("Property key is too long".into());
    }
    if k.starts_with('-') || k.starts_with('#') {
        return Err("Property key cannot start with '-' or '#'".into());
    }
    if k.chars().any(|c| {
        matches!(c, ':' | '\n' | '\r' | '\0' | '"' | '\'' | '{' | '}' | '[' | ']') || c.is_control()
    }) {
        return Err("Property key contains invalid characters".into());
    }
    Ok(k)
}

fn is_plain_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 10 {
        return false;
    }
    let ymd = b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[7] == b'-'
        && b[8..10].iter().all(|c| c.is_ascii_digit());
    if !ymd {
        return false;
    }
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return false;
    }
    if b.len() == 10 {
        return true;
    }
    matches!(b[10], b'T' | b't' | b' ')
        && b.len() >= 16
        && b[11..13].iter().all(|c| c.is_ascii_digit())
        && b[13] == b':'
        && b[14..16].iter().all(|c| c.is_ascii_digit())
}

fn format_yaml_scalar(val: &str) -> String {
    let trimmed = val.trim();
    if matches!(trimmed, "true" | "false" | "null") {
        return trimmed.to_string();
    }
    if trimmed.parse::<i64>().is_ok() || trimmed.parse::<f64>().is_ok() {
        return trimmed.to_string();
    }
    if is_plain_iso_date(trimmed) && !trimmed.contains(':') {
        return trimmed.to_string();
    }
    let needs_quote = val != trimmed
        || trimmed.contains(": ")
        || trimmed.ends_with(':')
        || trimmed.contains(" #")
        || trimmed.starts_with('#')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed
            .chars()
            .next()
            .map(|c| matches!(c, '[' | ']' | '{' | '}' | ',' | '&' | '*' | '?' | '|' | '-' | '<' | '>' | '=' | '!' | '%' | '@' | '`' | '\'' | '"'))
            .unwrap_or(true)
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "yes" | "no" | "on" | "off" | "y" | "n" | "~"
        );
    if needs_quote {
        serde_json::to_string(val).unwrap_or_else(|_| format!("\"{}\"", val.replace('"', "\\\"")))
    } else {
        trimmed.to_string()
    }
}

fn detect_prop_type(val: &str) -> &'static str {
    let t = val.trim();
    if matches!(t, "true" | "false") {
        "bool"
    } else if t.parse::<i64>().is_ok() || t.parse::<f64>().is_ok() {
        "number"
    } else if is_plain_iso_date(t) {
        "date"
    } else if t.starts_with('[') && t.ends_with(']') && serde_json::from_str::<serde_json::Value>(t).is_ok() {
        "list"
    } else {
        "string"
    }
}

fn line_key_matches(line: &str, key: &str) -> bool {
    if line.starts_with(' ') || line.starts_with('\t') || line.starts_with('#') {
        return false;
    }
    let Some(rest) = line.strip_prefix(key) else {
        return false;
    };
    let rest = rest.trim_start_matches([' ', '\t']);
    rest.starts_with(':')
}

/// Update a single top-level key in a Markdown document's YAML frontmatter without modifying
/// the body byte-for-byte. Creates frontmatter if absent; deletes the key (and drops an empty
/// frontmatter block) when `value.trim().is_empty()`.
pub fn edit_markdown_frontmatter(text: &str, key: &str, value: &str) -> String {
    let (bom, content) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let deleting = value.trim().is_empty();

    // Detect existing frontmatter block preserving exact body slice.
    let open_eol = if content.starts_with("---\r\n") {
        Some("\r\n")
    } else if content.starts_with("---\n") {
        Some("\n")
    } else {
        None
    };

    let Some(eol) = open_eol else {
        if deleting {
            return text.to_string();
        }
        let default_eol = if content.contains("\r\n") { "\r\n" } else { "\n" };
        let rendered = format_yaml_scalar(value);
        return format!("{bom}---{default_eol}{key}: {rendered}{default_eol}---{default_eol}{content}");
    };

    let after_open = &content[3 + eol.len()..];
    let mut pos = 0usize;
    let mut close_range: Option<(usize, usize)> = None;
    let mut close_line = "---";
    for chunk in after_open.split_inclusive('\n') {
        let stripped = chunk.trim_end_matches(['\r', '\n']);
        if stripped == "---" || stripped == "..." {
            close_range = Some((pos, pos + chunk.len()));
            close_line = stripped;
            break;
        }
        pos += chunk.len();
    }
    if close_range.is_none() {
        let tail = &after_open[pos..];
        let stripped = tail.trim_end_matches(['\r', '\n']);
        if stripped == "---" || stripped == "..." {
            close_range = Some((pos, after_open.len()));
            close_line = stripped;
        }
    }

    let Some((yaml_end, body_start)) = close_range else {
        // Malformed / unclosed frontmatter: leave untouched rather than corrupting body.
        return text.to_string();
    };

    let yaml_src = &after_open[..yaml_end];
    let close_raw = &after_open[yaml_end..body_start];
    let body = &after_open[body_start..];

    let raw_lines: Vec<&str> = yaml_src.split_inclusive('\n').collect();
    let mut out_lines: Vec<String> = Vec::with_capacity(raw_lines.len() + 1);
    let mut replaced = false;
    let mut i = 0usize;

    while i < raw_lines.len() {
        let chunk = raw_lines[i];
        let (line, line_end) = if let Some(s) = chunk.strip_suffix("\r\n") {
            (s, "\r\n")
        } else if let Some(s) = chunk.strip_suffix('\n') {
            (s, "\n")
        } else {
            (chunk, "")
        };

        if !replaced && line_key_matches(line, key) {
            replaced = true;
            // Skip any indented continuation / YAML list lines belonging to this key, with the
            // empty lines between them. Left behind, they would make the YAML invalid.
            let mut j = i + 1;
            for (k, next) in raw_lines.iter().enumerate().skip(i + 1) {
                let next = next.trim_end_matches(['\r', '\n']);
                if next.starts_with([' ', '\t']) || next == "-" || next.starts_with("- ") || next.starts_with("-\t") {
                    j = k + 1;
                } else if !next.is_empty() {
                    break;
                }
            }
            if !deleting {
                let rendered = format_yaml_scalar(value);
                let end_to_use = if line_end.is_empty() { eol } else { line_end };
                out_lines.push(format!("{key}: {rendered}{end_to_use}"));
            }
            i = j;
            continue;
        }
        out_lines.push(chunk.to_string());
        i += 1;
    }

    if !replaced && !deleting {
        let rendered = format_yaml_scalar(value);
        out_lines.push(format!("{key}: {rendered}{eol}"));
    }

    let joined: String = out_lines.concat();
    if joined.trim().is_empty() {
        // Frontmatter is now completely empty: drop the wrapper and keep the verbatim body.
        return format!("{bom}{body}");
    }

    let close_out = if close_raw.is_empty() {
        format!("{close_line}{eol}")
    } else {
        close_raw.to_string()
    };
    format!("{bom}---{eol}{joined}{close_out}{body}")
}

/// Update (or delete if `value` is blank) a property on a Markdown or non-Markdown file.
/// - Markdown files: atomically updates YAML frontmatter preserving the note body byte-for-byte.
/// - Non-Markdown files: updates `note_props` and mirrors into `<root>/.notedeck/meta.json`
///   without touching the file bytes on disk.
pub fn update_note_property(
    conn: &Connection,
    root_path: &Path,
    path: &str,
    key: &str,
    value: &str,
    _adjacent_sidecars: bool,
    keeper: Option<&Keeper>,
) -> Result<(), String> {
    let key = validate_prop_key(key)?;
    let abs = safe_join(root_path, path)?;
    if !abs.is_file() {
        return Err("File not found".into());
    }

    if db::is_markdown(path) {
        let bytes = fs::read(&abs).map_err(|e| e.to_string())?;
        let version = fsutil::version(&bytes);
        let text = fsutil::utf8(bytes)?;
        let updated = edit_markdown_frontmatter(&text, key, value);
        if updated != text {
            fsutil::save(&abs, updated.as_bytes(), Some(&version))?;
            if let Some(keeper) = keeper {
                keeper.replaced(path, text.as_bytes(), updated.as_bytes(), Some(&version));
            }
        }
        let (props, fm_tags, md_body) = indexer::parse_frontmatter(&updated);
        db::replace_note_props(conn, path, &props).map_err(|e| e.to_string())?;
        if key.eq_ignore_ascii_case("tags") || key.eq_ignore_ascii_case("tag") {
            let (_, mut inline_tags) = indexer::extract_markdown_links_and_tags(path, md_body);
            for t in fm_tags {
                if !inline_tags.contains(&t) {
                    inline_tags.push(t);
                }
            }
            let _ = db::set_inline_tags(conn, path, &inline_tags);
        }
        if let Some((mtime, size)) = library::stamp(&abs) {
            let name = abs
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let _ = db::upsert_file(conn, path, mtime, size, &name, &updated);
        }
    } else {
        if value.trim().is_empty() {
            conn.execute(
                "DELETE FROM note_props WHERE path = ?1 AND key = ?2",
                params![path, key],
            )
            .map_err(|e| e.to_string())?;
        } else {
            let vt = detect_prop_type(value);
            db::upsert_note_prop(conn, path, key, value.trim(), vt).map_err(|e| e.to_string())?;
        }
        meta_sync::sync_meta_json(root_path, conn)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-views-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn replacing_a_property_takes_all_of_its_old_value() {
        let src = "---\nlinks:\n- https://a.b\n- c: d\ntext: |\n  one\n\n  two\n\nz: 1\n---\nB\n";
        let one = edit_markdown_frontmatter(src, "links", "new");
        assert_eq!(one, "---\nlinks: new\ntext: |\n  one\n\n  two\n\nz: 1\n---\nB\n");
        let two = edit_markdown_frontmatter(&one, "text", "x");
        assert_eq!(two, "---\nlinks: new\ntext: x\n\nz: 1\n---\nB\n");
        assert_eq!(edit_markdown_frontmatter(&two, "links", ""), "---\ntext: x\n\nz: 1\n---\nB\n");
        assert_eq!(indexer::parse_frontmatter(&two).0.len(), 3);
    }

    #[test]
    fn switching_a_note_to_a_page_and_back_keeps_its_body() {
        use notedeck_types::page::is_page;
        for eol in ["\n", "\r\n"] {
            let body = ["# Title", "", "**b**  ", "---", "- [ ] t", ""].join(eol);
            let tagged = ["---", "tags: [a]", "status: todo", "---", ""].join(eol) + &body;
            for before in [body, tagged] {
                let page = edit_markdown_frontmatter(&before, "editor", "page");
                assert!(is_page(&page), "{page:?}");
                let (at, end) = (page.find("# Title").unwrap(), before.find("# Title").unwrap());
                assert_eq!(&page[at..], &before[end..]);
                assert_eq!(page.matches(eol).count(), page.matches('\n').count(), "mixed line ends");
                let back = edit_markdown_frontmatter(&page, "editor", "");
                assert!(!is_page(&back));
                assert_eq!(back, before);
            }
            // A value of its own means a normal note, and is replaced, not repeated.
            let other = ["---", "editor: vim", "---", "x"].join(eol);
            assert!(!is_page(&other));
            let page = edit_markdown_frontmatter(&other, "editor", "page");
            assert_eq!(page, ["---", "editor: page", "---", "x"].join(eol));
        }
    }

    #[test]
    fn relations_resolve_across_folders_with_their_props() {
        let conn = Connection::open_in_memory().unwrap();
        db::init_schema(&conn).unwrap();
        for p in ["tasks/a.md", "projects/Apollo.md", "projects/paper.pdf", "tasks/Apollo.md"] {
            db::upsert_file(&conn, p, 1, 1, p, "").unwrap();
        }
        db::upsert_note_prop(&conn, "projects/Apollo.md", "budget", "40", "number").unwrap();
        db::upsert_note_prop(&conn, "projects/Apollo.md", "title", "Apollo 11", "string").unwrap();
        let link = |target: &str| RelationLink { from: "tasks/a.md".into(), target: target.into() };
        let out = resolve_relations(&conn, &[link("projects/Apollo|the moon"), link("nothing"), link("paper.pdf"), link("Apollo"), link("projects/Apollo#Top")]).unwrap();
        assert_eq!(out.len(), 5);
        let apollo = out[0].as_ref().unwrap();
        assert_eq!((apollo.path.as_str(), apollo.title.as_str()), ("projects/Apollo.md", "Apollo 11"));
        assert_eq!(apollo.props.get("budget").map(String::as_str), Some("40"));
        assert_eq!(apollo.prop_types.get("budget").map(String::as_str), Some("number"));
        assert!(out[1].is_none());
        assert_eq!(out[2].as_ref().unwrap().title, "paper");
        // The one beside the linking note wins, as for links in text.
        assert_eq!(out[3].as_ref().unwrap().path, "tasks/Apollo.md");
        assert_eq!(out[4], out[0]);
        assert!(resolve_relations(&conn, &[]).unwrap().is_empty());
        assert!(resolve_relations(&conn, &vec![link("a"); MAX_RELATIONS + 1]).is_err());
    }

    #[test]
    fn query_folder_view_filters_sorts_and_includes_file_meta() {
        let conn = Connection::open_in_memory().unwrap();
        db::init_schema(&conn).unwrap();

        db::upsert_file(&conn, "root.md", 10, 100, "root.md", "").unwrap();
        db::upsert_file(&conn, "docs/alpha.md", 30, 200, "alpha.md", "").unwrap();
        db::upsert_file(&conn, "docs/paper.pdf", 20, 500, "paper.pdf", "").unwrap();
        db::upsert_file(&conn, "docs/sub/deck.pptx", 40, 800, "deck.pptx", "").unwrap();
        db::upsert_file(&conn, "docs/sub/sheet.xlsx", 50, 900, "sheet.xlsx", "").unwrap();

        db::set_tags(&conn, "docs/alpha.md", &["research".into()]).unwrap();
        db::set_tags(&conn, "docs/paper.pdf", &["research".into(), "ml".into()]).unwrap();
        db::upsert_note_prop(&conn, "docs/alpha.md", "priority", "10", "number").unwrap();
        db::upsert_note_prop(&conn, "docs/paper.pdf", "priority", "2", "number").unwrap();
        db::upsert_file_meta(
            &conn,
            &db::FileMeta {
                path: "docs/paper.pdf".into(),
                ext: "pdf".into(),
                page_count: Some(14),
                sheet_names: None,
                slide_count: None,
            },
        )
        .unwrap();
        db::upsert_file_meta(
            &conn,
            &db::FileMeta {
                path: "docs/sub/deck.pptx".into(),
                ext: "pptx".into(),
                page_count: None,
                sheet_names: None,
                slide_count: Some(8),
            },
        )
        .unwrap();
        db::upsert_file_meta(
            &conn,
            &db::FileMeta {
                path: "docs/sub/sheet.xlsx".into(),
                ext: "xlsx".into(),
                page_count: None,
                sheet_names: Some(r#"["Q1","Q2"]"#.into()),
                slide_count: None,
            },
        )
        .unwrap();

        // Direct children only.
        let direct = query_folder_view(&conn, "docs", false, None, None, Some("name"), Some("asc")).unwrap();
        let names: Vec<&str> = direct.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["alpha.md", "paper.pdf"]);
        assert_eq!(direct.rows[1].page_count, Some(14));

        // Including subfolders + numeric property sorting (2 before 10, missing last).
        let sub = query_folder_view(&conn, "docs", true, None, None, Some("priority"), Some("asc")).unwrap();
        let sorted_paths: Vec<&str> = sub.rows.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            sorted_paths,
            vec!["docs/paper.pdf", "docs/alpha.md", "docs/sub/deck.pptx", "docs/sub/sheet.xlsx"]
        );
        assert_eq!(sub.rows[2].slide_count, Some(8));
        assert_eq!(sub.rows[3].sheet_names, Some(vec!["Q1".into(), "Q2".into()]));

        // Filter by extension and tag.
        let pdf_only = query_folder_view(&conn, "docs", true, Some("pdf"), Some("ml"), None, None).unwrap();
        assert_eq!(pdf_only.rows.len(), 1);
        assert_eq!(pdf_only.rows[0].path, "docs/paper.pdf");
        assert!(pdf_only.all_exts.contains(&"xlsx".to_string()));
        assert!(pdf_only.all_tags.contains(&"research".to_string()));
    }

    #[test]
    fn update_note_property_edits_md_frontmatter_losslessly() {
        let root = temp_dir("md-prop");
        let note_path = root.join("note.md");
        let body = "# Title\r\n\r\nKeep body verbatim:  [[link]]  \r\n";
        fs::write(&note_path, body).unwrap();

        let conn = db::open(&root).unwrap();
        // 1. Add property when frontmatter is absent.
        update_note_property(&conn, &root, "note.md", "status", "draft", false, None).unwrap();
        let s1 = fs::read_to_string(&note_path).unwrap();
        assert_eq!(s1, "---\r\nstatus: draft\r\n---\r\n# Title\r\n\r\nKeep body verbatim:  [[link]]  \r\n");

        // 2. Add a second property and update the first in place.
        update_note_property(&conn, &root, "note.md", "priority", "2", false, None).unwrap();
        update_note_property(&conn, &root, "note.md", "status", "in progress: review", false, None).unwrap();
        let s2 = fs::read_to_string(&note_path).unwrap();
        assert!(s2.ends_with(body), "body must remain byte-for-byte identical");
        let props = db::get_note_props(&conn, "note.md").unwrap();
        assert!(props.iter().any(|p| p.key == "status" && p.value == "in progress: review"));
        assert!(props.iter().any(|p| p.key == "priority" && p.value == "2" && p.value_type == "number"));

        // 3. Delete keys cleanly; empty frontmatter wrapper is dropped.
        update_note_property(&conn, &root, "note.md", "status", "", false, None).unwrap();
        update_note_property(&conn, &root, "note.md", "priority", "   ", false, None).unwrap();
        assert_eq!(fs::read_to_string(&note_path).unwrap(), body);
        assert!(db::get_note_props(&conn, "note.md").unwrap().is_empty());

        // 4. Reject invalid keys.
        assert!(update_note_property(&conn, &root, "note.md", "", "x", false, None).is_err());
        assert!(update_note_property(&conn, &root, "note.md", "bad:key", "x", false, None).is_err());
        assert!(update_note_property(&conn, &root, "note.md", "bad\nkey", "x", false, None).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn update_note_property_mirrors_non_md_to_meta_json_without_mutating_file() {
        let root = temp_dir("pdf-prop");
        let raw_pdf = b"%PDF-1.4\nfake-bytes\n";
        fs::write(root.join("paper.pdf"), raw_pdf).unwrap();

        {
            let conn = db::open(&root).unwrap();
            update_note_property(&conn, &root, "paper.pdf", "status", "reading", false, None).unwrap();
            update_note_property(&conn, &root, "paper.pdf", "rating", "5", false, None).unwrap();
            assert_eq!(fs::read(root.join("paper.pdf")).unwrap(), raw_pdf);
        }

        // Delete index.db completely and confirm recovery from meta.json.
        let _ = fs::remove_file(root.join(db::META_DIR).join("index.db"));
        let conn = db::open(&root).unwrap();
        let props = db::get_note_props(&conn, "paper.pdf").unwrap();
        assert_eq!(props.len(), 2);
        assert!(props.iter().any(|p| p.key == "status" && p.value == "reading"));
        assert!(props.iter().any(|p| p.key == "rating" && p.value == "5" && p.value_type == "number"));

        // Deleting a property updates meta.json too.
        update_note_property(&conn, &root, "paper.pdf", "status", "", false, None).unwrap();
        let _ = fs::remove_file(root.join(db::META_DIR).join("index.db"));
        let conn2 = db::open(&root).unwrap();
        let props2 = db::get_note_props(&conn2, "paper.pdf").unwrap();
        assert_eq!(props2.len(), 1);
        assert_eq!(props2[0].key, "rating");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn changing_a_property_keeps_the_old_frontmatter() {
        let root = crate::fsutil::tests::temp_dir("props-kept");
        let old = "---\nstatus: a\n---\nbody\n";
        fs::write(root.join("note.md"), old).unwrap();
        fs::write(root.join("paper.pdf"), "x").unwrap();
        let conn = db::open(&root).unwrap();
        let kept = crate::history::testing::Kept::new(&root);
        let set = |path: &str, value: &str| update_note_property(&conn, &root, path, "status", value, false, Some(&kept.keeper)).unwrap();
        set("note.md", "a"); // nothing changes
        set("paper.pdf", "b"); // the file isn't written
        assert!(kept.of("note.md").is_empty() && kept.of("paper.pdf").is_empty());
        set("note.md", "b");
        assert_eq!(kept.of("note.md"), [old.as_bytes().to_vec()]);
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }
}
