//! Cross-format live embed resolution (5B) and PDF annotation color validation (5C).

use std::fs;
use std::path::Path;

use notedeck_types::EmbedContent;
use rusqlite::Connection;

use crate::db;
use crate::library;
use crate::links;
use crate::sheets;
use crate::state::safe_join;

const MAX_LATEX_SNIPPET_LINES: usize = 48;

pub fn sanitize_annot_color(color: &str) -> String {
    let c = color.trim().to_ascii_lowercase();
    if matches!(
        c.as_str(),
        "yellow" | "green" | "blue" | "pink" | "orange" | "purple" | "red"
    ) {
        return c;
    }
    if let Some(hex) = c.strip_prefix('#') {
        if matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return c;
        }
    }
    "yellow".into()
}

fn render_sheet_html(sheet_name: &str, matrix: &[Vec<String>]) -> String {
    let mut out = String::from("<div class=\"nd-embed-sheet\">");
    out.push_str(&format!(
        "<div class=\"nd-embed-sheet-name\">{}</div>",
        db::escape_html(sheet_name)
    ));
    if matrix.is_empty() {
        out.push_str("<div class=\"nd-embed-empty\">Empty range</div></div>");
        return out;
    }
    out.push_str("<table class=\"nd-embed-table\"><thead><tr>");
    for cell in &matrix[0] {
        out.push_str(&format!("<th>{}</th>", db::escape_html(cell)));
    }
    out.push_str("</tr></thead><tbody>");
    for row in matrix.iter().skip(1) {
        out.push_str("<tr>");
        for cell in row {
            out.push_str(&format!("<td>{}</td>", db::escape_html(cell)));
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table></div>");
    out
}

fn extract_latex_snippet(tex: &str, label: Option<&str>) -> String {
    let lines: Vec<&str> = tex.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let Some(lbl) = label.map(str::trim).filter(|s| !s.is_empty()) else {
        return lines
            .iter()
            .take(MAX_LATEX_SNIPPET_LINES.min(32))
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
    };

    let needle = format!("\\label{{{lbl}}}");
    let Some(hit_idx) = lines.iter().position(|l| l.contains(&needle)) else {
        return format!("% Label not found: {lbl}");
    };

    // Walk backward to find an enclosing `\begin{env}` (skipping `\begin{document}`).
    let mut env_stack: Vec<String> = Vec::new();
    let mut start_env: Option<(usize, String)> = None;
    for i in (0..=hit_idx).rev() {
        let line = lines[i];
        if let Some(pos) = line.find("\\end{") {
            if let Some(end) = line[pos + 5..].find('}') {
                let name = line[pos + 5..pos + 5 + end].trim().to_string();
                if i < hit_idx {
                    env_stack.push(name);
                }
            }
        }
        if let Some(pos) = line.find("\\begin{") {
            if let Some(end) = line[pos + 7..].find('}') {
                let name = line[pos + 7..pos + 7 + end].trim().to_string();
                if name == "document" {
                    break;
                }
                if env_stack.last().map(String::as_str) == Some(name.as_str()) {
                    env_stack.pop();
                } else {
                    start_env = Some((i, name));
                    break;
                }
            }
        }
    }

    if let Some((start_idx, env_name)) = start_env {
        let end_marker = format!("\\end{{{env_name}}}");
        let begin_marker = format!("\\begin{{{env_name}}}");
        let mut depth = 0usize;
        let mut end_idx = (start_idx + MAX_LATEX_SNIPPET_LINES).min(lines.len() - 1);
        for (i, line) in lines.iter().enumerate().skip(start_idx) {
            if line.contains(&begin_marker) {
                depth += 1;
            }
            if line.contains(&end_marker) {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end_idx = i;
                    break;
                }
            }
        }
        return lines[start_idx..=end_idx].join("\n");
    }

    // Fallback: sectioning command containing `\label{...}`.
    let section_cmds = ["\\chapter", "\\section", "\\subsection", "\\subsubsection", "\\paragraph"];
    let start_idx = (0..=hit_idx)
        .rev()
        .find(|&i| section_cmds.iter().any(|cmd| lines[i].trim_start().starts_with(cmd)))
        .unwrap_or(hit_idx);
    let mut end_idx = (start_idx + MAX_LATEX_SNIPPET_LINES).min(lines.len());
    for (i, line) in lines.iter().enumerate().skip(hit_idx + 1) {
        if i >= start_idx + MAX_LATEX_SNIPPET_LINES {
            end_idx = i;
            break;
        }
        if section_cmds.iter().any(|cmd| line.trim_start().starts_with(cmd)) {
            end_idx = i;
            break;
        }
    }
    lines[start_idx..end_idx].join("\n")
}

fn parse_pdf_fragment(frag: &str) -> (Option<i64>, Option<String>) {
    let mut page: Option<i64> = None;
    let mut annot: Option<String> = None;
    for part in frag.trim_start_matches('#').split(['&', ',']) {
        let p = part.trim();
        if let Some(val) = p.strip_prefix("page=") {
            if let Ok(n) = val.trim().parse::<i64>() {
                if n >= 1 {
                    page = Some(n);
                }
            }
        } else if let Some(val) = p.strip_prefix("annot=") {
            let id = val.trim();
            if !id.is_empty() {
                annot = Some(id.to_string());
            }
        } else if page.is_none() {
            if let Ok(n) = p.parse::<i64>() {
                if n >= 1 {
                    page = Some(n);
                }
            }
        }
    }
    (page, annot)
}

/// "video" or "audio" for what the web view can play, else "file".
fn media_kind(path: &Path) -> &'static str {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "mp4" | "webm" | "m4v" | "mov" | "ogv" => "video",
        "mp3" | "wav" | "ogg" | "oga" | "m4a" | "flac" | "aac" | "opus" => "audio",
        _ => "file",
    }
}

pub fn resolve_embed(
    conn: &Connection,
    root_path: &Path,
    raw_target: &str,
    fragment: Option<&str>,
) -> Result<EmbedContent, String> {
    let (target_part, inline_frag) = match raw_target.trim().split_once('#') {
        Some((t, f)) => (t.trim(), (!f.trim().is_empty()).then(|| f.trim().to_string())),
        None => (raw_target.trim(), None),
    };
    let eff_frag = fragment
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(inline_frag);

    if target_part.is_empty() {
        return Ok(EmbedContent {
            kind: "missing".into(),
            target: raw_target.to_string(),
            fragment: eff_frag,
            error: Some("Empty embed target".into()),
            ..Default::default()
        });
    }

    // Try direct safe path first, then shortest-path wikilink resolution.
    let resolved_rel = if safe_join(root_path, target_part).ok().map(|p| p.is_file()).unwrap_or(false) {
        target_part.trim_matches('/').to_string()
    } else if let Some(rl) = links::resolve_link(conn, "", target_part) {
        rl.path
    } else {
        return Ok(EmbedContent {
            kind: "missing".into(),
            target: target_part.to_string(),
            fragment: eff_frag,
            error: Some(format!("File not found: {target_part}")),
            ..Default::default()
        });
    };

    let abs = safe_join(root_path, &resolved_rel)?;
    if !abs.is_file() {
        return Ok(EmbedContent {
            kind: "missing".into(),
            target: resolved_rel,
            fragment: eff_frag,
            error: Some("File not found".into()),
            ..Default::default()
        });
    }

    match library::kind_of(&abs) {
        "sheet" => {
            let spec = eff_frag.as_deref().unwrap_or("");
            match sheets::read_range_matrix(&abs, "", spec) {
                Ok((sheet_name, matrix)) => Ok(EmbedContent {
                    kind: "sheet".into(),
                    target: resolved_rel,
                    fragment: eff_frag,
                    html: Some(render_sheet_html(&sheet_name, &matrix)),
                    ..Default::default()
                }),
                Err(err) => Ok(EmbedContent {
                    kind: "missing".into(),
                    target: resolved_rel,
                    fragment: eff_frag,
                    error: Some(err),
                    ..Default::default()
                }),
            }
        }
        "latex" => {
            let bytes = fs::read(&abs).map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&bytes);
            let snippet = extract_latex_snippet(&text, eff_frag.as_deref());
            Ok(EmbedContent {
                kind: "latex".into(),
                target: resolved_rel,
                fragment: eff_frag,
                latex: Some(snippet),
                ..Default::default()
            })
        }
        "pdf" => {
            let (mut page, annot_id) = eff_frag
                .as_deref()
                .map(parse_pdf_fragment)
                .unwrap_or((None, None));
            let mut annot_quote = None;
            let mut annot_comment = None;
            if let Some(id) = annot_id {
                if let Ok(Some(ann)) = db::get_pdf_annotation_by_id(conn, &id) {
                    if page.is_none() {
                        page = Some(ann.page);
                    }
                    annot_quote = Some(ann.quote);
                    annot_comment = Some(ann.comment);
                }
            }
            Ok(EmbedContent {
                kind: "pdf".into(),
                target: resolved_rel,
                fragment: eff_frag,
                page: Some(page.unwrap_or(1)),
                annot_quote,
                annot_comment,
                ..Default::default()
            })
        }
        kind @ ("html" | "image" | "markdown") => Ok(EmbedContent {
            kind: kind.into(),
            target: resolved_rel.clone(),
            fragment: eff_frag,
            iframe_path: (kind == "html").then_some(resolved_rel),
            ..Default::default()
        }),
        // Sound and video play where they are; anything else is a card that opens the file.
        _ => Ok(EmbedContent {
            kind: media_kind(&abs).into(),
            size: fs::metadata(&abs).ok().map(|m| m.len()),
            target: resolved_rel,
            fragment: eff_frag,
            ..Default::default()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-embeds-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolves_sheet_latex_pdf_html_and_missing_embeds() {
        let root = temp_dir("all");
        fs::write(root.join("data.csv"), "Name,Score\nAda,<100>\nBob,95\n").unwrap();
        fs::write(
            root.join("paper.tex"),
            concat!(
                "\\section{Introduction}\\label{sec:intro}\n",
                "Welcome.\n",
                "\\begin{equation}\\label{eq:euler}\n",
                "e^{i\\pi} + 1 = 0\n",
                "\\end{equation}\n",
                "\\section{Conclusion}\n",
            ),
        )
        .unwrap();
        fs::write(root.join("paper.pdf"), b"%PDF-1.4\n").unwrap();
        fs::write(root.join("sim.html"), "<h1>Sim</h1>").unwrap();

        let conn = db::open(&root).unwrap();
        db::upsert_pdf_annotation(
            &conn,
            &db::PdfAnnotation {
                id: "ann-42".into(),
                path: "paper.pdf".into(),
                page: 4,
                rect_json: "[[0.1,0.2,0.5,0.25]]".into(),
                quote: "Key theorem".into(),
                comment: "Verify proof".into(),
                color: "pink".into(),
                updated: 1000,
            },
        )
        .unwrap();

        let sh = resolve_embed(&conn, &root, "data.csv", Some("A1:B2")).unwrap();
        assert_eq!(sh.kind, "sheet");
        let html = sh.html.unwrap();
        assert!(html.contains("<th>Name</th>"));
        assert!(html.contains("<td>&lt;100&gt;</td>"), "cell must be HTML-escaped: {html}");

        let eq = resolve_embed(&conn, &root, "paper.tex", Some("eq:euler")).unwrap();
        assert_eq!(eq.kind, "latex");
        assert!(eq.latex.unwrap().contains("e^{i\\pi} + 1 = 0"));

        let sec = resolve_embed(&conn, &root, "paper.tex", Some("sec:intro")).unwrap();
        assert_eq!(sec.kind, "latex");
        assert!(sec.latex.as_deref().unwrap().contains("Welcome."));
        assert!(!sec.latex.as_deref().unwrap().contains("Conclusion"));

        let pdf = resolve_embed(&conn, &root, "paper.pdf", Some("page=4&annot=ann-42")).unwrap();
        assert_eq!(pdf.kind, "pdf");
        assert_eq!(pdf.page, Some(4));
        assert_eq!(pdf.annot_quote.as_deref(), Some("Key theorem"));
        assert_eq!(pdf.annot_comment.as_deref(), Some("Verify proof"));

        let h = resolve_embed(&conn, &root, "sim.html", None).unwrap();
        assert_eq!(h.kind, "html");
        assert_eq!(h.iframe_path.as_deref(), Some("sim.html"));

        for (name, kind) in [("clip.MP4", "video"), ("song.mp3", "audio"), ("data.zip", "file")] {
            fs::write(root.join(name), b"1234").unwrap();
            let e = resolve_embed(&conn, &root, name, None).unwrap();
            assert_eq!((e.kind.as_str(), e.size), (kind, Some(4)), "{name}");
        }

        let miss = resolve_embed(&conn, &root, "nope.pdf", None).unwrap();
        assert_eq!(miss.kind, "missing");
        assert!(miss.error.is_some());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_annot_color_accepts_named_and_hex_only() {
        assert_eq!(sanitize_annot_color("Green"), "green");
        assert_eq!(sanitize_annot_color("#ff0"), "#ff0");
        assert_eq!(sanitize_annot_color("#12ab34"), "#12ab34");
        assert_eq!(sanitize_annot_color("javascript:alert(1)"), "yellow");
        assert_eq!(sanitize_annot_color("red; background:url(x)"), "yellow");
    }

    #[test]
    fn pdf_annotation_crud_syncs_and_restores_from_sidecar() {
        let root = temp_dir("annot-crud");
        fs::write(root.join("doc.pdf"), b"%PDF-1.4\n").unwrap();

        {
            let conn = db::open(&root).unwrap();
            let ann = db::PdfAnnotation {
                id: "ann-crud-1".into(),
                path: "doc.pdf".into(),
                page: 2,
                rect_json: "[[0.1,0.1,0.5,0.2]]".into(),
                quote: "Original quote".into(),
                comment: "First note".into(),
                color: sanitize_annot_color("blue"),
                updated: 100,
            };
            db::upsert_pdf_annotation(&conn, &ann).unwrap();
            crate::meta_sync::sync_file_sidecar(&root, &conn, "doc.pdf", false).unwrap();

            // Update comment & color and re-sync sidecar.
            let mut loaded = db::get_pdf_annotation_by_id(&conn, "ann-crud-1").unwrap().unwrap();
            loaded.comment = "Updated note".into();
            loaded.color = sanitize_annot_color("pink");
            loaded.updated = 200;
            db::upsert_pdf_annotation(&conn, &loaded).unwrap();
            crate::meta_sync::sync_file_sidecar(&root, &conn, "doc.pdf", false).unwrap();
        }

        // Delete index.db and verify updated annotation restores from sidecar.
        let _ = fs::remove_file(root.join(db::META_DIR).join("index.db"));
        let conn = db::open(&root).unwrap();
        let restored = db::get_pdf_annotation_by_id(&conn, "ann-crud-1").unwrap().unwrap();
        assert_eq!(restored.comment, "Updated note");
        assert_eq!(restored.color, "pink");
        assert_eq!(restored.page, 2);

        // Delete removes DB row and prunes sidecar file.
        db::delete_pdf_annotation(&conn, "ann-crud-1").unwrap();
        crate::meta_sync::sync_file_sidecar(&root, &conn, "doc.pdf", false).unwrap();
        assert!(db::get_pdf_annotation_by_id(&conn, "ann-crud-1").unwrap().is_none());
        let sc = crate::meta_sync::sidecar_path(&root, "doc.pdf", false).unwrap();
        assert!(!sc.exists(), "empty sidecar should be removed");

        let _ = fs::remove_dir_all(&root);
    }
}
