//! Backlinks, wikilink resolution, graph data, and atomic link rewriting on rename/move.

use crate::history::{Keeper, Unkept};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use notedeck_types::{Backlink, CONFLICT_PREFIX, GraphData, GraphEdge, GraphNode, ResolvedLink};
use rusqlite::{params, Connection};

use crate::db;
use crate::fsutil;
use crate::indexer;
use crate::library;
use crate::mdlinks;
use crate::state::safe_join;

const SNIPPET_MAX_CHARS: usize = 160;

fn file_name_lower(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_lowercase()
}

fn stem_of(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name)
}

fn stem_lower(path: &str) -> String {
    stem_of(path).to_lowercase()
}

fn ext_lower(path: &str) -> String {
    Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn load_titles(conn: &Connection) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT path, value FROM note_props WHERE lower(key) = 'title' AND trim(value) != ''",
    ) else {
        return out;
    };
    if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
        for r in rows.flatten() {
            out.insert(r.0, r.1.trim().to_string());
        }
    }
    out
}

fn title_for(titles: &HashMap<String, String>, path: &str) -> String {
    titles
        .get(path)
        .cloned()
        .unwrap_or_else(|| stem_of(path).to_string())
}

fn build_path_maps(paths: &[String]) -> (HashMap<String, String>, HashMap<String, Vec<String>>, HashMap<String, Vec<String>>) {
    let mut exact_lower: HashMap<String, String> = HashMap::with_capacity(paths.len());
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    let mut by_stem: HashMap<String, Vec<String>> = HashMap::new();
    for p in paths {
        by_name.entry(file_name_lower(p)).or_default().push(p.clone());
        by_stem.entry(stem_lower(p)).or_default().push(p.clone());
        exact_lower.insert(p.to_lowercase(), p.clone());
    }
    (exact_lower, by_name, by_stem)
}

fn collapse_and_truncate(line: &str, focus: &str) -> String {
    let clean: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= SNIPPET_MAX_CHARS {
        return clean;
    }
    // Compared character by character: a lower-cased text can have another length, so places
    // found in it are not places in `clean`.
    let same = |a: &char, b: &char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let focus: Vec<char> = focus.chars().collect();
    let center = chars
        .windows(focus.len().max(1))
        .position(|w| w.iter().zip(&focus).all(|(a, b)| same(a, b)))
        .unwrap_or(0);
    let half = SNIPPET_MAX_CHARS / 2;
    let start = center.saturating_sub(half);
    let end = (start + SNIPPET_MAX_CHARS).min(chars.len());
    let start = end.saturating_sub(SNIPPET_MAX_CHARS);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

fn extract_snippet(content: &str, raw_target: &str, fragment: Option<&str>, kind: &str) -> String {
    let needle_with_frag = match fragment {
        Some(f) => format!("{raw_target}#{f}"),
        None => raw_target.to_string(),
    };
    let needle_l = if raw_target.is_empty() {
        fragment.unwrap_or("").to_lowercase()
    } else {
        raw_target.to_lowercase()
    };
    if !needle_l.is_empty() {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_lowercase();
            let matched = if kind == "wikilink" || kind == "embed" {
                lower.contains(&format!("[[{needle_l}"))
                    || lower.contains(&format!("[[{}", needle_with_frag.to_lowercase()))
                    || (!needle_with_frag.is_empty() && lower.contains(&needle_with_frag.to_lowercase()))
            } else {
                lower.contains(&needle_l)
            };
            if matched {
                return collapse_and_truncate(&notedeck_types::page::strip_block_ids(trimmed), &needle_l);
            }
        }
    }
    if needle_with_frag.is_empty() {
        String::new()
    } else {
        notedeck_types::page::strip_block_ids(&format!("[[{needle_with_frag}]]")).into_owned()
    }
}

/// Return all incoming links pointing to `target_path`, with readable context snippets
/// extracted safely from each source file.
pub fn get_backlinks(
    conn: &Connection,
    root_path: &Path,
    target_path: &str,
) -> Result<Vec<Backlink>, String> {
    let titles = load_titles(conn);
    let mut stmt = conn
        .prepare(
            "SELECT src_path, raw_target, fragment, kind
             FROM links
             WHERE dst_path = ?1
             ORDER BY src_path, rowid",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<(String, String, Option<String>, String)> = stmt
        .query_map(params![target_path], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())?;

    let mut file_cache: HashMap<String, String> = HashMap::new();
    let mut out = Vec::with_capacity(rows.len());
    for (src_path, raw_target, fragment, kind) in rows {
        let content = file_cache.entry(src_path.clone()).or_insert_with(|| {
            safe_join(root_path, &src_path)
                .ok()
                .and_then(|abs| fs::read(abs).ok())
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default()
        });
        let snippet = extract_snippet(content, &raw_target, fragment.as_deref(), &kind);
        out.push(Backlink {
            title: title_for(&titles, &src_path),
            src_path,
            snippet,
            fragment,
            kind,
        });
    }
    Ok(out)
}

/// Split `raw_target` (supporting optional `#fragment` and stripping any `|alias`)
/// and resolve it to a canonical library-relative path using the same rules as indexing.
pub fn resolve_link(conn: &Connection, from_path: &str, raw_target: &str) -> Option<ResolvedLink> {
    resolve_links(conn, &[(from_path, raw_target)]).pop().flatten()
}

/// `resolve_link` for many links, reading the list of files once.
pub fn resolve_links(conn: &Connection, links: &[(&str, &str)]) -> Vec<Option<ResolvedLink>> {
    let mut maps = None;
    links
        .iter()
        .map(|(from, target)| resolve_with(conn, &mut maps, from, target))
        .collect()
}

type PathMaps = (HashMap<String, String>, HashMap<String, Vec<String>>, HashMap<String, Vec<String>>);

fn resolve_with(conn: &Connection, maps: &mut Option<PathMaps>, from_path: &str, raw_target: &str) -> Option<ResolvedLink> {
    let before_alias = raw_target.split('|').next().unwrap_or("").trim();
    let (target, fragment) = match before_alias.split_once('#') {
        Some((t, f)) => {
            let f = f.trim();
            (t.trim(), (!f.is_empty()).then(|| f.to_string()))
        }
        None => (before_alias, None),
    };
    if target.is_empty() && fragment.is_none() {
        return None;
    }
    if target.is_empty() {
        return Some(ResolvedLink {
            path: from_path.to_string(),
            fragment,
        });
    }
    if maps.is_none() {
        *maps = Some(build_path_maps(&db::all_indexed_paths(conn).ok()?));
    }
    let (exact_lower, by_name, by_stem) = maps.as_ref()?;
    let resolved = indexer::resolve_link_target(from_path, target, "wikilink", exact_lower, by_name, by_stem)?;
    Some(ResolvedLink {
        path: resolved,
        fragment,
    })
}

/// Build the library link graph across all resolved links (all file types).
pub fn get_graph_data(conn: &Connection) -> Result<GraphData, String> {
    let titles = load_titles(conn);
    let mut tag_counts: HashMap<String, usize> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT path, count(*) FROM tags GROUP BY path")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?;
        for r in rows.flatten() {
            tag_counts.insert(r.0, r.1.max(0) as usize);
        }
    }

    let mut edge_set: BTreeSet<(String, String, String)> = BTreeSet::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT src_path, dst_path, kind
                 FROM links
                 WHERE dst_path IS NOT NULL AND src_path != dst_path",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for r in rows.flatten() {
            edge_set.insert(r);
        }
    }

    let mut degrees: BTreeMap<String, usize> = BTreeMap::new();
    let mut edges: Vec<GraphEdge> = Vec::with_capacity(edge_set.len());
    for (source, target, kind) in edge_set {
        *degrees.entry(source.clone()).or_default() += 1;
        *degrees.entry(target.clone()).or_default() += 1;
        edges.push(GraphEdge {
            source,
            target,
            kind,
        });
    }

    let nodes: Vec<GraphNode> = degrees
        .into_iter()
        .map(|(path, degree)| GraphNode {
            id: path.clone(),
            label: title_for(&titles, &path),
            ext: ext_lower(&path),
            tag_count: tag_counts.get(&path).copied().unwrap_or(0),
            degree,
            path,
        })
        .collect();

    Ok(GraphData { nodes, edges })
}

// ---------------------------------------------------------------- Atomic link rewriting on rename/move

fn fence_marker(line: &str) -> Option<(char, usize)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && i < 3 && bytes[i] == b' ' {
        i += 1;
    }
    let ch = *bytes.get(i)? as char;
    if ch != '`' && ch != '~' {
        return None;
    }
    let mut count = 0;
    while i + count < bytes.len() && bytes[i + count] as char == ch {
        count += 1;
    }
    (count >= 3).then_some((ch, count))
}

/// Compute a relative path from `from_dir` to `to_path` using `/`-separated segments.
fn relative_path(from_dir: &str, to_path: &str) -> String {
    let from_parts: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to_parts: Vec<&str> = to_path.split('/').filter(|s| !s.is_empty()).collect();
    let mut common = 0;
    while common < from_parts.len() && common < to_parts.len() && from_parts[common] == to_parts[common] {
        common += 1;
    }
    let mut out = Vec::new();
    for _ in common..from_parts.len() {
        out.push("..");
    }
    for seg in &to_parts[common..] {
        out.push(*seg);
    }
    if out.is_empty() {
        to_parts.last().copied().unwrap_or(to_path).to_string()
    } else {
        out.join("/")
    }
}

/// Strip `.md` (or `.markdown`) only when the original raw target omitted its extension.
fn match_ext_style(raw_target: &str, candidate: &str) -> String {
    let raw_has_ext = raw_target
        .rsplit('/')
        .next()
        .unwrap_or(raw_target)
        .contains('.');
    if !raw_has_ext {
        for ext in [".md", ".markdown", ".tex"] {
            if candidate.len() > ext.len()
                && candidate[candidate.len() - ext.len()..].eq_ignore_ascii_case(ext)
            {
                return candidate[..candidate.len() - ext.len()].to_string();
            }
        }
    }
    candidate.to_string()
}

fn format_rewritten_target(
    src_path: &str,
    raw_target: &str,
    new_dst: &str,
    by_name: &HashMap<String, Vec<String>>,
    by_stem: &HashMap<String, Vec<String>>,
) -> String {
    let norm_raw = raw_target.replace('\\', "/");
    let raw_has_slash = norm_raw.contains('/');
    let raw_is_dot_rel = norm_raw.starts_with("./") || norm_raw.starts_with("../");

    if raw_is_dot_rel {
        let rel = relative_path(dir_of(src_path), new_dst);
        let formatted = match_ext_style(&norm_raw, &rel);
        if norm_raw.starts_with("./") && !formatted.starts_with("../") && !formatted.starts_with("./") {
            return format!("./{formatted}");
        }
        return formatted;
    }

    if raw_has_slash {
        return match_ext_style(&norm_raw, new_dst);
    }

    // Bare name: keep bare if unique in the library, otherwise use the full path so it's unambiguous.
    let raw_has_ext = norm_raw.contains('.');
    let unique = if raw_has_ext {
        by_name.get(&file_name_lower(new_dst)).map(|v| v.len() == 1).unwrap_or(true)
    } else {
        by_stem.get(&stem_lower(new_dst)).map(|v| v.len() == 1).unwrap_or(true)
    };
    if unique {
        let bare = new_dst.rsplit('/').next().unwrap_or(new_dst);
        match_ext_style(&norm_raw, bare)
    } else {
        match_ext_style(&norm_raw, new_dst)
    }
}

/// Rewrite matching `[[target...]]` and `![[target...]]` links in Markdown text,
/// preserving `#fragment` and `|alias` while skipping fenced code blocks, inline code,
/// and HTML comments. Returns `(new_content, changed)`.
fn rewrite_markdown_wikilinks(
    src_path: &str,
    old_src_path: &str,
    content: &str,
    old_to_new: &HashMap<String, String>,
    old_exact_lower: &HashMap<String, String>,
    old_by_name: &HashMap<String, Vec<String>>,
    old_by_stem: &HashMap<String, Vec<String>>,
    new_by_name: &HashMap<String, Vec<String>>,
    new_by_stem: &HashMap<String, Vec<String>>,
) -> (String, bool) {
    let mut out = String::with_capacity(content.len());
    let mut changed = false;
    let mut in_fence: Option<(char, usize)> = None;

    for chunk in content.split_inclusive('\n') {
        let (line, line_end) = if let Some(s) = chunk.strip_suffix("\r\n") {
            (s, "\r\n")
        } else if let Some(s) = chunk.strip_suffix('\n') {
            (s, "\n")
        } else {
            (chunk, "")
        };

        if let Some((fc, flen)) = in_fence {
            if let Some((c, len)) = fence_marker(line) {
                if c == fc && len >= flen && line.trim().bytes().all(|b| b as char == fc) {
                    in_fence = None;
                }
            }
            out.push_str(line);
            out.push_str(line_end);
            continue;
        }
        if let Some((fc, flen)) = fence_marker(line) {
            let after_fence = line.trim_start_matches(' ').get(flen..).unwrap_or("");
            if fc == '~' || !after_fence.contains('`') {
                in_fence = Some((fc, flen));
                out.push_str(line);
                out.push_str(line_end);
                continue;
            }
        }

        let marks = indexer::LastMarks::of(line);
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        let mut i = 0usize;
        while i < chars.len() {
            let (byte_pos, ch) = chars[i];

            // Inline code span: emit verbatim.
            if ch == '`' {
                let mut tick_len = 0;
                while i + tick_len < chars.len() && chars[i + tick_len].1 == '`' {
                    tick_len += 1;
                }
                let mut j = i + tick_len;
                let mut found_close = None;
                while j < chars.len() {
                    if chars[j].1 == '`' {
                        let mut close_len = 0;
                        while j + close_len < chars.len() && chars[j + close_len].1 == '`' {
                            close_len += 1;
                        }
                        if close_len == tick_len {
                            found_close = Some(j + close_len);
                            break;
                        }
                        j += close_len;
                    } else {
                        j += 1;
                    }
                }
                let next_i = found_close.unwrap_or(i + tick_len);
                let end_byte = if next_i < chars.len() { chars[next_i].0 } else { line.len() };
                out.push_str(&line[byte_pos..end_byte]);
                i = next_i;
                continue;
            }

            // Inline HTML comment: emit verbatim.
            if ch == '<' && line[byte_pos..].starts_with("<!--") {
                if let Some(end_off) = marks.comment_end(line, byte_pos + 4) {
                    let target_byte = byte_pos + 4 + end_off + 3;
                    out.push_str(&line[byte_pos..target_byte]);
                    while i < chars.len() && chars[i].0 < target_byte {
                        i += 1;
                    }
                    continue;
                }
            }

            // Wikilink or embed: `[[...]]` or `![[...]]`.
            let is_embed = ch == '!'
                && i + 2 < chars.len()
                && chars[i + 1].1 == '['
                && chars[i + 2].1 == '[';
            let is_link = !is_embed
                && ch == '['
                && i + 1 < chars.len()
                && chars[i + 1].1 == '[';

            if is_embed || is_link {
                let open_prefix = if is_embed { "![[" } else { "[[" };
                let inner_start = byte_pos + open_prefix.len();
                if let Some(close_off) = marks.link_end(line, inner_start) {
                    let inner = &line[inner_start..inner_start + close_off];
                    let target_byte = inner_start + close_off + 2;
                    let (before_alias, alias_part) = match inner.split_once('|') {
                        Some((a, b)) => (a, Some(b)),
                        None => (inner, None),
                    };
                    let (raw_target, frag_part) = match before_alias.split_once('#') {
                        Some((t, f)) => (t, Some(f)),
                        None => (before_alias, None),
                    };
                    let trimmed_target = raw_target.trim();
                    let kind = if is_embed { "embed" } else { "wikilink" };
                    let maybe_new_dst = if trimmed_target.is_empty() {
                        None
                    } else {
                        indexer::resolve_link_target(
                            old_src_path,
                            trimmed_target,
                            kind,
                            old_exact_lower,
                            old_by_name,
                            old_by_stem,
                        )
                        .and_then(|old_dst| old_to_new.get(&old_dst).cloned())
                    };

                    if let Some(new_dst) = maybe_new_dst {
                        let new_target = format_rewritten_target(
                            src_path,
                            trimmed_target,
                            &new_dst,
                            new_by_name,
                            new_by_stem,
                        );
                        // Preserve any surrounding whitespace around target if originally present.
                        let lead_ws = &raw_target[..raw_target.len() - raw_target.trim_start().len()];
                        let trail_ws = &raw_target[raw_target.trim_end().len()..];
                        out.push_str(open_prefix);
                        out.push_str(lead_ws);
                        out.push_str(&new_target);
                        out.push_str(trail_ws);
                        if let Some(frag) = frag_part {
                            out.push('#');
                            out.push_str(frag);
                        }
                        if let Some(alias) = alias_part {
                            out.push('|');
                            out.push_str(alias);
                        }
                        out.push_str("]]");
                        if new_target != trimmed_target {
                            changed = true;
                        }
                    } else {
                        out.push_str(&line[byte_pos..target_byte]);
                    }
                    while i < chars.len() && chars[i].0 < target_byte {
                        i += 1;
                    }
                    continue;
                }
            }

            out.push(ch);
            i += 1;
        }
        out.push_str(line_end);
    }

    (out, changed)
}

/// Rewrite incoming `[[old]]` / `![[old]]` references in Markdown files after a rename or move,
/// and the relative Markdown links and pictures of and to what moved (`mdlinks`).
/// Call **after** the filesystem rename and `db::rename_path(conn, old_rel, new_rel)` so paths
/// in `files` and `links` match the live filesystem layout.
/// Returns the number of `.md` files rewritten on disk. These are files the user isn't looking
/// at, so each is kept in the history first, and left alone if that fails. `keeper` collects the
/// files left alone, or not writable, for the user. After a failure of the history store itself
/// the remaining files are not tried: each attempt can wait for seconds, with `conn` locked.
pub fn rewrite_links_on_rename(
    conn: &mut Connection,
    root_path: &Path,
    old_rel: &str,
    new_rel: &str,
    is_dir: bool,
    keeper: Option<&Keeper>,
) -> Result<usize, String> {
    if old_rel == new_rel {
        return Ok(0);
    }

    let new_paths = db::all_indexed_paths(conn).map_err(|e| e.to_string())?;
    let old_prefix = format!("{old_rel}/");
    let new_prefix = format!("{new_rel}/");

    // Map each affected file's old path -> new path and reconstruct the pre-rename path list
    // so relative links inside renamed folders still resolve cleanly against old locations.
    let mut old_to_new: HashMap<String, String> = HashMap::new();
    let mut new_to_old: HashMap<String, String> = HashMap::new();
    let mut old_paths: Vec<String> = Vec::with_capacity(new_paths.len());

    for np in &new_paths {
        let matched = if is_dir {
            np.strip_prefix(&new_prefix)
                .map(|rest| format!("{old_prefix}{rest}"))
        } else {
            (np == new_rel).then(|| old_rel.to_string())
        };
        if let Some(op) = matched {
            old_to_new.insert(op.clone(), np.clone());
            new_to_old.insert(np.clone(), op.clone());
            old_paths.push(op);
        } else {
            old_paths.push(np.clone());
        }
    }

    // Not returned early: ordinary links can point at files the index does not have yet.
    let moved = mdlinks::Move { old: old_rel, new: new_rel, is_dir };
    let exists = |rel: &str| safe_join(root_path, rel).is_ok_and(|p| p.exists());

    let (old_exact_lower, old_by_name, old_by_stem) = build_path_maps(&old_paths);
    let (_, new_by_name, new_by_stem) = build_path_maps(&new_paths);

    // Candidate Markdown source files: every indexed `.md` file with a wikilink to a renamed path.
    let new_prefix_len = new_prefix.chars().count() as i64;
    let mut candidate_srcs: BTreeSet<String> = BTreeSet::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT src_path FROM links
                 WHERE kind IN ('wikilink', 'embed')
                   AND (dst_path = ?1 OR (?2 AND substr(dst_path, 1, ?3) = ?4))",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![new_rel, is_dir, new_prefix_len, new_prefix], |r| {
                r.get::<_, String>(0)
            })
            .map_err(|e| e.to_string())?;
        for r in rows.flatten() {
            if db::is_markdown(&r) {
                candidate_srcs.insert(r);
            }
        }
    }

    // Also include moved Markdown files themselves in case their relative links changed base dir.
    let mut moved_md: HashSet<String> = HashSet::new();
    for np in new_to_old.keys() {
        if db::is_markdown(np) {
            moved_md.insert(np.clone());
            candidate_srcs.insert(np.clone());
        }
    }

    // Ordinary links and pictures are not in the link table: look through the other notes too.
    let wiki_srcs = candidate_srcs.clone();
    candidate_srcs.extend(new_paths.iter().filter(|p| db::is_markdown(p)).cloned());

    let mut updated_count = 0usize;
    let mut rewritten_any = false;
    let mut skipped_any = false;
    let mut store_failed: Option<String> = None;
    for src_path in candidate_srcs {
        if keeper.is_some_and(|k| !k.may_change(&src_path)) {
            continue;
        }
        let Ok(abs) = safe_join(root_path, &src_path) else {
            continue;
        };
        let linked = wiki_srcs.contains(&src_path);
        let Ok(bytes) = fs::read(&abs) else {
            skipped_any |= linked;
            continue;
        };
        if !linked && !moved.may_be_linked(&String::from_utf8_lossy(&bytes)) {
            continue;
        }
        let version = fsutil::version(&bytes);
        // Not UTF-8: rewriting it would damage it, so its links stay as they are.
        let content = match fsutil::utf8(bytes.clone()) {
            Ok(content) => content,
            Err(_) => {
                let lossy = String::from_utf8_lossy(&bytes);
                if mdlinks::rewrite(&lossy, &src_path, &moved, &exists).is_some() {
                    if let Some(keeper) = keeper {
                        keeper.links_not_updated(&src_path, "It isn't UTF-8 text");
                    }
                }
                skipped_any |= linked;
                continue;
            }
        };
        let old_src_path = new_to_old.get(&src_path).map(String::as_str).unwrap_or(&src_path);
        let (new_content, changed) = rewrite_markdown_wikilinks(
            &src_path,
            old_src_path,
            &content,
            &old_to_new,
            &old_exact_lower,
            &old_by_name,
            &old_by_stem,
            &new_by_name,
            &new_by_stem,
        );
        let (new_content, changed) = match mdlinks::rewrite(&new_content, &src_path, &moved, &exists) {
            Some(rewritten) => (rewritten, true),
            None => (new_content, changed),
        };
        if !changed {
            continue;
        }
        if let Some(keeper) = keeper {
            let unkept = store_failed.clone().or_else(|| {
                let unkept = keeper.force(&src_path, content.as_bytes(), "links").err()?;
                let store = matches!(unkept, Unkept::Store(_));
                let reason = format!("The history can't keep the earlier content: {}", unkept.reason());
                if store {
                    store_failed = Some(reason.clone());
                }
                Some(reason)
            });
            if let Some(reason) = unkept {
                keeper.links_not_updated(&src_path, &reason);
                skipped_any = true;
                continue;
            }
        }
        // One file that can't be written must not stop the others.
        if let Err(e) = fsutil::save(&abs, new_content.as_bytes(), Some(&version)) {
            if let Some(keeper) = keeper {
                let reason = if e.starts_with(CONFLICT_PREFIX) { "A file changed while it was being updated" } else { &e };
                keeper.links_not_updated(&src_path, reason);
            }
            skipped_any = true;
            continue;
        }
        updated_count += 1;
        rewritten_any = true;

        // Re-extract links/props/inline tags and update file stamp for the rewritten file.
        let (_, _, md_body) = indexer::parse_frontmatter(&new_content);
        let (new_links, _) = indexer::extract_markdown_links_and_tags(&src_path, md_body);
        let _ = db::replace_links(conn, &src_path, &new_links);
        if let Some((mtime, size)) = library::stamp(&abs) {
            let name = abs
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let _ = db::upsert_file(conn, &src_path, mtime, size, &name, &new_content);
        }
    }

    // Also after a skip: the index must show the link that is still on disk as broken.
    if rewritten_any || skipped_any || !moved_md.is_empty() {
        indexer::resolve_all_links(conn);
    }

    Ok(updated_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-links-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn index_all(root: &Path) -> std::sync::Arc<std::sync::Mutex<Connection>> {
        let conn = db::open(root).unwrap();
        let db = std::sync::Arc::new(std::sync::Mutex::new(conn));
        indexer::index_root(root, &db, false);
        db
    }

    #[test]
    fn a_renamed_or_moved_note_keeps_its_block_links() {
        let root = temp_dir("rename-blocks");
        fs::write(root.join("old.md"), "words ^abc123\n").unwrap();
        fs::write(root.join("ref.md"), "![[old#^abc123]]\n\n[[old#^abc123|see]] ^own\n").unwrap();
        let db = index_all(&root);
        let mut conn = db.lock().unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::rename(root.join("old.md"), root.join("sub/new.md")).unwrap();
        db::rename_path(&mut conn, "old.md", "sub/new.md").unwrap();
        rewrite_links_on_rename(&mut conn, &root, "old.md", "sub/new.md", false, None).unwrap();
        assert_eq!(fs::read_to_string(root.join("ref.md")).unwrap(), "![[new#^abc123]]\n\n[[new#^abc123|see]] ^own\n");
        let found = get_backlinks(&conn, &root, "sub/new.md").unwrap();
        assert!(found.iter().all(|b| !b.snippet.contains('^')), "{found:?}");
        assert!(found.iter().any(|b| b.kind == "embed" && b.fragment.as_deref() == Some("^abc123")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn snippets_cope_with_letters_whose_lower_case_is_longer() {
        let line = format!("{} [[Ziel]] {}", "İ".repeat(200), "é".repeat(200));
        let got = collapse_and_truncate(&line, "ziel");
        assert!(got.contains("[[Ziel]]") && got.starts_with('…') && got.ends_with('…'), "{got}");
        assert_eq!(got.chars().count(), SNIPPET_MAX_CHARS + 2);
        collapse_and_truncate(&"İ".repeat(200), "");
    }

    #[test]
    fn backlinks_return_titles_snippets_fragments_and_kinds() {
        let root = temp_dir("backlinks");
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(
            root.join("notes/source.md"),
            "---\ntitle: Quantum Review\n---\nIntro line.\nSee [[target#Derivation|the proof]] for details.\nAlso embed ![[diagram.png#p1]].\n",
        )
        .unwrap();
        fs::write(root.join("notes/target.md"), "# Target\n").unwrap();
        fs::write(root.join("notes/diagram.png"), b"\x89PNG").unwrap();

        let db = index_all(&root);
        let conn = db.lock().unwrap();

        let bls = get_backlinks(&conn, &root, "notes/target.md").unwrap();
        assert_eq!(bls.len(), 1);
        assert_eq!(bls[0].src_path, "notes/source.md");
        assert_eq!(bls[0].title, "Quantum Review");
        assert_eq!(bls[0].fragment.as_deref(), Some("Derivation"));
        assert_eq!(bls[0].kind, "wikilink");
        assert!(bls[0].snippet.contains("[[target#Derivation|the proof]]"));

        let embed_bls = get_backlinks(&conn, &root, "notes/diagram.png").unwrap();
        assert_eq!(embed_bls.len(), 1);
        assert_eq!(embed_bls[0].kind, "embed");
        assert_eq!(embed_bls[0].fragment.as_deref(), Some("p1"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_link_handles_shortest_path_relative_and_fragments() {
        let root = temp_dir("resolve");
        fs::create_dir_all(root.join("a/sub")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("a/main.md"), "hi").unwrap();
        fs::write(root.join("a/sub/child.md"), "hi").unwrap();
        fs::write(root.join("b/spec.md"), "hi").unwrap();

        let db = index_all(&root);
        let conn = db.lock().unwrap();

        assert_eq!(
            resolve_link(&conn, "a/main.md", "spec#Intro"),
            Some(ResolvedLink {
                path: "b/spec.md".into(),
                fragment: Some("Intro".into()),
            })
        );
        assert_eq!(
            resolve_link(&conn, "a/main.md", "./sub/child#S2|Alias"),
            Some(ResolvedLink {
                path: "a/sub/child.md".into(),
                fragment: Some("S2".into()),
            })
        );
        assert_eq!(
            resolve_link(&conn, "a/sub/child.md", "../main"),
            Some(ResolvedLink {
                path: "a/main.md".into(),
                fragment: None,
            })
        );
        assert_eq!(
            resolve_link(&conn, "a/main.md", "#Local"),
            Some(ResolvedLink {
                path: "a/main.md".into(),
                fragment: Some("Local".into()),
            })
        );
        assert_eq!(resolve_link(&conn, "a/main.md", "missing"), None);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn graph_data_collects_nodes_edges_degrees_and_tag_counts() {
        let root = temp_dir("graph");
        fs::write(
            root.join("alpha.md"),
            "---\ntitle: Alpha\ntags: [one, two]\n---\nLink to [[paper.pdf]] and [[beta]] and [[beta#S2]].\n",
        )
        .unwrap();
        fs::write(root.join("beta.md"), "# Beta\nBack to [[alpha]].\n").unwrap();
        fs::write(root.join("paper.pdf"), b"%PDF-1.4\n").unwrap();
        fs::write(root.join("orphan.md"), "# Orphan\n").unwrap();

        let db = index_all(&root);
        let conn = db.lock().unwrap();
        let g = get_graph_data(&conn).unwrap();

        let node_map: HashMap<&str, &GraphNode> = g.nodes.iter().map(|n| (n.path.as_str(), n)).collect();
        assert_eq!(node_map.len(), 3, "orphan should not be in linked graph");
        assert_eq!(node_map["alpha.md"].label, "Alpha");
        assert_eq!(node_map["alpha.md"].tag_count, 2);
        assert_eq!(node_map["alpha.md"].degree, 3); // -> beta, -> paper.pdf, <- beta
        assert_eq!(node_map["beta.md"].degree, 2);
        assert_eq!(node_map["paper.pdf"].ext, "pdf");
        assert_eq!(node_map["paper.pdf"].degree, 1);
        assert_eq!(g.edges.len(), 3); // deduped alpha->beta

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rewrite_links_on_single_file_rename_preserves_syntax_and_skips_code() {
        let root = temp_dir("rewrite-file");
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/old.md"), "# Old\n").unwrap();
        let referring = concat!(
            "Plain [[old]] and frag [[old#Sec 1|Display]] and path [[notes/old.md]].\n",
            "Inline code `[[old]]` stays.\n",
            "```md\n",
            "[[old]]\n",
            "```\n",
        );
        fs::write(root.join("ref.md"), referring).unwrap();
        fs::write(root.join("untouched.md"), "No links here.\n").unwrap();

        let db = index_all(&root);
        let mut conn = db.lock().unwrap();

        fs::rename(root.join("notes/old.md"), root.join("notes/new.md")).unwrap();
        db::rename_path(&mut conn, "notes/old.md", "notes/new.md").unwrap();
        let updated = rewrite_links_on_rename(&mut conn, &root, "notes/old.md", "notes/new.md", false, None).unwrap();
        assert_eq!(updated, 1);

        let after = fs::read_to_string(root.join("ref.md")).unwrap();
        assert_eq!(
            after,
            concat!(
                "Plain [[new]] and frag [[new#Sec 1|Display]] and path [[notes/new.md]].\n",
                "Inline code `[[old]]` stays.\n",
                "```md\n",
                "[[old]]\n",
                "```\n",
            )
        );
        // Backlinks resolve cleanly to the new path.
        let bls = get_backlinks(&conn, &root, "notes/new.md").unwrap();
        assert_eq!(bls.len(), 3);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rewrite_links_on_folder_rename_updates_paths_and_embeds() {
        let root = temp_dir("rewrite-dir");
        fs::create_dir_all(root.join("olddir")).unwrap();
        fs::write(root.join("olddir/spec.md"), "# Spec\n").unwrap();
        fs::write(root.join("olddir/fig.png"), b"\x89PNG").unwrap();
        fs::write(
            root.join("index.md"),
            "Doc [[olddir/spec#Overview|Spec]] and ![[olddir/fig.png]].\n",
        )
        .unwrap();

        let db = index_all(&root);
        let mut conn = db.lock().unwrap();

        fs::rename(root.join("olddir"), root.join("newdir")).unwrap();
        db::rename_path(&mut conn, "olddir", "newdir").unwrap();
        let updated = rewrite_links_on_rename(&mut conn, &root, "olddir", "newdir", true, None).unwrap();
        assert_eq!(updated, 1);

        let after = fs::read_to_string(root.join("index.md")).unwrap();
        assert_eq!(after, "Doc [[newdir/spec#Overview|Spec]] and ![[newdir/fig.png]].\n");

        let _ = fs::remove_dir_all(&root);
    }

    /// `ref.md` and `huge.md` link to `old.md`, which has been renamed to `new.md`.
    fn renamed_library(tag: &str) -> (PathBuf, std::sync::Arc<std::sync::Mutex<Connection>>) {
        let root = temp_dir(tag);
        fs::write(root.join("old.md"), "# Old\n").unwrap();
        fs::write(root.join("ref.md"), "See [[old]].\n").unwrap();
        fs::write(root.join("huge.md"), format!("See [[old]].\n{}\n", "x".repeat(200))).unwrap();
        let db = index_all(&root);
        fs::rename(root.join("old.md"), root.join("new.md")).unwrap();
        db::rename_path(&mut db.lock().unwrap(), "old.md", "new.md").unwrap();
        (root, db)
    }

    #[test]
    fn rewritten_files_are_kept_first() {
        let (root, db) = renamed_library("kept");
        let kept = crate::history::testing::Kept::new(&root);
        let mut conn = db.lock().unwrap();
        assert_eq!(rewrite_links_on_rename(&mut conn, &root, "old.md", "new.md", false, Some(&kept.keeper)).unwrap(), 2);
        assert_eq!(kept.of("ref.md"), [b"See [[old]].\n".to_vec()]);
        assert_eq!(kept.reasons("ref.md"), ["links"]);
        assert!(kept.keeper.take_notice().is_none());
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }

    #[test]
    fn a_file_that_cannot_be_kept_is_not_rewritten() {
        let (root, db) = renamed_library("unkept");
        // `huge.md` alone is over the history's size limit.
        let store = temp_dir("unkept-store");
        let history = std::sync::Arc::new(crate::history::History::new(store.join("history")));
        let limits = crate::history::Limits { days: 0, max_bytes: 100 };
        let keeper = Keeper::new(&history, &root.to_string_lossy(), limits, 1_700_000_000);
        let huge = fs::read(root.join("huge.md")).unwrap();
        let mut conn = db.lock().unwrap();
        assert_eq!(rewrite_links_on_rename(&mut conn, &root, "old.md", "new.md", false, Some(&keeper)).unwrap(), 1);
        assert_eq!(fs::read(root.join("huge.md")).unwrap(), huge);
        assert_eq!(fs::read_to_string(root.join("ref.md")).unwrap(), "See [[new]].\n");
        let told = keeper.take_notice().unwrap();
        assert!(told.contains("Links in 1 file was not updated: huge.md."), "{told}");
        assert!(told.contains("size limit"), "{told}");
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
        let _ = fs::remove_dir_all(&store); // a background prune may still be at work
    }

    #[test]
    fn a_broken_history_leaves_the_referring_files_untouched() {
        let (root, db) = renamed_library("broken");
        let kept = crate::history::testing::Kept::broken(&root);
        let mut conn = db.lock().unwrap();
        assert_eq!(rewrite_links_on_rename(&mut conn, &root, "old.md", "new.md", false, Some(&kept.keeper)).unwrap(), 0);
        assert_eq!(fs::read_to_string(root.join("ref.md")).unwrap(), "See [[old]].\n");
        assert!(kept.keeper.take_notice().unwrap().contains("Links in 2 files were not updated: huge.md, ref.md."));
        assert!(root.join("new.md").is_file());
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }

    #[test]
    fn every_rename_reports_the_files_it_left_whatever_was_shown_before() {
        let root = temp_dir("every-time");
        for name in ["a", "b", "c"] {
            fs::write(root.join(format!("{name}.md")), "# Target\n").unwrap();
            fs::write(root.join(format!("to-{name}.md")), format!("See [[{name}]].\n")).unwrap();
        }
        let db = index_all(&root);
        let mut conn = db.lock().unwrap();
        let mut rename = |name: &str, keeper: &Keeper| {
            let (old, new) = (format!("{name}.md"), format!("{name}2.md"));
            fs::rename(root.join(&old), root.join(&new)).unwrap();
            db::rename_path(&mut conn, &old, &new).unwrap();
            assert_eq!(rewrite_links_on_rename(&mut conn, &root, &old, &new, false, Some(keeper)).unwrap(), 0);
        };
        let kept = crate::history::testing::Kept::broken(&root);
        kept.keeper.replaced("to-a.md", b"before", b"after", None);
        assert!(kept.keeper.take_notice().unwrap().contains("saved"), "the once-a-session warning");
        for name in ["a", "b"] {
            let keeper = kept.next_command();
            rename(name, &keeper);
            let told = keeper.take_notice().unwrap();
            assert!(told.contains(&format!("1 file was not updated: to-{name}.md.")) && !told.contains("saved"), "{told}");
            assert!(keeper.take_notice().is_none());
        }
        // A command with both kinds of message shows both.
        let other = crate::history::testing::Kept::broken(&root);
        other.keeper.replaced("to-c.md", b"before", b"after", None);
        rename("c", &other.keeper);
        let told = other.keeper.take_notice().unwrap();
        assert!(told.contains("saved") && told.contains("to-c.md."), "{told}");
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }

    #[test]
    fn a_links_message_leaves_the_session_warning_for_later() {
        let root = temp_dir("flag");
        let kept = crate::history::testing::Kept::broken(&root);
        kept.keeper.links_not_updated("x.md", "why");
        assert!(kept.keeper.take_notice().is_some());
        kept.keeper.replaced("a.md", b"before", b"after", None);
        assert!(kept.keeper.take_notice().unwrap().contains("saved"));
        for n in 1..=5 {
            kept.keeper.links_not_updated(&format!("{n}.md"), "why");
        }
        let told = kept.keeper.take_notice().unwrap();
        assert!(told.contains("5 files were not updated: 1.md, 2.md, 3.md and 2 more."), "{told}");
        assert_eq!(told.matches("why").count(), 1);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failing_store_stops_the_attempts() {
        let (root, db) = renamed_library("stop");
        let kept = crate::history::testing::Kept::new(&root);
        // Only the first file (`huge.md`) can't be stored; `ref.md` could be, if it were tried.
        kept.refuse(&fs::read(root.join("huge.md")).unwrap());
        let mut conn = db.lock().unwrap();
        assert_eq!(rewrite_links_on_rename(&mut conn, &root, "old.md", "new.md", false, Some(&kept.keeper)).unwrap(), 0);
        assert!(kept.of("ref.md").is_empty());
        assert!(kept.keeper.take_notice().unwrap().contains("2 files"));
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_written_is_reported_too() {
        use std::os::unix::fs::PermissionsExt;
        let (root, db) = renamed_library("read-only");
        fs::set_permissions(root.join("ref.md"), fs::Permissions::from_mode(0o444)).unwrap();
        let kept = crate::history::testing::Kept::new(&root);
        let mut conn = db.lock().unwrap();
        assert_eq!(rewrite_links_on_rename(&mut conn, &root, "old.md", "new.md", false, Some(&kept.keeper)).unwrap(), 1);
        let told = kept.keeper.take_notice().unwrap();
        assert!(told.contains("not updated: ref.md.") && told.contains("read-only"), "{told}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn links_to_a_renamed_image_are_resolved_again_after_a_skip() {
        let root = temp_dir("image-skip");
        fs::write(root.join("img.png"), b"\x89PNG").unwrap();
        fs::write(root.join("ref.md"), "![[img.png]]\n").unwrap();
        let db = index_all(&root);
        fs::rename(root.join("img.png"), root.join("photo.png")).unwrap();
        let mut conn = db.lock().unwrap();
        db::rename_path(&mut conn, "img.png", "photo.png").unwrap();
        let intact = |conn: &Connection| -> i64 {
            conn.query_row("SELECT count(*) FROM links WHERE src_path = 'ref.md' AND dst_path = 'photo.png'", [], |r| r.get(0)).unwrap()
        };
        assert_eq!(intact(&conn), 1, "the rename carried the destination along");
        let kept = crate::history::testing::Kept::broken(&root);
        assert_eq!(rewrite_links_on_rename(&mut conn, &root, "img.png", "photo.png", false, Some(&kept.keeper)).unwrap(), 0);
        assert_eq!(intact(&conn), 0);
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }

    #[test]
    fn ordinary_links_follow_a_renamed_picture_and_a_moved_note() {
        let root = temp_dir("plain-links");
        fs::create_dir_all(root.join("notes/assets")).unwrap();
        fs::create_dir_all(root.join("done")).unwrap();
        fs::write(root.join("notes/assets/a b.png"), b"x").unwrap();
        fs::write(root.join("notes/n.md"), "![](assets/a%20b.png) [[other]]\n").unwrap();
        fs::write(root.join("notes/other.md"), "see [n](n.md)\n").unwrap();
        fs::write(root.join("unrelated.md"), "![](nothing.png)\n").unwrap();
        let db = index_all(&root);
        let kept = crate::history::testing::Kept::new(&root);
        let mut conn = db.lock().unwrap();

        let (old, new) = ("notes/assets/a b.png", "notes/assets/c.png");
        fs::rename(root.join(old), root.join(new)).unwrap();
        db::rename_path(&mut conn, old, new).unwrap();
        assert_eq!(rewrite_links_on_rename(&mut conn, &root, old, new, false, Some(&kept.keeper)).unwrap(), 1);
        assert_eq!(fs::read_to_string(root.join("notes/n.md")).unwrap(), "![](assets/c.png) [[other]]\n");
        assert_eq!(kept.of("notes/n.md"), [b"![](assets/a%20b.png) [[other]]\n".to_vec()]);

        fs::rename(root.join("notes/n.md"), root.join("done/n.md")).unwrap();
        db::rename_path(&mut conn, "notes/n.md", "done/n.md").unwrap();
        rewrite_links_on_rename(&mut conn, &root, "notes/n.md", "done/n.md", false, Some(&kept.keeper)).unwrap();
        assert_eq!(fs::read_to_string(root.join("done/n.md")).unwrap(), "![](../notes/assets/c.png) [[other]]\n");
        assert_eq!(fs::read_to_string(root.join("notes/other.md")).unwrap(), "see [n](../done/n.md)\n");
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }

    #[test]
    fn ordinary_links_are_kept_first_or_left_alone() {
        let root = temp_dir("plain-unkept");
        fs::write(root.join("a.png"), b"x").unwrap();
        fs::write(root.join("n.md"), "![](a.png)\n").unwrap();
        fs::write(root.join("latin1.md"), b"\xe9 ![](a.png)\n").unwrap();
        let db = index_all(&root);
        let kept = crate::history::testing::Kept::broken(&root);
        let mut conn = db.lock().unwrap();
        fs::rename(root.join("a.png"), root.join("b.png")).unwrap();
        db::rename_path(&mut conn, "a.png", "b.png").unwrap();
        assert_eq!(rewrite_links_on_rename(&mut conn, &root, "a.png", "b.png", false, Some(&kept.keeper)).unwrap(), 0);
        assert_eq!(fs::read_to_string(root.join("n.md")).unwrap(), "![](a.png)\n");
        assert_eq!(fs::read(root.join("latin1.md")).unwrap(), b"\xe9 ![](a.png)\n");
        let told = kept.keeper.take_notice().unwrap();
        assert!(told.contains("n.md") && told.contains("latin1.md"), "{told}");
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }

    #[test]
    fn companion_notes_follow_their_file_and_its_pictures() {
        let root = temp_dir("companion-links");
        fs::create_dir_all(root.join("d/assets")).unwrap();
        fs::write(root.join("d/paper.pdf"), b"%PDF").unwrap();
        fs::write(root.join("d/assets/a.png"), b"x").unwrap();
        let db = index_all(&root);
        let kept = crate::history::testing::Kept::new(&root);
        let mut conn = db.lock().unwrap();
        db::save_file_note(&mut conn, "d/paper.pdf", "![](assets/a.png)").unwrap();
        fs::rename(root.join("d/paper.pdf"), root.join("paper.pdf")).unwrap();
        db::rename_path(&mut conn, "d/paper.pdf", "paper.pdf").unwrap();
        let moved = mdlinks::Move { old: "d/paper.pdf", new: "paper.pdf", is_dir: false };
        mdlinks::rewrite_companion_links(&mut conn, &root, &moved, &kept.keeper, false);
        assert_eq!(db::get_file_note(&conn, "paper.pdf").unwrap(), "![](d/assets/a.png)");
        assert_eq!(kept.note_of("paper.pdf"), [b"![](assets/a.png)".to_vec()]);
        let _ = fs::remove_dir_all(&root); // Windows: the index is still open
    }

    #[test]
    fn a_companion_note_is_kept_before_its_links_change_or_left_alone() {
        for blocked in [false, true] {
            let root = temp_dir("companion-kept");
            fs::write(root.join("paper.pdf"), b"%PDF").unwrap();
            fs::write(root.join("a.png"), b"x").unwrap();
            let db = index_all(&root);
            let kept = if blocked { crate::history::testing::Kept::broken(&root) } else { crate::history::testing::Kept::new(&root) };
            let mut conn = db.lock().unwrap();
            db::save_file_note(&mut conn, "paper.pdf", "new ![](a.png)").unwrap();
            // A snapshot a moment ago: the five-minute rule must not apply.
            kept.keeper.note_replaced("paper.pdf", "old", "new ![](a.png)");
            fs::rename(root.join("a.png"), root.join("b.png")).unwrap();
            db::rename_path(&mut conn, "a.png", "b.png").unwrap();
            let moved = mdlinks::Move { old: "a.png", new: "b.png", is_dir: false };
            let keeper = kept.next_command();
            mdlinks::rewrite_companion_links(&mut conn, &root, &moved, &keeper, false);
            let now = db::get_file_note(&conn, "paper.pdf").unwrap();
            if blocked {
                assert_eq!(now, "new ![](a.png)");
                let told = keeper.take_notice().unwrap();
                assert!(told.contains("companion note of paper.pdf"), "{told}");
            } else {
                assert_eq!(now, "new ![](b.png)");
                assert_eq!(kept.note_of("paper.pdf"), [b"new ![](a.png)".to_vec(), b"old".to_vec()]);
            }
            let _ = fs::remove_dir_all(&root); // Windows: the index is still open
        }
    }
}
